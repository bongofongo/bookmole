//! Automatic sync: when a sync is due, decided here so that every frontend asks the same
//! question, [`Engine::sync_if_due`], and decides nothing.
//!
//! A sync is due at the first ask after the engine opens a synced library; once local changes
//! settle ([`SETTLE`] after the last write, or [`MAX_WAIT`] after the first unsent one while
//! writes go on); every [`INTERVAL`] otherwise, to pull other devices' changes; and, after a
//! failure, once its back-off has passed. A refusal of this device's standing stops automatic
//! runs until a sync the reader asks for, a renewal or a rejoin succeeds.
//!
//! What must survive a restart, the per-device setting among it, is kept in the data directory
//! beside the sync identity, and removed when the device leaves.

use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fongo_sync_client::Transport;
use fongo_sync_sqlite::Mark;
use serde::{Deserialize, Serialize};

use super::http::{HttpTransport, Origin};
use super::identity::Stored;
use super::{Receiver, SyncError, SyncOutcome};
use crate::Engine;
use crate::error::{EngineError, Result};

/// How long after the last local write a sync waits for more.
pub const SETTLE: Duration = Duration::from_secs(30);
/// How long after the first unsent local write a sync waits at most while writes go on.
pub const MAX_WAIT: Duration = Duration::from_secs(5 * 60);
/// How often an idle library syncs, to bring in what other devices sent.
pub const INTERVAL: Duration = Duration::from_secs(15 * 60);
/// The wait after the first failure in a row; it doubles with each, up to [`MAX_BACKOFF`].
pub const FIRST_BACKOFF: Duration = Duration::from_secs(30);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

const FILE_NAME: &str = "sync-schedule.json";
const TEMPORARY: &str = ".sync-schedule-";

/// Why the next automatic sync is when it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDue {
    /// No sync has ended since the library opened, or since automatic syncs started again.
    Open,
    /// Something written here has not been sent.
    LocalChanges,
    /// Nothing waits to be sent; the sync brings in what other devices sent.
    Idle,
    /// The last sync failed, and its back-off ends then.
    Retry,
    /// The server refused this device's standing; a sync the reader asks for, a renewal or a
    /// rejoin that succeeds starts automatic syncs again. A lapse can be put right from another
    /// device, so while one stops them a sync checks again every [`INTERVAL`]; any other stop
    /// has no next time.
    Stopped,
}

/// How long automatic syncs wait after failures in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncBackoff {
    pub failures: u32,
    pub delay: Duration,
}

/// When this device syncs next on its own, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncSchedule {
    /// The per-device setting: off means only when asked.
    pub automatic: bool,
    /// A sync, asked for or automatic, is running in this engine. One in another engine on the
    /// data directory is not looked for, since looking would refuse it its turn.
    pub running: bool,
    /// Unix seconds; at or before now when a sync is due. `None` when automatic sync is off or
    /// stopped by anything but a lapse, which a sync then checks again.
    pub next_at: Option<i64>,
    pub why: Option<SyncDue>,
    pub backoff: Option<SyncBackoff>,
    /// What stopped automatic syncs.
    pub stopped_by: Option<SyncError>,
}

/// What [`Engine::sync_if_due`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncIfDue {
    Ran(Box<SyncOutcome>),
    /// `next_at` is unix seconds; `None` when automatic syncs are stopped by anything but a lapse.
    NotDue {
        next_at: Option<i64>,
        why: SyncDue,
    },
    /// A sync is running; nothing was started.
    Running,
    /// The library does not sync, or this device syncs only when asked.
    Off,
}

/// A refusal of standing, as kept across a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stop {
    DeviceRemoved,
    NotAMember,
    NoSuchLibrary,
    /// `library` is the library the server deleted; a stop for another one is no stop.
    LibraryDeleted {
        library: String,
    },
    Lapsed,
    LibraryLapsed,
    /// `version` is the version that was refused; an update ends the stop.
    NeedsUpdate {
        version: String,
    },
    ServerLogChanged {
        at: u64,
    },
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

impl Stop {
    fn of(error: &SyncError, library: Option<String>) -> Option<Stop> {
        Some(match error {
            SyncError::DeviceRemoved => Stop::DeviceRemoved,
            SyncError::NotAMember => Stop::NotAMember,
            SyncError::NoSuchLibrary => Stop::NoSuchLibrary,
            SyncError::LibraryDeleted => Stop::LibraryDeleted { library: library? },
            SyncError::Lapsed => Stop::Lapsed,
            SyncError::LibraryLapsed => Stop::LibraryLapsed,
            SyncError::SchemaMismatch => Stop::NeedsUpdate {
                version: VERSION.to_owned(),
            },
            SyncError::ServerLogChanged { at } => Stop::ServerLogChanged { at: *at },
            _ => return None,
        })
    }

