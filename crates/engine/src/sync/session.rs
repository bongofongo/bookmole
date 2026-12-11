//! Turning sync on for a library, and syncing it: [`Engine`]'s side of the kernel client.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fongo_sync_client::protocol::api::ErrorCode;
use fongo_sync_client::{
    Apply, Credentials, Error as ClientError, Feature, Registered, Standing, SyncReport, Transport,
    WrapListing, merge_applied,
};
use fongo_sync_sqlite::{Applied, Collected, Conflict, Replica, Resume, TooLarge};
use sqlx::sqlite::SqliteConnection;
use sqlx::{ConnectOptions, Connection};
use zeroize::Zeroizing;

use super::http::{HttpTransport, Origin};
use super::identity::{Hosted, Identities, Identity, Purpose, Registration, Stored};
use super::keychain::{Keychain, KeychainError};
use super::report::{self, Kept, KeptConflict, KeptRow, SyncEnded, SyncRowPlace, SyncRowTooLarge};
use super::{Receiver, Step, kernel, replica, step_and_repair, unwrap_application};
use crate::Engine;
use crate::error::{EngineError, Result};
use crate::storage::{Storage, begin, sqlite_busy, sqlx_busy};

/// Why sync could not do what was asked. None carries a secret or an address with a query.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SyncError {
    #[error("sync is off for this library")]
    Off,
    #[error("this library already syncs")]
    AlreadyOn,
    /// The database says it syncs but the data directory lacks this device's identity, as when
    /// a database is copied without it. Nothing syncs, and nothing is removed.
    #[error(
        "this library syncs, but this device's sync identity is missing from the data directory"
    )]
    NeedsCredentials,
    #[error("that is not a library's recovery code")]
    CodeInvalid,
    #[error("the sync server could not be reached")]
    Unreachable,
    /// `code` is the protocol's name for the refusal, such as `device_limit`.
    #[error("the sync server refused the request ({code})")]
    Refused { status: u16, code: String },
    /// The server answered with something the protocol does not allow, or its limits leave no
    /// room for a change this device has to send.
    #[error("the sync server cannot be used as it stands: {0}")]
    ServerFault(String),
    #[error("this device's clock is too far from the sync server's")]
    ClockSkew,
    /// The server speaks a newer protocol, the database's sync tables are of a layout this
    /// version does not know, or a newer version synced this library with fields this one does
    /// not declare. Nothing is changed, and what that version wrote is kept for it.
    #[error("this version of the app cannot sync with this server or library; it needs an update")]
    SchemaMismatch,
    /// Stopped part-way, for instance by another writer holding the database, or refused by a
    /// server over one of its limits on requests for a while. Whatever was committed stays;
    /// trying again, later, carries on.
    #[error("sync stopped before it finished; try again")]
    Interrupted,
    /// Another engine on this data directory, in this process or another, is syncing, turning
    /// sync on or leaving. Nothing was done.
    #[error("another Bookmole is syncing this library; try again when it has finished")]
    Busy,
    /// The library needs a schema update, and change capture could not be paused for it, so
    /// the update was not made and the library did not open. `0` says why.
    #[error("this library needs an update, and sync could not be paused for it: {0}")]
    CannotPause(String),
    /// The server's log of this library is not the one this device read or wrote: the server
    /// was restored from a backup or rolled back, or lost changes it had accepted. Nothing on
    /// this device is lost, and every sync fails so; this version has no repair. The only way to
    /// sync again is to leave and join again with the recovery code on each device that says so,
    /// which duplicates what leaving warns of. `at` is the position in the log where it was found.
    #[error(
        "the sync server's copy of this library changed in a way this device cannot follow (it \
         was restored from a backup or lost changes); nothing on this device is lost, but this \
         version cannot repair it, so this device no longer syncs"
    )]
    ServerLogChanged { at: u64 },
    /// One change written here is larger than the sync server accepts in a sync, so it cannot be
    /// sent, and nothing written here after it is sent either; what arrives from other devices
    /// is still applied.
    #[error(
        "a change to `{field}` of a row of {collection} is larger than the sync server accepts, \
         so nothing written here since can be sent",
        collection = .row.collection
    )]
    ChangeTooLarge { row: SyncRow, field: String },
    /// Another device removed this one from the library, or it removed itself. The server
    /// refuses everything it asks; what was written here stays, unsent, and is sent once the
    /// device rejoins with the recovery code.
    #[error(
        "this device was removed from the synced library; nothing here is lost, and rejoining \
         with the recovery code sends what was not sent"
    )]
    DeviceRemoved,
    /// The server does not list this device in the library: it lost the record, or the library
    /// under this id is another one.
    #[error("the sync server does not list this device in the library")]
    NotAMember,
    /// The server holds no such library: the address is wrong, or the server deleted its copy
    /// without saying so.
    #[error("the sync server holds no such library")]
    NoSuchLibrary,
    /// The server deleted its copy of the library, as a hosted service may after a subscription
    /// lapsed. Everything on this device stays.
    #[error(
        "the sync server deleted its copy of the synced library; everything on this device is kept"
    )]
    LibraryDeleted,
    /// The library's subscription lapsed: the server still serves what it holds and takes
    /// nothing new. What is written here waits and is sent once it is renewed.
    #[error(
        "the synced library's subscription has lapsed, so the sync server takes no new changes \
         until it is renewed; what is written here waits and is sent then"
    )]
    Lapsed,
    /// The library's subscription lapsed past that: the server serves nothing of the library
    /// until it is renewed, and keeps its copy meanwhile. Nothing here is lost; what is written
    /// here waits and is sent once it is renewed.
    #[error(
        "the synced library's subscription has lapsed, so the sync server serves nothing of it \
         until it is renewed; nothing here is lost"
    )]
    LibraryLapsed,
    /// The server could not confirm the entitlement given to create the library or presented to
    /// renew it: expired, for another library, or not one it can verify.
    #[error("the sync server did not accept that entitlement for this library")]
    EntitlementRefused,
    /// The server creates a library only with an entitlement, and none was given.
    #[error("this sync server creates a library only with an entitlement from its service")]
    EntitlementNeeded,
    /// A create or join was answered that the server lists this device as removed. Its stored
    /// identity was forgotten, since registering it again would restore the removed device, so
    /// running the same create or join again registers a new device.
    #[error(
        "the sync server lists this device as removed from the library, so it was not \
         registered; running the same command again registers it as a new device"
    )]
    RemovedBeforeRegistering,
    /// The library reached the server's storage limit. Nothing is lost.
    #[error("the synced library has reached the sync server's storage limit")]
    LibraryFull,
    /// The library's stored files are over its allowance. Nothing is lost.
    #[error("the synced library's file storage is over its allowance")]
    OverAllowance,
    /// The server lists as many devices in the library as it allows.
    #[error("the synced library has as many devices as the sync server allows")]
    DeviceLimit,
    /// The server does not offer what was asked.
    #[error("this sync server cannot {0}")]
    NotOffered(SyncFeature),
    /// This device's sync secret is in the system keychain, which could not be read: locked,
    /// access refused, or not running. Nothing was changed.
    #[error(
        "the system keychain holding this device's sync secret could not be read; unlock it, let \
         Bookmole use it, and try again"
    )]
    KeychainUnavailable,
    /// A server's or site's address is plain `http://` to a host that is neither this computer
    /// nor on a private network, where anyone on the way could read and change what is sent.
    #[error(
        "that address must start with https://; plain http:// is accepted only for this computer \
         and private networks"
    )]
    NeedsHttps,
    /// The library is not linked to a hosted subscription on this device, or no link was
    /// started to finish.
    #[error("this device is not linked to a hosted subscription; link it first")]
    NotLinked,
    /// The hosted site no longer accepts this device's link: the reader revoked it or unlinked
    /// the library on the site's account page. Linking again puts it right.
    #[error(
        "the site no longer accepts this device's link (it was revoked or the library was \
         unlinked on the account page); link this device again"
    )]
    LinkRevoked,
    /// The site does not know the link being confirmed: it expired, or the answer carrying its
    /// grant was lost on the way. Starting again links the same library.
    #[error("the site no longer knows this link; start linking again")]
    LinkLost,
    /// The site asked for fewer requests; `retry_after` is in seconds.
    #[error("the site is busy; try again in {retry_after} seconds")]
    SiteBusy { retry_after: u64 },
    /// The site could not be reached, or cannot link devices or issue tokens just now.
    #[error("the site could not be reached or is not working just now; try again later")]
    SiteUnavailable,
    /// The site refused a request this version made; `code` is the site's name for it, such as
    /// `invalid_request`. An update of the app may be needed.
    #[error("the site refused the request ({code}); this version of the app may need an update")]
    SiteRefused { code: String },
    /// A link is already under way here: a code waiting for the reader, or a link the reader
    /// confirmed whose grant this device holds. Polling carries it on; abandoning it first lets
    /// a new one start.
    #[error(
        "a link to the site is already under way on this device; finish it, or abandon it before \
         starting another"
    )]
    LinkUnderWay,
    /// Which site hosts the named sync server is not known: none is stored for this library, and
    /// the server is not the one the default site hosts. Name the site.
    #[error("the site that hosts that sync server is not known here; name the site")]
    SiteNeeded,
    /// This library moved to another synced library, and the move stopped before this device
    /// took up the new library's credentials, which are missing here, unreadable, or name another
    /// library. Nothing syncs until following the new library with its recovery code
    /// ([`crate::Engine::follow_sync_library`]) finishes the move; nothing is lost.
    #[error(
        "this library moved to another synced library, whose credentials are not here; follow it \
         with its recovery code to finish the move"
    )]
    MoveUnfinished,
    /// This library syncs with another library than the one the caller saw: another process or
    /// app moved, joined or left it meanwhile. Nothing was done; the status shows the library it
    /// syncs with now.
    #[error(
        "this library now syncs with another library than the one asked about, changed meanwhile \
         by another app or process; nothing was done"
    )]
    LibraryChanged,
    /// A library this device made anew may exist, its create sent and its answer lost or its
    /// move not made, and another move would drop the only credentials that reach it. Making it
    /// anew again ([`crate::Engine::remake_sync_library`]) finishes it; leaving drops it.
    #[error(
        "a library this device made anew may exist on the server; make it anew again to finish \
         it, or leave to drop it"
    )]
    RemakeUnfinished,
}

/// What a sync server may not offer, carried by [`SyncError::NotOffered`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SyncFeature {
    /// Removing a device from the library.
    DeviceRemoval,
    /// Telling a library's status, and taking a renewal from a device.
    LibraryStatus,
}