    fn error(&self) -> SyncError {
        match self {
            Stop::DeviceRemoved => SyncError::DeviceRemoved,
            Stop::NotAMember => SyncError::NotAMember,
            Stop::NoSuchLibrary => SyncError::NoSuchLibrary,
            Stop::LibraryDeleted { .. } => SyncError::LibraryDeleted,
            Stop::Lapsed => SyncError::Lapsed,
            Stop::LibraryLapsed => SyncError::LibraryLapsed,
            Stop::NeedsUpdate { .. } => SyncError::SchemaMismatch,
            Stop::ServerLogChanged { at } => SyncError::ServerLogChanged { at: *at },
        }
    }
}

impl Kept {
    /// The stop that still holds: one for needing an update ends with the update.
    fn stop(&self) -> Option<&Stop> {
        self.stopped
            .as_ref()
            .filter(|s| !matches!(s, Stop::NeedsUpdate { version } if version != VERSION))
    }
}

/// Times are unix milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    only_when_asked: bool,
    /// The number the kernel's capture had given the last local write when the last sync began:
    /// rows marked with a greater number were written since. A count, so a clock set back
    /// cannot hide a write.
    #[serde(default)]
    started_write: Option<i64>,
    /// The kernel's node that count is of. Without one, as kept by an earlier version, every
    /// write no collect has looked at counts.
    #[serde(default)]
    started_node: Option<[u8; 16]>,
    #[serde(default)]
    ended_at: Option<i64>,
    #[serde(default)]
    failures: u32,
    #[serde(default)]
    stopped: Option<Stop>,
}

fn read(dir: &Path) -> Kept {
    let Ok(bytes) = std::fs::read(dir.join(FILE_NAME)) else {
        return Kept::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write(dir: &Path, kept: &Kept) -> Result<()> {
    let bytes = serde_json::to_vec(kept)?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(TEMPORARY)
        .tempfile_in(dir)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(FILE_NAME)).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn remove(dir: &Path) -> Result<()> {
    match std::fs::remove_file(dir.join(FILE_NAME)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// What the schedule knows only while the engine is open.
#[derive(Default)]
pub(crate) struct Memory {
    seen: std::sync::Mutex<Seen>,
    /// The time the schedule reads, in unix milliseconds, in place of the system clock.
    #[cfg(test)]
    pub(crate) clock: std::sync::Mutex<Option<i64>>,
}

#[derive(Default)]
struct Seen {
    /// A sync ended since the engine opened. One dropped part-way is no attempt.
    attempted: bool,
    /// The earliest write seen unsent since the last sync started. The kernel keeps only each
    /// row's latest write, so a row written again and again would otherwise never look old.
    first_unsent: Option<i64>,
}

impl Memory {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn now(&self) -> i64 {
        #[cfg(test)]
        if let Some(at) = *self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return at;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    }
}

/// A sync about to run, as the schedule records it.
pub(super) struct Attempt {
    started: Option<Mark>,
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

fn secs(at_ms: i64) -> i64 {
    at_ms.div_euclid(1000)
}

pub(super) fn backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    (FIRST_BACKOFF * 2u32.pow(doublings)).min(MAX_BACKOFF)
}

/// Local writes not yet sent, made since the last sync started: the earliest and the latest.
#[derive(Debug, Clone, Copy)]
struct Unsent {
    first: i64,
    last: i64,
}

struct Next {
    at: Option<i64>,
    why: SyncDue,
    backoff: Option<SyncBackoff>,
}

/// Times recorded after `now`, as when the clock was set back, count as `now`.
fn next(kept: &Kept, attempted: bool, unsent: Option<Unsent>, now: i64) -> Next {
    let ended_at = kept.ended_at.map(|t| t.min(now));
    if let Some(stop) = kept.stop() {
        return Next {
            at: match stop {
                Stop::Lapsed | Stop::LibraryLapsed => {
                    Some(ended_at.unwrap_or(now).saturating_add(ms(INTERVAL)))
                }
                _ => None,
            },
            why: SyncDue::Stopped,
            backoff: None,
        };
    }
    if kept.failures > 0 {
        let delay = backoff(kept.failures);
        return Next {
            at: Some(ended_at.map_or(now, |t| t.saturating_add(ms(delay)))),
            why: SyncDue::Retry,
            backoff: Some(SyncBackoff {
                failures: kept.failures,
                delay,
            }),
        };
    }
    let Some(ended) = ended_at.filter(|_| attempted) else {
        return Next {
            at: Some(now),
            why: SyncDue::Open,
            backoff: None,
        };
    };
    let idle = ended.saturating_add(ms(INTERVAL));
    let (at, why) = match unsent {
        Some(u) => {
            let local = u
                .last
                .saturating_add(ms(SETTLE))
                .min(u.first.saturating_add(ms(MAX_WAIT)));
            if local <= idle {
                (local, SyncDue::LocalChanges)
            } else {
                (idle, SyncDue::Idle)
            }
        }
        None => (idle, SyncDue::Idle),
    };
    Next {
        at: Some(at),
        why,
        backoff: None,
    }
}

impl Engine {
    /// Runs [`Engine::sync_now`] if a sync is due by the schedule this module describes, and
    /// answers what it did. Never waits for a sync in progress: one running here or in another
    /// engine on the data directory answers [`SyncIfDue::Running`]. A sync that ran and failed
    /// fails as [`Engine::sync_now`] does, and the schedule backs off.
    pub async fn sync_if_due(&self) -> Result<SyncIfDue> {
        self.sync_if_due_with(HttpTransport::new, Receiver::default())
            .await
    }

    pub(crate) async fn sync_if_due_with<T: Transport>(
        &self,
        transport: impl FnOnce(Origin) -> Result<T>,
        receiver: Receiver,
    ) -> Result<SyncIfDue> {
        if !self.sync_installed().await? {
            // A library that does not sync removes what is due here; one that syncs removes only
            // right after a sync.
            if let Err(error) = self.remove_due_unsynced().await {
                tracing::warn!(class = ?crate::ErrorClass::from(&error), "could not remove books for good");
            }
            return Ok(SyncIfDue::Off);
        }
        let kept = self.kept();
        if kept.only_when_asked {
            return Ok(SyncIfDue::Off);
        }
        let Ok(held) = self.sync.held.try_lock() else {
            return Ok(SyncIfDue::Running);
        };
        let lock = match self.sync_lock() {
            Err(EngineError::Sync(SyncError::Busy)) => return Ok(SyncIfDue::Running),
            lock => lock?,
        };
        if !matches!(self.identities().peek()?, Stored::Found(_)) {
            return Ok(SyncIfDue::Off);
        }
        let now = self.sync.auto.now();
        let next = self.next_sync(&kept, now).await?;
        match next.at {
            Some(at) if at <= now => {}
            at => {
                return Ok(SyncIfDue::NotDue {
                    next_at: at.map(secs),
                    why: next.why,
                });
            }
        }
        tracing::debug!(why = ?next.why, "an automatic sync is due");
        let outcome = self
            .sync_now_holding(held, lock, transport, receiver)
            .await?;
        Ok(SyncIfDue::Ran(Box::new(outcome)))
    }

    /// When this device syncs next on its own, and why. Never waits for a sync in progress.
    /// [`SyncError::Off`] when the library does not sync.
    pub async fn sync_schedule(&self) -> Result<SyncSchedule> {
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        let kept = self.kept();
        let running = self.sync.held.try_lock().is_err();
        let stopped_by = kept.stop().map(Stop::error);
        if kept.only_when_asked {
            return Ok(SyncSchedule {
                automatic: false,
                running,
                next_at: None,
                why: None,
                backoff: None,
                stopped_by,
            });
        }
        let next = self.next_sync(&kept, self.sync.auto.now()).await?;
        Ok(SyncSchedule {
            automatic: true,
            running,
            next_at: next.at.map(secs),
            why: Some(next.why),
            backoff: next.backoff,
            stopped_by,
        })
    }

    /// What is kept of the schedule, but a deletion that names a library other than the one this
    /// device syncs with now, which a file left over from before can hold.
    fn kept(&self) -> Kept {
        let mut kept = read(self.data_dir());
        if let Some(Stop::LibraryDeleted { library }) = &kept.stopped
            && self.library_here().as_ref() != Some(library)
        {
            kept.stopped = None;
        }
        kept
    }

    /// The library this device syncs with, as a deletion's stop names it.
    pub(super) fn library_here(&self) -> Option<String> {
        match self.identities().peek() {
            Ok(Stored::Found(header)) => Some(header.library.to_hex()),
            _ => None,
        }
    }

    /// Turns automatic sync on or off for this device alone. Off, the device syncs only when
    /// asked. [`SyncError::Off`] when the library does not sync; leaving forgets the setting.
    pub async fn set_automatic_sync(&self, on: bool) -> Result<()> {
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        let dir = self.data_dir();
        let mut kept = read(dir);
        if kept.only_when_asked != on {
            return Ok(());
        }
        kept.only_when_asked = !on;
        write(dir, &kept)
    }

    async fn next_sync(&self, kept: &Kept, now: i64) -> Result<Next> {
        let since = Mark {
            node: kept.started_node.unwrap_or_default(),
            written: kept.started_write.unwrap_or(0),
        };
        let written = {
            let mut conn = self.storage.pool().acquire().await?;
            super::replica()?
                .unsent_since(&mut conn, &since)
                .await
                .map_err(super::kernel)?
        };
        let mut seen = self.sync.auto.seen();
        let unsent = match written {
            Some((first, last)) => {
                let first = seen.first_unsent.map_or(first, |seen| seen.min(first));
                seen.first_unsent = Some(first);
                Some(Unsent {
                    first: first.min(now),
                    last: last.min(now),
                })
            }
            None => {
                seen.first_unsent = None;
                None
            }
        };
        Ok(next(kept, seen.attempted, unsent, now))
    }

    /// Records that a sync, asked for or automatic, is starting.
    pub(super) async fn sync_starting(&self) -> Attempt {
        self.sync.auto.seen().first_unsent = None;
        let mark = async {
            let mut conn = self.storage.pool().acquire().await?;
            super::replica()?
                .mark(&mut conn)
                .await
                .map_err(super::kernel)
        };
        Attempt {
            started: match mark.await {
                Ok(mark) => Some(mark),
                Err(error) => {
                    tracing::warn!(%error, "could not read how far local writes are counted");
                    None
                }
            },
        }
    }

    /// Records how a sync ended: a success resets the back-off and starts automatic syncs again;
    /// a refusal of standing stops them; any other failure backs off. Refusals that are no
    /// attempt (sync off, no identity, another sync running) change nothing. A failure to record
    /// is logged.
    pub(super) fn sync_ended(&self, attempt: Attempt, error: Option<&EngineError>) {
        if let Some(EngineError::Sync(
            SyncError::Off | SyncError::NeedsCredentials | SyncError::Busy,
        )) = error
        {
            return;
        }
        self.sync.auto.seen().attempted = true;
        let dir = self.data_dir();
        let mut kept = self.kept();
        if let Some(mark) = attempt.started {
            kept.started_write = Some(mark.written);
            kept.started_node = Some(mark.node);
        }
        kept.ended_at = Some(self.sync.auto.now());
        let stop = match error {
            Some(EngineError::Sync(e)) => Stop::of(e, self.library_here()),
            _ => None,
        };
        match (error, stop) {
            (None, _) => {
                kept.failures = 0;
                kept.stopped = None;
            }
            (Some(_), Some(stop)) => {
                kept.failures = 0;
                kept.stopped = Some(stop);
            }
            (Some(_), None) => kept.failures = kept.failures.saturating_add(1),
        }
        if let Err(error) = write(dir, &kept) {
            tracing::warn!(%error, "could not record when to sync next");
        }
    }

    /// Records a refusal of standing learned outside a sync.
    pub(super) fn stop_automatic_sync(&self, by: &SyncError) {
        let dir = self.data_dir();
        let mut kept = self.kept();
        kept.stopped = Stop::of(by, self.library_here());
        if let Err(error) = write(dir, &kept) {
            tracing::warn!(%error, "could not record that automatic sync stopped");
        }
    }

    /// Starts automatic syncs again, with one due at once, where `solved` says what stopped them
    /// was put right.
    pub(super) fn resume_automatic_sync(&self, solved: impl Fn(&SyncError) -> bool) {
        let dir = self.data_dir();
        let mut kept = self.kept();
        if !kept.stopped.as_ref().is_some_and(|s| solved(&s.error())) {
            return;
        }
        kept.stopped = None;
        kept.failures = 0;
        kept.ended_at = None;
        if let Err(error) = write(dir, &kept) {
            tracing::warn!(%error, "could not record that automatic sync may start again");
        }
    }

    /// Forgets the schedule of a library this device synced with before, keeping the setting.
    pub(super) fn schedule_anew(&self) {
        let dir = self.data_dir();
        let kept = Kept {
            only_when_asked: read(dir).only_when_asked,
            ..Kept::default()
        };
        if let Err(error) = write(dir, &kept) {
            tracing::warn!(%error, "could not record when to sync next");
        }
    }
}

#[cfg(test)]
#[path = "auto_tests.rs"]
mod tests;