impl fmt::Display for SyncFeature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SyncFeature::DeviceRemoval => "remove devices",
            SyncFeature::LibraryStatus => "tell a library's status or take a renewal from a device",
        })
    }
}

impl SyncError {
    /// Whether the error comes from reaching or using the server, which [`SyncStatus`] reports
    /// until a sync succeeds.
    fn is_a_problem_to_report(&self) -> bool {
        matches!(
            self,
            SyncError::Unreachable
                | SyncError::Refused { .. }
                | SyncError::ServerFault(_)
                | SyncError::ClockSkew
                | SyncError::SchemaMismatch
                | SyncError::Interrupted
                | SyncError::ServerLogChanged { .. }
                | SyncError::ChangeTooLarge { .. }
                | SyncError::DeviceRemoved
                | SyncError::NotAMember
                | SyncError::NoSuchLibrary
                | SyncError::LibraryDeleted
                | SyncError::Lapsed
                | SyncError::LibraryLapsed
                | SyncError::LibraryFull
                | SyncError::OverAllowance
                | SyncError::DeviceLimit
                | SyncError::MoveUnfinished
                | SyncError::KeychainUnavailable
        )
    }
}

/// Whether this library syncs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    Off,
    /// See [`SyncError::NeedsCredentials`].
    NeedsCredentials,
    On(SyncState),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    /// The library's id, in hex. Not a secret: the server knows it.
    pub library_id: String,
    /// The server's origin, `scheme://host[:port]`, `https` or `http`.
    pub server: String,
    pub device_label: String,
    /// How far into the server's log this library has read; 0 before the first sync.
    pub log_position: u64,
    /// What stopped the last sync in this process, until one succeeds; or what stops every
    /// sync of this library for good, read from the library itself: a server log that is not
    /// the one this device synced with.
    pub last_problem: Option<SyncError>,
    /// The server lists this device without the wrap key or membership proof it registered, or
    /// it registered none (it joined with an earlier version): it will have to join again when
    /// the library's secret is changed.
    pub rejoin_at_secret_change: bool,
    /// When the last sync on this device ended, and whether it succeeded, also after a restart;
    /// `None` before the first.
    pub last_sync: Option<SyncEnded>,
    /// When the last sync that succeeded ended, in unix seconds.
    pub last_succeeded_at: Option<i64>,
    /// Where this device's sync secret is kept.
    pub secrets_kept: SecretsKept,
}

/// Where this device's sync secret, and its link to a hosted site, are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SecretsKept {
    /// In the system keychain.
    Keychain,
    /// In the data directory's identity file, readable by this user only, as this app keeps
    /// them (it was not asked to use the keychain).
    File,
    /// In the identity file, because this system has no keychain this app can use, or none
    /// answered in time.
    FileNoKeychain,
    /// In the identity file, because the system keychain refused them (locked, or access
    /// denied); they move there at a later start once it takes them.
    FileKeychainRefused,
}

/// The code that joins another device to a library. Whoever holds it holds the library: show it
/// to the reader, never log it. `Debug` hides it.
pub struct RecoveryCode(pub(super) Zeroizing<String>);

impl RecoveryCode {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RecoveryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryCode(..)")
    }
}

/// What one [`Engine::sync_now`] did. It says whether things happened, never how many.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each says whether one independent thing happened"
)]
pub struct SyncOutcome {
    /// The sync wrote rows here, besides collecting this device's own edits: changes another
    /// device sent, or rows it could write only now, such as one held back until an edit here
    /// freed it, or a merge of rows found to be one.
    pub received: bool,
    /// Something written here was sent.
    pub sent: bool,
    /// Rows from other devices that could not be written yet, tried again by every sync.
    pub held: Vec<SyncRow>,
    /// Fields edited here and elsewhere at once; the newer edit was kept.
    pub conflicts: Vec<SyncConflict>,
    /// The pull stopped at a change from a device the server does not yet list; later syncs
    /// try it again.
    pub blocked: bool,
    /// Notes from another device whose file path is not a markdown file inside the vault. They
    /// are kept as rows but never read from or written to disk, and are not searchable.
    pub refused_notes: Vec<i64>,
    /// Books whose cover URL changed on another device, and which have no cover sync carries. A
    /// sync downloads none of these; the caller fetches them as it fetches any cover.
    pub covers_to_fetch: Vec<i64>,
    /// A book, copy or reading this sync brought in or changed now makes a possible duplicate
    /// that was not one before: [`crate::Engine::possible_duplicates`] lists them. `None` when
    /// that could not be asked; the sync itself succeeded.
    pub duplicates_arrived: Option<bool>,
    /// The pull stopped at a change a newer version of Bookmole wrote, or sealed under a key this
    /// device does not hold yet: nothing after it is read until Bookmole is updated. What was
    /// written here was still sent.
    pub needs_update: bool,
    /// Another copy of this device's library, such as a copied data directory or a backup
    /// restored elsewhere, syncs as this device. Nothing is held back for it; one copy should
    /// leave and join again.
    pub copied_here: bool,
    /// Two copies of another device's library sync as that one device.
    pub copied_elsewhere: bool,
    /// What happened to book files once the rows were synced; `None` where files do not move on
    /// this device.
    pub files: Option<super::FilesOutcome>,
    /// Rows written here that this sync held back because a change to them is larger than the
    /// server accepts; everything else was sent. [`Engine::sync_rows_too_large`] lists them
    /// until a sync sends them.
    pub too_large: Vec<SyncRowTooLarge>,
    /// What happened to covers sync carries once the rows were synced: those no provider can
    /// give back, which move between devices unasked whatever the file home. `None` where the
    /// library names none.
    pub covers: Option<super::FilesOutcome>,
    /// What happened to notes' files once the rows were synced: written from what other devices
    /// sent, or kept and left for the reader. `None` when no file was written, kept or left.
    pub note_files: Option<crate::note_files::NoteFilesOutcome>,
    /// Books this device removed for good once the sync had read the whole log: their 30 days in
    /// Recently deleted were over here, or the reader asked to remove them now. The sync sent
    /// their removal; other devices follow at their next sync.
    pub removed_for_good: Vec<crate::GoneBook>,
    /// Books another device removed for good while this device showed them in the library: a
    /// restore made here reached the server after the removal, or the removal had not reached
    /// this device. Their notes stay, with no book.
    pub removed_elsewhere: Vec<crate::GoneBook>,
    /// New books in Recently deleted, each holding work written here on a book another device
    /// removed for good without having seen that work. Marked as newer work.
    pub late_work_moved: Vec<MovedWork>,
    /// The ids of the notices this sync kept of what it told, as [`Engine::sync_notices`] lists
    /// them until marked seen: a caller that shows this outcome marks them seen.
    pub notices: Vec<super::SyncNoticeMark>,
}

/// Work written here on a book another device removed for good without having seen it, moved to
/// a new book in Recently deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedWork {
    /// The new book.
    pub book_id: i64,
    /// The new book's title.
    pub title: String,
    /// The book removed for good, as this device knew it.
    pub original: crate::GoneBook,
}

/// A row named by its table and its key as the JSON array of its key columns (`[7]` for a row
/// with an integer id), or no key when it has no row here yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRow {
    pub collection: String,
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConflict {
    pub row: SyncRow,
    pub field: String,
    /// Whether the field now holds the other device's edit rather than this one's.
    pub remote_won: bool,
    /// The book and note the row belongs to, as the sync left it.
    pub place: SyncRowPlace,
}

/// One sync at a time per engine, on a connection of its own.
#[derive(Default)]
pub(crate) struct Slot {
    pub(crate) held: tokio::sync::Mutex<Held>,
    problem: std::sync::Mutex<Option<SyncError>>,
    /// The file pass cannot read where its files stand once it has moved them, once.
    #[cfg(test)]
    pub(crate) fail_statuses_after_transfer: std::sync::atomic::AtomicBool,
    /// How many times a file pass answered a book file "not now".
    #[cfg(test)]
    pub(crate) answered_away: Arc<std::sync::atomic::AtomicUsize>,
    /// The turn of the one run of file transfers at a time; taken after `held` where both are.
    pub(crate) files: tokio::sync::Mutex<()>,
    pub(crate) auto: super::auto::Memory,
    /// Where this device's sync secrets go, when not into its identity file.
    pub(crate) keychain: std::sync::RwLock<Option<Arc<dyn Keychain>>>,
    /// The link to a hosted site being confirmed, which lives in memory only.
    pub(crate) link: tokio::sync::Mutex<Option<super::hosted::PendingLink>>,
    /// What the status shows of that link while a poll holds it.
    pub(crate) link_shown: std::sync::Mutex<Option<super::hosted::LinkShown>>,
    /// The turn of the one finish of a hosted link at a time.
    pub(crate) finishing: tokio::sync::Mutex<()>,
    /// What the keychain answered when it last did not take this device's secrets, in this
    /// process; `None` once it took them.
    pub(crate) keychain_refusal: Arc<std::sync::Mutex<Option<KeychainError>>>,
}

impl Slot {
    pub(crate) fn refused_keychain(&self) -> Option<KeychainError> {
        *self
            .keychain_refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn with_keychain(keychain: Option<Arc<dyn Keychain>>) -> Slot {
        Slot {
            keychain: std::sync::RwLock::new(keychain),
            ..Slot::default()
        }
    }
}

/// The turn of the one sync, create or join running at a time. It holds no connection between
/// them: each attempt opens its own and closes it before the next, so nothing that might hold
/// the write lock outlives the attempt that took it.
#[derive(Default)]
pub(crate) struct Held {
    /// How long the last create, join or sync held the write lock since it last paused, and
    /// when it ended: a sync that follows within the pace's pause starts from it.
    pub(crate) last: Option<(Duration, std::time::Instant)>,
    /// The library the kernel said this database moved to, when the last sync was refused for it.
    pub(crate) moved_to: Option<fongo_sync_client::protocol::LibraryId>,
    /// Where a move stops, as a process that stops there would.
    #[cfg(test)]
    pub(crate) stop_move: Option<super::moving::MoveStop>,
    #[cfg(test)]
    pub(crate) opened: usize,
    #[cfg(test)]
    pub(crate) busy_retries: usize,
    /// Each step of installing a create or a join took, and when it ended.
    #[cfg(test)]
    pub(crate) install_steps: Vec<(Duration, std::time::Instant)>,
    /// Stop installing after this many steps, as a process that stops part-way would.
    #[cfg(test)]
    pub(crate) stop_after_steps: Option<usize>,
    /// Rows each step of installing takes, in place of the receiver's.
    #[cfg(test)]
    pub(crate) step_rows: Option<usize>,
    /// Told in each gap between steps of installing, which waits until the test answers.
    #[cfg(test)]
    pub(crate) gaps: Option<tokio::sync::mpsc::UnboundedSender<tokio::sync::oneshot::Sender<()>>>,
    /// How installing paces its steps, in place of the engine's pace.
    #[cfg(test)]
    pub(crate) pace: Option<fongo_sync_client::Pace>,
    /// Leaving fails where it would remove change capture, as a process that stops there would.
    #[cfg(test)]
    pub(crate) fail_uninstall: bool,
    /// How long leaving waits for the sync lock, in place of [`LEAVE_WAIT`].
    #[cfg(test)]
    pub(crate) leave_wait: Option<Duration>,
}

impl Held {
    /// [`Held::last`], as the [`Receiver::held`] of a sync about to begin.
    fn carried(&self, pace: &fongo_sync_client::Pace) -> Duration {
        self.last
            .filter(|(_, ended)| ended.elapsed() < pace.pause)
            .map_or(Duration::ZERO, |(held, _)| held)
    }
}

/// A connection of a sync's own, opened from the pool's options and never one of the pool's,
/// fresh for every attempt, so it never carries a transaction in. [`SyncConnection::close`]
/// closes it and waits until it is closed, which is what lets the next writer in at once.
/// Dropped unclosed, as when the future running a sync is dropped or panics, sqlx closes it on
/// its worker thread straight away, ending any transaction it held; nothing waits for that.
pub(super) struct SyncConnection(Option<SqliteConnection>);

impl SyncConnection {
    pub(super) async fn open(engine: &Engine, held: &mut Held) -> Result<SyncConnection> {
        let options = (*engine.storage.pool().connect_options())
            .clone()
            .busy_timeout(BUSY_TIMEOUT);
        let conn = options.connect().await?;
        #[cfg(test)]
        {
            held.opened += 1;
        }
        #[cfg(not(test))]
        let _ = held;
        Ok(SyncConnection(Some(conn)))
    }

    pub(super) fn get(&mut self) -> &mut SqliteConnection {
        self.0
            .as_mut()
            .expect("a sync connection is used only until it is closed")
    }

    pub(super) async fn close(mut self) {
        if let Some(conn) = self.0.take() {
            conn.close().await.ok();
        }
    }
}

/// The data directory's sync lock: one sync, create, join or leave at a time across every engine
/// on it, in this process or another. An OS advisory lock on an empty file that is never removed,
/// since removing it would let two holders lock two different files; it is released when this is
/// dropped, and by the OS when the process ends. Taken only after [`Slot::held`], so the engine's
/// own operations queue there and never meet their own lock here.
pub(crate) struct SyncLock {
    _file: std::fs::File,
}

impl SyncLock {
    pub(crate) const FILE_NAME: &str = "sync.lock";

    /// The lock, or [`SyncError::Busy`] at once if another holds it.
    pub(crate) fn take(dir: &std::path::Path) -> Result<SyncLock> {
        std::fs::create_dir_all(dir)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(Self::FILE_NAME))?;
        match file.try_lock() {
            Ok(()) => Ok(SyncLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(SyncError::Busy.into()),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// How long leaving waits for another engine's sync to finish before it gives up.
pub(super) const LEAVE_WAIT: Duration = Duration::from_secs(5);
const LEAVE_POLL: Duration = Duration::from_millis(100);

/// Attempts after the first when another writer holds the database, and the first wait.
const BUSY_RETRIES: u32 = 4;
const BUSY_BACKOFF: Duration = Duration::from_millis(100);
/// Shorter than the pool's: a sync that finds the database locked gives way and tries again
/// rather than wait, since in rollback-journal mode two waiting writers can only fail anyway.
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

/// Rounds one sync runs again after another sync on the same database held its changes back.
const SENDING_ELSEWHERE_ROUNDS: u32 = 2;

pub(super) const LABEL_MAX: usize = 64;

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(super) fn label(device_label: &str) -> Result<String> {
    let label = device_label.trim();
    if label.is_empty() || label.chars().count() > LABEL_MAX || label.chars().any(char::is_control)
    {
        return Err(EngineError::InvalidInput(format!(
            "a device label is 1 to {LABEL_MAX} characters, with no line breaks"
        )));
    }
    Ok(label.to_owned())
}

impl Engine {
    /// This device's identity file, with the keychain its secrets go to.
    pub(super) fn identities(&self) -> Identities {
        Identities {
            path: self.config.sync_identity.clone(),
            keychain: self
                .sync
                .keychain
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            refusal: self.sync.keychain_refusal.clone(),
        }
    }

    /// Moves the secrets of an identity file that holds them, as an earlier version wrote, into
    /// the keychain. Best effort, and only when no other engine is syncing: the file still
    /// works where they stay. A keychain that refused once is not asked again by this process,
    /// so a locked one that does not answer delays one start, not each.
    pub(crate) async fn move_sync_secret_to_keychain(&self) {
        static REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let identities = self.identities();
        if identities.keychain.is_none()
            || !identities.path.exists()
            || REFUSED.load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let Ok(_held) = self.sync.held.try_lock() else {
            return;
        };
        let Ok(_lock) = self.sync_lock() else {
            return;
        };
        match identities.move_to_keychain().await {
            Ok(true) => tracing::info!("moved this device's sync secret into the system keychain"),
            Ok(false) => {
                if self.sync.refused_keychain().is_some() {
                    REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Err(error) => tracing::warn!(
                error = %error,
                "could not move this device's sync secret into the system keychain"
            ),
        }
    }

    /// Tries again to remove the keychain items left over ([`Engine::sync_keychain_items_left`]),
    /// as a library opens, while no other engine holds the sync lock.
    pub(crate) async fn remove_keychain_left_at_open(&self) {
        if !self.identities().left().is_ok_and(|left| !left.is_empty()) {
            return;
        }
        let Ok(_held) = self.sync.held.try_lock() else {
            return;
        };
        let Ok(_lock) = self.sync_lock() else {
            return;
        };
        self.remove_keychain_left().await;
    }

    /// Tries again to remove the keychain items left over, under the sync lock. Best effort.
    pub(super) async fn remove_keychain_left(&self) {
        if let Err(error) = self.identities().remove_left().await {
            tracing::warn!(%error, "could not try again to remove keychain items left over");
        }
    }

    /// How many keychain items holding sync secrets this device no longer uses are left over,
    /// because the keychain refused to remove them when the device left a library or moved from
    /// one, or took them too late to be used. Each sync, move, create, join and leave tries
    /// again, as does opening the library. Reads no secret.
    pub fn sync_keychain_items_left(&self) -> Result<usize> {
        self.identities().left_to_remove()
    }

    fn in_memory(&self) -> bool {
        self.config.db_url.contains(":memory:")
    }

    pub(super) async fn sync_installed(&self) -> Result<bool> {
        let mut conn = self.storage.pool().acquire().await?;
        super::installed(&mut conn).await
    }

    pub(super) fn sync_lock(&self) -> Result<SyncLock> {
        SyncLock::take(self.data_dir())
    }

    pub(super) fn data_dir(&self) -> &std::path::Path {
        self.config
            .sync_identity
            .parent()
            .unwrap_or(std::path::Path::new("."))
    }

    pub(super) fn refuse_in_memory(&self) -> Result<()> {
        if self.in_memory() {
            return Err(EngineError::InvalidInput(
                "sync needs a library stored on disk".into(),
            ));
        }
        Ok(())
    }

    /// Whether this library syncs, and with what. Never waits for a sync in progress. Fails with
    /// [`SyncError::SchemaMismatch`] where a newer version wrote the library's sync tables or this
    /// device's identity.
    pub async fn sync_status(&self) -> Result<SyncStatus> {
        if !self.sync_installed().await? {
            return Ok(SyncStatus::Off);
        }
        let identity = match self.identities().peek()? {
            Stored::Found(identity) => identity,
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            Stored::Missing | Stored::Unreadable => return Ok(SyncStatus::NeedsCredentials),
        };
        let library = identity.library;
        let mut conn = self.storage.pool().acquire().await?;
        let log_position = fongo_sync_client::cursor(&mut conn, library)
            .await
            .map_err(engine_error)?;
        let fault = fongo_sync_client::log_fault(&mut conn, library)
            .await
            .map_err(engine_error)?;
        let last_problem = match fault {
            Some(fault) => Some(SyncError::ServerLogChanged { at: fault.seq() }),
            None => self
                .sync
                .problem
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        };
        let named: Option<String> =
            sqlx::query_scalar("SELECT name FROM device_names WHERE device_id = ?")
                .bind(identity.device.to_hex())
                .fetch_optional(&mut *conn)
                .await?;
        let kept = report::read(self.data_dir());
        let secrets_kept = if identity.in_keychain {
            SecretsKept::Keychain
        } else if self.identities().keychain.is_none() {
            SecretsKept::File
        } else {
            match self.sync.refused_keychain() {
                Some(KeychainError::Unavailable) => SecretsKept::FileNoKeychain,
                Some(KeychainError::Failed) => SecretsKept::FileKeychainRefused,
                None => SecretsKept::File,
            }
        };
        Ok(SyncStatus::On(SyncState {
            library_id: library.to_hex(),
            server: identity.origin.as_str().to_owned(),
            device_label: named.unwrap_or_else(|| identity.device_label.clone()),
            log_position,
            last_problem,
            rejoin_at_secret_change: identity.registration != Registration::Member,
            last_sync: kept.last_sync(),
            last_succeeded_at: kept.succeeded_at,
            secrets_kept,
        }))
    }

    /// The rows written here that the last sync held back whole because a change to them is
    /// larger than the sync server accepts, each with the book and note it belongs to as it
    /// stands now: show the reader what to shorten. Everything else syncs; a sync after the value
    /// is shortened sends the row. Empty when sync is off or no sync has ended here.
    pub async fn sync_rows_too_large(&self) -> Result<Vec<SyncRowTooLarge>> {
        if !self.sync_installed().await? {
            return Ok(Vec::new());
        }
        let kept = report::read(self.data_dir()).too_large;
        let mut conn = self.storage.pool().acquire().await?;
        let mut out = Vec::with_capacity(kept.len());
        for KeptRow {
            collection,
            key,
            field,
        } in kept
        {
            let place = report::place_of(&mut conn, &collection, Some(&key)).await?;
            out.push(SyncRowTooLarge {
                row: SyncRow {
                    collection,
                    key: Some(key),
                },
                field,
                place,
            });
        }
        Ok(out)
    }

    /// Makes a new synced library on the server at `server_url` from this one, with this device
    /// as its first member, and returns its recovery code. Show the code to the reader: it is
    /// the only way to join another device, and to get back in if every device is lost.
    pub async fn create_sync_library(
        &self,
        server_url: &str,
        device_label: &str,
    ) -> Result<RecoveryCode> {
        let origin = Origin::parse(server_url)?;
        let transport = HttpTransport::new(origin.clone())?;
        self.create_sync_library_via(origin, device_label, &transport)
            .await
    }

    pub(crate) async fn create_sync_library_via<T: Transport>(
        &self,
        origin: Origin,
        device_label: &str,
        transport: &T,
    ) -> Result<RecoveryCode> {
        self.create_entitled_via(origin, device_label, None, transport)
            .await
    }

    /// [`Engine::create_sync_library`] on a server that requires an entitlement to create a
    /// library: `entitlement` is the token its operator issued, sent with this request alone and
    /// never stored or logged. A server that requires none ignores it.
    ///
    /// The device's credentials are stored before the server is asked, so a create whose answer
    /// was lost, or whose token was refused, is repeated by calling again, with the same token or
    /// a fresh one: it registers nothing twice. [`SyncError::EntitlementRefused`] when the server
    /// could not confirm the token.
    pub async fn create_sync_library_with_entitlement(
        &self,
        server_url: &str,
        device_label: &str,
        entitlement: &str,
    ) -> Result<RecoveryCode> {
        let origin = Origin::parse(server_url)?;
        let transport = HttpTransport::new(origin.clone())?;
        self.create_entitled_via(origin, device_label, Some(entitlement), &transport)
            .await
    }

    pub(crate) async fn create_entitled_via<T: Transport>(
        &self,
        origin: Origin,
        device_label: &str,
        entitlement: Option<&str>,
        transport: &T,
    ) -> Result<RecoveryCode> {
        Box::pin(self.create_via(origin, device_label, entitlement, transport, false)).await
    }

    /// A create; `finishing_link` when it finishes a hosted link with the grant stored for it,
    /// which any other create would replace.
    pub(super) async fn create_via<T: Transport>(
        &self,
        origin: Origin,
        device_label: &str,
        entitlement: Option<&str>,
        transport: &T,
        finishing_link: bool,
    ) -> Result<RecoveryCode> {
        self.refuse_in_memory()?;
        let device_label = label(device_label)?;
        let mut held = self.sync.held.lock().await;
        let _lock = self.sync_lock()?;
        if self.sync_installed().await? {
            return Err(SyncError::AlreadyOn.into());
        }
        if !finishing_link {
            Box::pin(self.refuse_link_under_way()).await?;
        }
        self.drop_next().await?;
        let (credentials, hosted) = match self.unfinished(&origin, Purpose::Create).await? {
            Some(stored) => stored,
            None => (Credentials::for_new_library().map_err(engine_error)?, None),
        };
        let code = RecoveryCode(Zeroizing::new(credentials.recovery_code()));
        let max = fongo_sync_client::max_envelope(transport)
            .await
            .map_err(engine_error)?;
        let mut identity = Identity {
            origin,
            device_label,
            credentials,
            purpose: Purpose::Create,
            registration: Registration::Pending,
            hosted,
            format: 0,
        };
        self.identities().write(&identity).await?;
        let registered = match entitlement {
            Some(token) => {
                fongo_sync_client::create_library_with_entitlement(
                    transport,
                    &identity.credentials,
                    token,
                    now,
                )
                .await
            }
            None => {
                fongo_sync_client::create_library_with(transport, &identity.credentials, now).await
            }
        };
        let registered = match registered {
            Err(e) if e.standing() == Some(Standing::NotEntitled) => {
                return Err(match entitlement {
                    Some(_) => entitlement_error(e),
                    None => SyncError::EntitlementNeeded.into(),
                });
            }
            // The library a create whose answer was lost made has been deleted since, and its id
            // is never made again: the next create makes new credentials. A lapsed one keeps
            // them, since renewing restores it.
            Err(ClientError::Server {
                code: ErrorCode::LibraryDeleted,
                ..
            }) => {
                self.identities().remove().await?;
                return Err(SyncError::LibraryDeleted.into());
            }
            answer => answer,
        };
        identity.registration = self.registration(registered).await?;
        self.install_identity(&mut held, &identity, max).await?;
        self.name_this_device(&identity).await;
        Ok(code)
    }

    /// Joins this library to the synced library `recovery_code` names, on the server at
    /// `server_url`. Rows here are kept and sent by the first [`Engine::sync_now`], which also
    /// brings in the library's; rows both hold as the same book or highlight become one.
    pub async fn join_sync_library(
        &self,
        server_url: &str,
        recovery_code: &str,
        device_label: &str,
    ) -> Result<()> {
        let origin = Origin::parse(server_url)?;
        let transport = HttpTransport::new(origin.clone())?;
        self.join_sync_library_via(origin, recovery_code, device_label, &transport)
            .await
    }

    pub(crate) async fn join_sync_library_via<T: Transport>(
        &self,
        origin: Origin,
        recovery_code: &str,
        device_label: &str,
        transport: &T,
    ) -> Result<()> {
        self.refuse_in_memory()?;
        let device_label = label(device_label)?;
        let mut held = self.sync.held.lock().await;
        let _lock = self.sync_lock()?;
        if self.sync_installed().await? {
            return Err(SyncError::AlreadyOn.into());
        }
        Box::pin(self.refuse_link_under_way()).await?;
        self.drop_next().await?;
        let fresh = Credentials::for_recovery_code(recovery_code).map_err(engine_error)?;
        let credentials = match self.unfinished(&origin, Purpose::Join).await? {
            Some((stored, _)) if stored.recovery_code() == fresh.recovery_code() => stored,
            _ => fresh,
        };
        let max = fongo_sync_client::max_envelope(transport)
            .await
            .map_err(engine_error)?;
        let mut identity = Identity {
            origin,
            device_label,
            credentials,
            purpose: Purpose::Join,
            registration: Registration::Pending,
            hosted: None,
            format: 0,
        };
        self.identities().write(&identity).await?;
        let registered =
            fongo_sync_client::join_library_with(transport, &identity.credentials, now).await;
        identity.registration = self.registration(registered).await?;
        self.install_identity(&mut held, &identity, max).await?;
        self.name_this_device(&identity).await;
        Ok(())
    }

    /// The credentials a create or join for `purpose` on `origin` stored and did not finish, as
    /// when its answer was lost: registering them again registers nothing twice. Asked only
    /// while sync is off. With them, the hosted site they were linked through, if any.
    /// A file a newer version wrote is refused, never overwritten.
    pub(super) async fn unfinished(
        &self,
        origin: &Origin,
        purpose: Purpose,
    ) -> Result<Option<(Credentials, Option<Hosted>)>> {
        Ok(match self.identities().read().await? {
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            Stored::Found(stored) if stored.purpose == purpose && stored.origin == *origin => {
                let Identity {
                    credentials,
                    hosted,
                    ..
                } = *stored;
                Some((credentials, hosted))
            }
            _ => None,
        })
    }

    /// What a registration's answer says of the device: an error unless the server lists it. A
    /// listing with another wrap key or membership proof is a registration all the same: the
    /// device syncs, but cannot be sent a new library secret. Told the device was removed, it
    /// drops the stored credentials, since registering a removed key again restores it: a
    /// repeat registers a new device instead.
    pub(super) async fn registration(
        &self,
        answer: std::result::Result<Registered, ClientError>,
    ) -> Result<Registration> {
        match answer {
            Ok(Registered {
                wrap: WrapListing::Kept,
                proof_kept: true,
                ..
            }) => Ok(Registration::Member),
            Ok(_) | Err(ClientError::RegisteredOtherwise { .. }) => Ok(Registration::NotMember),
            Err(ClientError::Server {
                code: ErrorCode::DeviceRemoved,
                ..
            }) => {
                self.identities().remove().await?;
                Err(SyncError::RemovedBeforeRegistering.into())
            }
            Err(e) => Err(engine_error(e)),
        }
    }

    /// Records that the server registered the identity, then installs change capture. The
    /// install is a first step that records the rows already here, then steps that adopt them,
    /// each a transaction of its own paced as a sync paces its own, so the rest of the app keeps
    /// using the database meanwhile. Once the first step has committed the library syncs: a
    /// later step that fails leaves the rest to the next sync, which carries on from there. An
    /// install whose first step fails leaves sync off with the identity stored, so that the
    /// create or join can be repeated without registering anything twice.
    ///
    /// `max` is the server's limit on envelopes, read before registering: installing holds back
    /// a row here too long to send, rather than putting it where it would stop every sync.
    async fn install_identity(
        &self,
        held: &mut Held,
        identity: &Identity,
        max: Option<u64>,
    ) -> Result<()> {
        self.identities().write(identity).await?;
        let replica = replica()?.with_max_envelope(max);
        let mut receiver = Receiver {
            vault: Some(self.config.vault_dir.clone()),
            ..Receiver::default()
        };
        #[cfg(test)]
        {
            receiver.faults.pace = held.pace;
        }
        let mut conn = SyncConnection::open(self, held).await?;
        let began = std::time::Instant::now();
        let first =
            match install_step(conn.get(), &replica, Step::Install, held, &mut receiver).await {
                Ok(first) => first,
                Err(e) => {
                    conn.close().await;
                    return Err(engine_error(e));
                }
            };
        receiver.held = began.elapsed();
        if first.more
            && let Err(error) = adopt_found(conn.get(), &replica, held, &mut receiver).await
        {
            tracing::warn!(
                error = %engine_error(error),
                "sync is on, but adopting this library's rows stopped part-way; the next sync carries on"
            );
        }
        conn.close().await;
        held.last = Some((receiver.held, std::time::Instant::now()));
        self.schedule_anew();
        Ok(())
    }

    /// The recovery code of the library this one syncs with.
    pub async fn sync_recovery_code(&self) -> Result<RecoveryCode> {
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        match self.identities().read().await? {
            Stored::Found(identity) => Ok(RecoveryCode(Zeroizing::new(
                identity.credentials.recovery_code(),
            ))),
            Stored::Newer => Err(SyncError::SchemaMismatch.into()),
            Stored::Missing | Stored::Unreadable => Err(SyncError::NeedsCredentials.into()),
        }
    }

    /// Stops syncing on this device. Every row here stays as it is; this device's identity, with
    /// its secret, and change capture are removed, so a later create or join makes it a new
    /// device that adopts the rows here as a join does.
    ///
    /// Joining the same library again therefore duplicates, on every device, each row that has
    /// no natural identity: books without an ISBN with their highlights, every copy and every
    /// reading, and lists with their entries. Books with an ISBN, their highlights, notes and
    /// rating scales match up.
    ///
    /// It waits for a sync, create or join running in this engine, and a few seconds for one in
    /// another engine on the data directory, then gives up with [`SyncError::Busy`], having
    /// changed nothing. It needs no server and tells none, so the server goes on listing this
    /// device; [`Engine::remove_sync_device`] naming this device, first, removes it there. The
    /// names of the library's devices go with it. Leaving a library that does not sync removes
    /// any identity left in the data directory and is otherwise nothing. A link to a hosted site
    /// goes too, being confirmed or confirmed: its grant leaves with the identity, and the site
    /// keeps listing it until the reader revokes it on the account page.
    pub async fn leave_sync_library(&self) -> Result<()> {
        let mut link = self.sync.link.lock().await;
        let mut held = self.sync.held.lock().await;
        let _files = self.sync.files.lock().await;
        #[cfg(test)]
        let wait = held.leave_wait.unwrap_or(LEAVE_WAIT);
        #[cfg(not(test))]
        let wait = LEAVE_WAIT;
        let _lock = self.sync_lock_within(wait).await?;
        held.last = None;
        if matches!(self.identities().peek()?, Stored::Newer) {
            return Err(SyncError::SchemaMismatch.into());
        }
        *link = None;
        // The credentials a stopped move stored first, then the identity: a stop between the
        // identity and the uninstall leaves `NeedsCredentials`, which syncs nothing and which
        // leaving again finishes, never a secret on disk under a status of off.
        self.drop_next().await?;
        self.identities().remove().await?;
        self.remove_keychain_left().await;
        #[cfg(test)]
        if held.fail_uninstall {
            return Err(SyncError::Interrupted.into());
        }
        self.uninstall().await?;
        report::remove(self.data_dir())?;
        self.forget_revoked_site()?;
        super::auto::remove(self.data_dir())?;
        *self
            .sync
            .problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        Ok(())
    }

    pub(super) fn set_problem(&self, problem: SyncError) {
        *self
            .sync
            .problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(problem);
    }

    /// Forgets the last sync's problem if `solved` says this put it right.
    pub(super) fn clear_problem(&self, solved: impl Fn(&SyncError) -> bool) {
        let mut problem = self
            .sync
            .problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if problem.as_ref().is_some_and(solved) {
            *problem = None;
        }
    }

    pub(super) async fn sync_lock_within(&self, wait: Duration) -> Result<SyncLock> {
        let began = std::time::Instant::now();
        loop {
            match self.sync_lock() {
                Err(EngineError::Sync(SyncError::Busy)) if began.elapsed() < wait => {
                    tokio::time::sleep(LEAVE_POLL).await;
                }
                taken => return taken,
            }
        }
    }

    /// Drops the kernel's tables and triggers, every one, the client's state among them.
    /// Removes the kernel's tables, and the notices and device names syncing kept, on the one
    /// connection that drops them: another may still hold the schema from before, where kernel
    /// tables left partly in place leave a capture trigger naming a table already gone.
    async fn uninstall(&self) -> Result<()> {
        let mut conn = self.storage.pool().acquire().await?;
        let mut tx = begin::write_on(&mut conn).await.map_err(db_error)?;
        replica()?.uninstall(&mut tx).await.map_err(kernel_error)?;
        Storage::forget_sync_notices(&mut tx).await?;
        sqlx::query("DELETE FROM device_names")
            .execute(&mut *tx)
            .await?;
        tx.commit().await.map_err(db_error)?;
        drop(conn);
        self.storage.reread_schema().await
    }

    /// Sends what was written here since the last sync and applies what other devices sent,
    /// until the server's log is read to its end. One runs at a time; a second waits for the
    /// first. A failure leaves whatever was committed, and the next sync carries on from it.
    ///
    /// Once the rows are synced, and where this device keeps the library's files in the book
    /// store, it sends the files the server lacks and fetches those asked for here, without the
    /// sync lock; what that did, or why it stopped, is [`SyncOutcome::files`], and never fails
    /// the sync.
    pub async fn sync_now(&self) -> Result<SyncOutcome> {
        self.sync_now_with(HttpTransport::new, Receiver::default())
            .await
    }

    pub(crate) async fn sync_now_with<T: Transport>(
        &self,
        transport: impl FnOnce(Origin) -> Result<T>,
        receiver: Receiver,
    ) -> Result<SyncOutcome> {
        let held = self.sync.held.lock().await;
        let lock = self.sync_lock()?;
        self.sync_now_holding(held, lock, transport, receiver).await
    }

    /// [`Engine::sync_now`] with the engine's turn and the data directory's sync lock taken.
    pub(super) async fn sync_now_holding<T: Transport>(
        &self,
        mut held: tokio::sync::MutexGuard<'_, Held>,
        lock: SyncLock,
        transport: impl FnOnce(Origin) -> Result<T>,
        mut receiver: Receiver,
    ) -> Result<SyncOutcome> {
        receiver.vault = Some(self.config.vault_dir.clone());
        receiver.clock_ahead = self.removal_now() - crate::storage::now_unix();
        let attempt = self.sync_starting().await;
        let rows = self.sync_rows(&mut held, transport, receiver).await;
        // What stopped the sync before its rounds began, as a keychain that cannot be asked for
        // the identity: the rounds record the rest.
        if let Err(EngineError::Sync(problem)) = &rows
            && problem.is_a_problem_to_report()
        {
            self.set_problem(problem.clone());
        }
        self.sync_ended(
            attempt,
            match &rows {
                Ok((rows, ..)) => rows.as_ref().err(),
                Err(e) => Some(e),
            },
        );
        drop(lock);
        drop(held);
        let (rows, identity, transport) = rows?;
        let mut outcome = rows?;
        let moved = self.move_files(&transport, &identity).await;
        outcome.files = moved.books;
        outcome.covers = moved.covers;
        Box::pin(self.keep_told(&mut outcome)).await;
        Ok(outcome)
    }

    /// The rows of [`Engine::sync_now`], under the sync lock, with what its files need: the
    /// identity and transport, also when the rows failed.
    async fn sync_rows<T: Transport>(
        &self,
        held: &mut Held,
        transport: impl FnOnce(Origin) -> Result<T>,
        mut receiver: Receiver,
    ) -> Result<(Result<SyncOutcome>, Box<Identity>, T)> {
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        let identity = match self.identities().read().await? {
            Stored::Found(identity) => identity,
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            Stored::Missing | Stored::Unreadable => {
                return Err(SyncError::NeedsCredentials.into());
            }
        };
        if identity.of_earlier_format() {
            self.identities().write(&identity).await?;
        }
        let mut identity = identity;
        self.forget_grant_revoked(&mut identity).await?;
        self.remove_keychain_left().await;
        let transport = transport(identity.origin.clone())?;
        self.name_this_device(&identity).await;
        receiver.held = held.carried(&receiver.pace());
        held.last = None;
        let mut device = identity.credentials.device_id().to_hex();
        receiver.wrote = report::Wrote::marking(self.data_dir(), device.clone());
        let noticed = self.storage.last_removal_notice().await?;
        let mut moved = false;
        let result = loop {
            let result = match self
                .sync_rounds(held, &identity, &transport, &mut receiver)
                .await
            {
                Ok(outcome) => {
                    let outcome = self
                        .remove_after_sync(held, &identity, &transport, &mut receiver, outcome)
                        .await;
                    self.say_removals(outcome, noticed).await
                }
                Err(e) => Err(e),
            };
            // A move that stopped before its switch: finished, the new library is synced at once
            // where it is on the same server.
            let Some(to) = held.moved_to.take() else {
                break result;
            };
            if let Err(error) = self.finish_move(to).await {
                break Err(error);
            }
            if moved {
                break result;
            }
            moved = true;
            match self.identities().read().await? {
                Stored::Found(next) if next.origin == identity.origin => {
                    identity = next;
                    device = identity.credentials.device_id().to_hex();
                    receiver.wrote = report::Wrote::marking(self.data_dir(), device.clone());
                }
                _ => break result,
            }
        };
        if result.is_ok() {
            held.last = Some((receiver.held, std::time::Instant::now()));
        }
        let wrote = receiver.wrote.any();
        // Marks again if it wrote rows, now that they are committed, while the sync lock is
        // still held.
        drop(receiver);
        if !wrote && result.as_ref().is_ok_and(shows_something_new) {
            report::arrived(self.data_dir(), &device);
        }
        self.keep_report(result.as_ref().ok());
        let mut problem = self
            .sync
            .problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &result {
            Ok(_) => *problem = None,
            Err(EngineError::Sync(e)) if e.is_a_problem_to_report() => *problem = Some(e.clone()),
            Err(_) => {}
        }
        Ok((result, identity, transport))
    }

    /// The removal that follows a sync which read the whole log: the file fields of books
    /// removed for good here before are cleared, every book due by this device's count is removed
    /// for good, and the sync runs again at once to send that, which narrows the time in which a
    /// restore made elsewhere can lose to it. A sync whose pull stopped short removes nothing. A
    /// failure is logged and leaves the rest to the next sync: what was removed is kept, and its
    /// removal goes with whatever sync comes next.
    async fn remove_after_sync<T: Transport>(
        &self,
        held: &mut Held,
        identity: &Identity,
        transport: &T,
        receiver: &mut Receiver,
        mut outcome: SyncOutcome,
    ) -> SyncOutcome {
        if outcome.blocked || outcome.needs_update {
            return outcome;
        }
        let mut again = self.purge_removed(identity).await;
        let gone = match self.remove_due().await {
            Ok(gone) => gone,
            Err(error) => {
                tracing::warn!(class = ?crate::ErrorClass::from(&error), "could not remove books for good");
                Vec::new()
            }
        };
        again |= !gone.is_empty();
        for round in 0..2 {
            if !again {
                break;
            }
            match self.sync_rounds(held, identity, transport, receiver).await {
                Ok(next) => fold_outcome(&mut outcome, next),
                Err(error) => {
                    tracing::warn!(class = ?crate::ErrorClass::from(&error), "could not send books removed for good; the next sync sends them");
                    break;
                }
            }
            again = round == 0 && !gone.is_empty() && self.purge_removed(identity).await;
        }
        outcome
    }

    /// Fills the outcome's removals from the notices written since `after`.
    async fn say_removals(&self, mut outcome: SyncOutcome, after: i64) -> Result<SyncOutcome> {
        for notice in self.storage.removal_notices_after(after).await? {
            match notice.kind {
                crate::RemovalNoticeKind::Removed => outcome.removed_for_good.push(notice.book),
                crate::RemovalNoticeKind::RemovedElsewhere => {
                    outcome.removed_elsewhere.push(notice.book);
                }
                crate::RemovalNoticeKind::Moved => {
                    let Some(book_id) = notice.book_id else {
                        continue;
                    };
                    if let Some(book) = self.storage.get_book(book_id).await? {
                        outcome.late_work_moved.push(MovedWork {
                            book_id,
                            title: book.title.unwrap_or_default(),
                            original: notice.book,
                        });
                    }
                }
            }
        }
        Ok(outcome)
    }

    /// Clears, through the kernel's purge, the file fields of books removed for good here once
    /// their deletion is collected, so that no change names their covers and the server can let
    /// them go once every device has. Whether anything was cleared, which a sync must send. A
    /// failure is logged, and the purge stays owed.
    async fn purge_removed(&self, identity: &Identity) -> bool {
        match self.purge_removed_in(identity).await {
            Ok(cleared) => cleared,
            Err(error) => {
                tracing::warn!(class = ?crate::ErrorClass::from(&error), "could not clear the files of books removed for good");
                false
            }
        }
    }

    async fn purge_removed_in(&self, identity: &Identity) -> Result<bool> {
        if !self.storage.purge_owed().await? {
            return Ok(false);
        }
        let replica = replica()?;
        let mut from = None;
        let mut cleared = false;
        loop {
            let mut conn = self.storage.pool().acquire().await?;
            let purged = replica
                .purge_step(&mut conn, u64::MAX, from.as_ref(), PURGE_ROWS)
                .await
                .map_err(kernel_error)?;
            super::note_files(
                &mut conn,
                identity.credentials.library_id(),
                &purged.files,
                now(),
            )
            .await?;
            cleared |= purged.cleared > 0;
            match purged.next {
                Some(next) => from = Some(next),
                None => break,
            }
        }
        self.storage.purge_done().await?;
        Ok(cleared)
    }

    /// The removal for a library that does not sync, at open and from the daemon's tick: every
    /// book due is removed for good. Nothing for a library that syncs, whose removals follow its
    /// syncs, nor while another engine on the data directory holds the turn.
    pub(crate) async fn remove_due_unsynced(&self) -> Result<Vec<crate::GoneBook>> {
        if self.sync_installed().await? {
            return Ok(Vec::new());
        }
        let Ok(_turn) = self.sync.held.try_lock() else {
            return Ok(Vec::new());
        };
        let _lock = if self.in_memory() {
            None
        } else {
            match self.sync_lock() {
                Err(EngineError::Sync(SyncError::Busy)) => return Ok(Vec::new()),
                lock => Some(lock?),
            }
        };
        self.remove_due().await
    }

    /// Removes a book for good now, wherever it is: in the library, it is first put in Recently
    /// deleted. It goes by the same removal as a book whose 30 days are over, and on the same
    /// terms: where the library syncs, only right after a sync that read the whole log, so a sync
    /// runs first, and runs again to send the removal. Its notes stay, with no book; no file is
    /// deleted from disk. A confirm of "remove now" on a book in Recently deleted calls
    /// [`Engine::remove_for_good`], which never removes a book that is back in the library.
    pub async fn delete_book(&self, id: i64) -> Result<crate::RemovedNow> {
        self.delete_book_via(id, HttpTransport::new).await
    }

    pub(crate) async fn delete_book_via<T: Transport>(
        &self,
        id: i64,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<crate::RemovedNow> {
        let now = self.removal_now();
        if self.storage.get_book(id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {id}")));
        }
        self.storage.remove_book(id, now).await?;
        self.storage.ask_removal_now(id, now).await?;
        self.remove_asked(id, transport).await
    }

    /// Removes for good now a book in Recently deleted, and only such a book: one in the library,
    /// never removed or brought back by a restore made here or arriving, is refused
    /// ([`EngineError::InLibrary`]) with nothing changed. The book is checked in the transaction
    /// that records the ask, and again in the one that removes it, after the sync that has to
    /// come first, which may bring a restore. Otherwise as [`Engine::delete_book`].
    pub async fn remove_for_good(&self, id: i64) -> Result<crate::RemovedNow> {
        self.remove_for_good_via(id, HttpTransport::new).await
    }

    pub(crate) async fn remove_for_good_via<T: Transport>(
        &self,
        id: i64,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<crate::RemovedNow> {
        if !self.storage.ask_removal_now(id, self.removal_now()).await? {
            return Err(if self.storage.get_book(id).await?.is_none() {
                EngineError::NotFound(format!("book id {id}"))
            } else {
                EngineError::InLibrary { book_id: id }
            });
        }
        self.remove_asked(id, transport).await
    }

    /// The removal for good of a book asked to go now, after the sync that has to come first
    /// where the library syncs, and what became of the book.
    async fn remove_asked<T: Transport>(
        &self,
        id: i64,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<crate::RemovedNow> {
        if self.sync_installed().await? {
            if let Err(error) = self.sync_now_with(transport, Receiver::default()).await {
                tracing::warn!(class = ?crate::ErrorClass::from(&error), "the sync before removing a book for good failed; it goes after the next");
            }
        } else {
            let _turn = self.sync.held.lock().await;
            let _lock = if self.in_memory() {
                None
            } else {
                Some(self.sync_lock_within(LEAVE_WAIT).await?)
            };
            self.remove_due().await?;
        }
        Ok(if self.storage.get_book(id).await?.is_none() {
            crate::RemovedNow::Removed
        } else if self.storage.is_removed(id).await? {
            crate::RemovedNow::AfterSync
        } else {
            crate::RemovedNow::RestoredElsewhere
        })
    }

    async fn sync_rounds<T: Transport>(
        &self,
        held: &mut Held,
        identity: &Identity,
        transport: &T,
        receiver: &mut Receiver,
    ) -> Result<SyncOutcome> {
        let replica = replica()?;
        let mut outcome = SyncOutcome::default();
        let carried = report::read(self.data_dir()).conflicts;
        let mut conflicts: Vec<Vec<Conflict>> = Vec::new();
        let (mut busy, mut elsewhere) = (0, 0);
        let mut prepared_wrote = false;
        let mut too_large: Vec<TooLarge>;
        let mut prepared_too_large = Vec::new();
        if let Err(e) = crate::note_files::take_stock(&self.storage, &self.config.vault_dir).await {
            tracing::warn!(class = ?crate::ErrorClass::from(&e), "could not look at notes' files");
        }
        loop {
            let mut conn = match SyncConnection::open(self, held).await {
                Ok(conn) => conn,
                Err(e) => {
                    self.keep_returned(conflicts);
                    return Err(e);
                }
            };
            #[cfg(test)]
            if let Some(paces) = &receiver.faults.paces {
                paces.lock().unwrap().push(receiver.held);
            }
            let round = async {
                let _turn = self.storage.sync_turn().await;
                let pace = receiver.pace();
                if !pace.pause.is_zero() && !receiver.held.is_zero() && receiver.held >= pace.hold {
                    tokio::time::sleep(pace.pause).await;
                    receiver.held = Duration::ZERO;
                }
                let began = std::time::Instant::now();
                let prepared = prepare(conn.get(), &replica, receiver).await?;
                receiver.held += began.elapsed();
                prepared_wrote |= !prepared.touched.is_empty();
                receiver.wrote.set(prepared_wrote);
                prepared_too_large = prepared.too_large;
                fongo_sync_client::sync_with(
                    conn.get(),
                    &replica,
                    transport,
                    &identity.credentials,
                    now,
                    receiver,
                )
                .await
            }
            .await;
            conn.close().await;
            match round {
                Ok(report) => {
                    conflicts.push(report.applied.conflicts.clone());
                    too_large = held_for_size(
                        std::mem::take(&mut prepared_too_large),
                        &report.applied.too_large,
                    );
                    let again = report.more
                        || (report.sending_elsewhere && elsewhere < SENDING_ELSEWHERE_ROUNDS);
                    if report.sending_elsewhere {
                        elsewhere += 1;
                        tokio::time::sleep(BUSY_BACKOFF).await;
                    }
                    receiver.held = report.held;
                    add(&mut outcome, report);
                    busy = 0;
                    if !again {
                        break;
                    }
                }
                Err(e) if busy < BUSY_RETRIES && is_busy(&e) => {
                    let backoff = BUSY_BACKOFF * 2u32.pow(busy);
                    tokio::time::sleep(backoff).await;
                    // How long the failed round held the lock is unknown, so a backoff shorter
                    // than the pace's pause is followed by that pause.
                    let pace = receiver.pace();
                    receiver.held = if backoff >= pace.pause {
                        Duration::ZERO
                    } else {
                        pace.hold
                    };
                    busy += 1;
                    #[cfg(test)]
                    {
                        held.busy_retries += 1;
                    }
                }
                Err(ClientError::ResolvedMeanwhile) if busy < BUSY_RETRIES => busy += 1,
                Err(e) => {
                    self.keep_returned(conflicts);
                    return Err(round_error(held, e));
                }
            }
        }
        outcome.received |= prepared_wrote;
        outcome.duplicates_arrived = match self.storage.duplicates_arrived(&receiver.arrived).await
        {
            Ok(arrived) => Some(arrived),
            Err(error) => {
                tracing::warn!(%error, "could not ask whether the sync brought in duplicates");
                None
            }
        };
        let (reported, after, too_large) = match self
            .finish(
                &replica, identity, receiver, &carried, &conflicts, too_large,
            )
            .await
        {
            Ok(finished) => finished,
            Err(e) => {
                self.keep_returned(conflicts);
                return Err(e);
            }
        };
        outcome.conflicts = reported;
        outcome.too_large = too_large;
        outcome.covers_to_fetch = after.covers_to_fetch;
        outcome.refused_notes = after.refused_notes;
        outcome.note_files = after.note_files;
        Ok(outcome)
    }

    /// What a sync reports once its rounds are done: its conflicts, what the database says is
    /// left to do, and the rows its last round held back for their size.
    async fn finish(
        &self,
        replica: &Replica,
        identity: &Identity,
        receiver: &mut Receiver,
        carried: &[KeptConflict],
        conflicts: &[Vec<Conflict>],
        too_large: Vec<TooLarge>,
    ) -> Result<(Vec<SyncConflict>, super::After, Vec<SyncRowTooLarge>)> {
        #[cfg(test)]
        if std::mem::take(&mut receiver.faults.fail_after_rounds) {
            return Err(EngineError::Other("injected failure".into()));
        }
        for &book in &receiver.joined {
            self.follow_book_in_store(book).await;
        }
        self.remove_cover_files(&receiver.orphaned_covers).await;
        if let Err(error) = self.storage.fill_record_syncs().await {
            tracing::warn!(%error, "could not give Zotero records their books' ids in sync");
        }
        let fresh = self.conflicts_of(replica, conflicts.to_vec()).await?;
        let mut reported = Vec::with_capacity(carried.len() + fresh.len());
        if !carried.is_empty() {
            let mut conn = self.storage.pool().acquire().await?;
            for c in carried {
                if fresh.iter().any(|f| {
                    (&f.row.collection, &f.row.key, &f.field) == (&c.collection, &c.key, &c.field)
                }) {
                    continue;
                }
                reported.push(SyncConflict {
                    row: SyncRow {
                        collection: c.collection.clone(),
                        key: c.key.clone(),
                    },
                    field: c.field.clone(),
                    remote_won: c.remote_won,
                    place: report::place_of(&mut conn, &c.collection, c.key.as_deref()).await?,
                });
            }
        }
        reported.extend(fresh);
        let mut after = super::after_sync(
            &self.storage,
            identity.credentials.library_id(),
            &self.config.images_dir,
            &self.config.vault_dir,
        )
        .await?;
        after.note_files = super::bring_in_note_files(&self.storage, &self.config.vault_dir).await;
        let mut conn = self.storage.pool().acquire().await?;
        let mut held = Vec::with_capacity(too_large.len());
        for t in too_large {
            let place = report::place_of(&mut conn, &t.collection, Some(&t.key)).await?;
            held.push(SyncRowTooLarge {
                row: SyncRow {
                    collection: t.collection,
                    key: Some(t.key),
                },
                field: t.field,
                place,
            });
        }
        Ok((reported, after, held))
    }

    /// Records when this sync ended and whether it succeeded and, for one that did, the rows it
    /// held back for their size. A failure to record is logged; the sync's result stands.
    fn keep_report(&self, outcome: Option<&SyncOutcome>) {
        let dir = self.data_dir();
        let mut kept: Kept = report::read(dir);
        let at = i64::try_from(now()).unwrap_or(i64::MAX);
        kept.ended_at = Some(at);
        kept.succeeded = outcome.is_some();
        if let Some(outcome) = outcome {
            kept.succeeded_at = Some(at);
            kept.conflicts.clear();
            kept.too_large = outcome
                .too_large
                .iter()
                .filter_map(|t| {
                    Some(KeptRow {
                        collection: t.row.collection.clone(),
                        key: t.row.key.clone()?,
                        field: t.field.clone(),
                    })
                })
                .collect();
        }
        if let Err(error) = report::write(dir, &kept) {
            tracing::warn!(%error, "could not record how the sync ended");
        }
    }

    /// Keeps the conflicts the kernel returned to a sync that then failed, for the next sync to
    /// report: the kernel forgets a conflict once a sync has returned it.
    /// They are kept in the data directory, so a restart loses none; those carried from failed
    /// syncs before stay first.
    fn keep_returned(&self, conflicts: Vec<Vec<Conflict>>) {
        if conflicts.iter().all(Vec::is_empty) {
            return;
        }
        let dir = self.data_dir();
        let mut kept = report::read(dir);
        for c in conflicts.into_iter().flatten() {
            let c = KeptConflict {
                collection: c.collection,
                key: c.key,
                field: c.field,
                remote_won: c.remote_won,
            };
            kept.conflicts
                .retain(|k| (&k.collection, &k.key, &k.field) != (&c.collection, &c.key, &c.field));
            kept.conflicts.push(c);
        }
        if let Err(error) = report::write(dir, &kept) {
            tracing::warn!(%error, "could not keep the conflicts of a sync that failed");
        }
    }
}

impl Engine {
    /// A mark that changes whenever a sync wrote here something a page shows, whichever process
    /// ran it, kept across restarts: a frontend that loaded its pages at one mark loads them
    /// again when it reads another. A sync that brings rows in moves it twice, when it first
    /// writes and when it ends. Reads two small files and never waits for a sync.
    pub fn sync_arrivals(&self) -> super::SyncArrivals {
        match self.identities().peek() {
            Ok(Stored::Found(header)) => report::arrivals(self.data_dir(), &header.device.to_hex()),
            _ => super::SyncArrivals::default(),
        }
    }

    /// The conflicts of every apply of one [`Engine::sync_now`], and of failed syncs before it,
    /// merged as one sync merges those of its applies: each looked up as the sync left it, and a
    /// local edit reported again by a later apply counted once, with the later remote change.
    async fn conflicts_of(
        &self,
        replica: &Replica,
        rounds: Vec<Vec<Conflict>>,
    ) -> Result<Vec<SyncConflict>> {
        let mut merged = Applied::default();
        for mut conflicts in rounds {
            if !conflicts.is_empty() {
                let mut conn = self.storage.pool().acquire().await?;
                for c in &mut conflicts {
                    if let Ok((gid, key)) = replica.group_of(&mut conn, &c.collection, c.gid).await
                    {
                        c.gid = gid;
                        c.key = key;
                    }
                }
            }
            let mut one = Applied::default();
            one.conflicts = conflicts;
            merge_applied(&mut merged, one);
        }
        let mut out = Vec::with_capacity(merged.conflicts.len());
        if !merged.conflicts.is_empty() {
            let mut conn = self.storage.pool().acquire().await?;
            for c in merged.conflicts {
                let place = report::place_of(&mut conn, &c.collection, c.key.as_deref()).await?;
                out.push(SyncConflict {
                    row: SyncRow {
                        collection: c.collection,
                        key: c.key,
                    },
                    field: c.field,
                    remote_won: c.remote_won,
                    place,
                });
            }
        }
        Ok(out)
    }
}

/// Adopts registry changes, and puts change capture back if an open could not: a sync with
/// capture off would miss what was written meanwhile. Installing is a bounded step, so rows a
/// first install recorded and has not adopted yet are adopted in steps, by this and the sync's
/// own steps of collecting, never whole. Sync left meanwhile, by another engine on this
/// database, is [`SyncError::Off`]: installing would turn it back on.
pub(super) async fn prepare(
    conn: &mut SqliteConnection,
    replica: &Replica,
    receiver: &mut Receiver,
) -> std::result::Result<Collected, ClientError> {
    let app = |e: EngineError| ClientError::Application(Box::new(e));
    let rows = receiver.collect_rows();
    let mut tx = begin::write_on(&mut *conn).await?;
    if !super::installed(&mut tx).await.map_err(app)? {
        return Err(app(SyncError::Off.into()));
    }
    if replica.suspended(&mut tx).await? {
        replica.resume(&mut tx, Resume::Send).await?;
        tx.commit().await?;
        return Ok(Collected::default());
    }
    let (collected, timing, arrived) = step_and_repair(
        &mut tx,
        replica,
        Step::Install,
        rows,
        receiver.vault.as_deref(),
        receiver.now(),
    )
    .await?;
    tx.commit().await?;
    receiver.collected(collected.rows, &timing);
    receiver.arrived.extend(arrived);
    #[cfg(test)]
    if let Some(steps) = &receiver.faults.steps {
        steps.lock().unwrap().push((timing, collected.clone()));
    }
    Ok(collected)
}

/// Deleted entities one step of the kernel's purge looks at.
const PURGE_ROWS: usize = 200;

/// Adds what a later sync of the same run did to `into`.
fn fold_outcome(into: &mut SyncOutcome, later: SyncOutcome) {
    into.received |= later.received;
    into.sent |= later.sent;
    into.held = later.held;
    for c in later.conflicts {
        if !into
            .conflicts
            .iter()
            .any(|k| (&k.row, &k.field) == (&c.row, &c.field))
        {
            into.conflicts.push(c);
        }
    }
    into.blocked |= later.blocked;
    for n in later.refused_notes {
        if !into.refused_notes.contains(&n) {
            into.refused_notes.push(n);
        }
    }
    for b in later.covers_to_fetch {
        if !into.covers_to_fetch.contains(&b) {
            into.covers_to_fetch.push(b);
        }
    }
    into.duplicates_arrived = match (into.duplicates_arrived, later.duplicates_arrived) {
        (Some(a), Some(b)) => Some(a || b),
        (Some(true), None) | (None, Some(true)) => Some(true),
        _ => None,
    };
    into.needs_update |= later.needs_update;
    into.copied_here |= later.copied_here;
    into.copied_elsewhere |= later.copied_elsewhere;
    into.too_large = later.too_large;
    if later.note_files.is_some() {
        into.note_files = later.note_files;
    }
}

/// One step of installing or collecting in a transaction of its own, which takes the write lock
/// with its first statement.
async fn install_step(
    conn: &mut SqliteConnection,
    replica: &Replica,
    step: Step,
    held: &mut Held,
    receiver: &mut Receiver,
) -> std::result::Result<Collected, ClientError> {
    #[cfg(test)]
    let rows = held.step_rows.unwrap_or_else(|| receiver.collect_rows());
    #[cfg(not(test))]
    let rows = receiver.collect_rows();
    let began = std::time::Instant::now();
    let mut tx = begin::write_on(&mut *conn).await?;
    let (collected, timing, _) = step_and_repair(
        &mut tx,
        replica,
        step,
        rows,
        receiver.vault.as_deref(),
        receiver.now(),
    )
    .await?;
    tx.commit().await?;
    receiver.collected(collected.rows, &timing);
    #[cfg(test)]
    held.install_steps
        .push((began.elapsed(), std::time::Instant::now()));
    #[cfg(not(test))]
    let _ = (began, held);
    Ok(collected)
}

/// Adopts what a first install step recorded, in steps paced as a sync paces its transactions:
/// once they have held the write lock for the pace's `hold`, the lock is left free for its
/// `pause`. Takes no more rows than waited when it began, so writes made meanwhile cannot keep
/// it going; the next sync collects those.
async fn adopt_found(
    conn: &mut SqliteConnection,
    replica: &Replica,
    held: &mut Held,
    receiver: &mut Receiver,
) -> std::result::Result<(), ClientError> {
    let pace = receiver.pace();
    let mut left = replica.uncollected_rows(conn, usize::MAX).await?;
    while left > 0 {
        #[cfg(test)]
        if held
            .stop_after_steps
            .is_some_and(|stop| held.install_steps.len() >= stop)
        {
            return Ok(());
        }
        if !pace.pause.is_zero() && receiver.held >= pace.hold {
            tokio::time::sleep(pace.pause).await;
            receiver.held = Duration::ZERO;
        }
        receiver.between(conn).await?;
        #[cfg(test)]
        if let Some(gaps) = &held.gaps {
            let (done, wait) = tokio::sync::oneshot::channel();
            if gaps.send(done).is_ok() {
                wait.await.ok();
            }
        }
        let began = std::time::Instant::now();
        let step = install_step(conn, replica, Step::Collect, held, receiver).await?;
        receiver.held += began.elapsed();
        left = left.saturating_sub(step.rows.max(1));
        if !step.more {
            break;
        }
    }
    Ok(())
}

/// The rows one round held back for their size: those its own collect held, and those the
/// sync's, each once.
fn held_for_size(mut held: Vec<TooLarge>, by_sync: &[TooLarge]) -> Vec<TooLarge> {
    for t in by_sync {
        if !held
            .iter()
            .any(|o| o.collection == t.collection && o.key == t.key)
        {
            held.push(t.clone());
        }
    }
    held
}

/// Whether a sync that wrote no rows of other devices still left a page showing something it
/// did not before.
fn shows_something_new(outcome: &SyncOutcome) -> bool {
    !outcome.removed_for_good.is_empty()
        || !outcome.removed_elsewhere.is_empty()
        || !outcome.late_work_moved.is_empty()
        || outcome
            .note_files
            .as_ref()
            .is_some_and(|files| !files.written.is_empty())
}

fn add(outcome: &mut SyncOutcome, report: SyncReport) {
    let row = |collection: String, key: Option<String>| SyncRow { collection, key };
    outcome.received |= report.applied.accepted > 0 || !report.applied.touched.is_empty();
    outcome.sent |= report.sent > 0;
    outcome.blocked = report.blocked.is_some();
    outcome.needs_update = report.newer.is_some();
    outcome.copied_here |= report.applied.shared.iter().any(|s| s.here);
    outcome.copied_elsewhere |= report.applied.shared.iter().any(|s| !s.here);
    outcome.held = report
        .applied
        .held
        .into_iter()
        .map(|h| row(h.collection, h.key))
        .collect();
    if report.refused_total > 0 {
        tracing::warn!(
            refused = report.refused_total,
            "sync skipped envelopes it could not open"
        );
    }
    if let Some(failed) = &report.files.failed {
        tracing::warn!(%failed, "sync exchanged its rows, but its work on files stopped");
    }
}

fn kernel_busy(e: &fongo_sync_sqlite::Error) -> bool {
    match e {
        fongo_sync_sqlite::Error::Sql(e) => sqlx_busy(e),
        fongo_sync_sqlite::Error::Sqlite { code, .. } => sqlite_busy(*code),
        _ => false,
    }
}

/// Whether the sync failed because another connection held the database.
fn is_busy(e: &ClientError) -> bool {
    match e {
        ClientError::Database(e) => kernel_busy(e),
        ClientError::Application(e) => e
            .downcast_ref::<EngineError>()
            .is_some_and(|e| matches!(e, EngineError::Db(e) if sqlx_busy(e))),
        _ => false,
    }
}

pub(super) fn db_error(e: sqlx::Error) -> EngineError {
    if sqlx_busy(&e) {
        SyncError::Interrupted.into()
    } else {
        e.into()
    }
}

fn kernel_error(e: fongo_sync_sqlite::Error) -> EngineError {
    use fongo_sync_sqlite::Error as Kernel;
    match e {
        e if kernel_busy(&e) => SyncError::Interrupted.into(),
        // Another process is part-way through updating the library with capture paused.
        Kernel::Suspended => SyncError::Interrupted.into(),
        e => kernel(e),
    }
}

/// What a failed round of a sync means. The kernel's refusal of a library this database moved
/// from is kept, for the sync to finish the move.
fn round_error(held: &mut Held, e: ClientError) -> EngineError {
    match e {
        ClientError::MovedAway { to } => {
            held.moved_to = Some(to);
            SyncError::Interrupted.into()
        }
        ClientError::ConnectionUnsound { .. } => SyncError::Interrupted.into(),
        e => engine_error(e),
    }
}

/// What a client error means to a frontend. The client's messages carry no secret, but a
/// recovery code's error can quote a character of the code, so that one is never shown.
pub(super) fn engine_error(e: ClientError) -> EngineError {
    if is_busy(&e) {
        return SyncError::Interrupted.into();
    }
    let e = match unwrap_application(e) {
        Ok(engine) => return engine,
        Err(e) => e,
    };
    if let Some(standing) = e.standing()
        && let Some(error) = standing_error(standing)
    {
        return error.into();
    }
    match e {
        ClientError::Transport(e) if super::http::answered_too_much(&e) => {
            SyncError::ServerFault(e.to_string()).into()
        }
        ClientError::Transport(_) => SyncError::Unreachable.into(),
        e if e.is_temporary() => SyncError::Interrupted.into(),
        ClientError::NotOffered(feature) => match feature {
            Feature::DeviceRemoval => SyncError::NotOffered(SyncFeature::DeviceRemoval).into(),
            Feature::LibraryStatus => SyncError::NotOffered(SyncFeature::LibraryStatus).into(),
            other => EngineError::Other(format!("sync: the server does not offer {other:?}")),
        },
        ClientError::Server { status, code } => SyncError::Refused {
            status,
            code: code.as_str().to_owned(),
        }
        .into(),
        ClientError::ClockSkew => SyncError::ClockSkew.into(),
        ClientError::NewerProtocol { .. } | ClientError::NewerClientTables { .. } => {
            SyncError::SchemaMismatch.into()
        }
        ClientError::ChangeTooLarge {
            collection,
            field,
            key,
            ..
        } => SyncError::ChangeTooLarge {
            row: SyncRow { collection, key },
            field,
        }
        .into(),
        ClientError::LogFault(fault) => SyncError::ServerLogChanged { at: fault.seq() }.into(),
        e @ (ClientError::MalformedResponse(_) | ClientError::MaxBatchTooSmall { .. }) => {
            SyncError::ServerFault(e.to_string()).into()
        }
        ClientError::RecoveryCode(_) => SyncError::CodeInvalid.into(),
        ClientError::Database(e) => kernel_error(e),
        ClientError::TransactionEnded
        | ClientError::ConnectionUnsound { .. }
        | ClientError::ResolvedMeanwhile
        | ClientError::MovedMeanwhile
        | ClientError::MovedAway { .. } => SyncError::Interrupted.into(),
        e => EngineError::Other(format!("sync: {e}")),
    }
}

/// What a refusal of this device's standing in the library means to a reader. A refusal for want
/// of an entitlement reads as a lapse here; where it answers a create or a renewal, the caller
/// reads it as [`SyncError::EntitlementRefused`].
fn standing_error(standing: Standing) -> Option<SyncError> {
    Some(match standing {
        Standing::DeviceRemoved => SyncError::DeviceRemoved,
        Standing::NotAMember => SyncError::NotAMember,
        Standing::NoSuchLibrary => SyncError::NoSuchLibrary,
        Standing::LibraryDeleted => SyncError::LibraryDeleted,
        Standing::NotEntitled => SyncError::Lapsed,
        Standing::LibraryLapsed => SyncError::LibraryLapsed,
        Standing::LibraryFull => SyncError::LibraryFull,
        Standing::OverAllowance => SyncError::OverAllowance,
        Standing::DeviceLimit => SyncError::DeviceLimit,
        _ => return None,
    })
}

/// [`engine_error`] for an answer to a create or to presenting an entitlement, where a refusal
/// for want of one says the token was not taken rather than that the library lapsed.
pub(super) fn entitlement_error(e: ClientError) -> EngineError {
    if e.standing() == Some(Standing::NotEntitled) {
        SyncError::EntitlementRefused.into()
    } else {
        engine_error(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each refusal of a device's standing reads as its own error, and a create or renewal
    /// refused for want of an entitlement reads as a refused token, not a lapse.
    #[test]
    fn each_refusal_of_standing_is_its_own_error() {
        let refused = |code: ErrorCode| ClientError::Server {
            status: code.status(),
            code,
        };
        let cases = [
            (ErrorCode::DeviceRemoved, SyncError::DeviceRemoved),
            (ErrorCode::UnknownDevice, SyncError::NotAMember),
            (ErrorCode::LibraryNotFound, SyncError::NoSuchLibrary),
            (ErrorCode::LibraryDeleted, SyncError::LibraryDeleted),
            (ErrorCode::NotEntitled, SyncError::Lapsed),
            (ErrorCode::LibraryLapsed, SyncError::LibraryLapsed),
            (ErrorCode::LibraryFull, SyncError::LibraryFull),
            (ErrorCode::QuotaExceeded, SyncError::OverAllowance),
            (ErrorCode::DeviceLimit, SyncError::DeviceLimit),
        ];
        for (code, want) in cases {
            match engine_error(refused(code)) {
                EngineError::Sync(got) => assert_eq!(got, want, "{code:?}"),
                other => panic!("{code:?}: {other:?}"),
            }
        }
        assert!(matches!(
            entitlement_error(refused(ErrorCode::NotEntitled)),
            EngineError::Sync(SyncError::EntitlementRefused)
        ));
        assert!(matches!(
            entitlement_error(refused(ErrorCode::LibraryFull)),
            EngineError::Sync(SyncError::LibraryFull)
        ));
    }

    /// A sync whose applies or steps wrote rows here, though none of what they received was
    /// taken in, reports something received.
    #[test]
    fn rows_a_sync_wrote_count_as_received() {
        let mut outcome = SyncOutcome::default();
        add(&mut outcome, SyncReport::default());
        assert!(!outcome.received);
        let mut report = SyncReport::default();
        report.applied.touched.push(fongo_sync_sqlite::Touched {
            collection: "notes".into(),
            key: "[1]".into(),
            gid: fongo_sync_sqlite::core::Gid([7; 16]),
            deleted: false,
        });
        add(&mut outcome, report);
        assert!(outcome.received);
    }

    /// A sync gives way to other writers sooner than they give way to it.
    #[tokio::test]
    async fn a_sync_waits_for_the_write_lock_less_than_the_rest_of_the_engine() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(crate::config::EngineConfig::rooted_at(dir.path()))
            .await
            .unwrap();
        let mut held = Held::default();
        let mut conn = SyncConnection::open(&engine, &mut held).await.unwrap();
        let waits: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(conn.get())
            .await
            .unwrap();
        conn.close().await;
        assert_eq!(waits, 1_000);
        assert!(Duration::from_millis(waits.unsigned_abs()) < crate::storage::BUSY_TIMEOUT);
    }
}
