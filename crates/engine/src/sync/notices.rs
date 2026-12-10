//! What a sync tells the reader, kept until it is shown: a sync that runs unasked has no one
//! reading its outcome. Events (a conflict, a copied data directory, a note refused) are kept as
//! notices, each with a stable id, until marked seen. What stands until a later sync finds
//! otherwise (an update needed, a device the server does not list, files stopped) is kept as the
//! last sync's [`SyncStops`], told with the sync status.

use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;

use super::report::{self, SyncRowPlace, SyncTitled};
use super::session::{SyncOutcome, SyncRow};
use super::{FileRefusal, FilesOutcome};
use crate::Engine;
use crate::error::Result;
use crate::note_files::UnwrittenReason;
use crate::storage::Storage;
use crate::storage::begin;

/// The most notices kept of each kind; older ones go first. Per kind, so a sync that finds
/// many conflicts never pushes out a copied data directory.
pub const KEPT_PER_KIND: i64 = 200;

/// One thing a sync told and the reader has not yet been shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncNotice {
    /// Stable while the notice is kept; a sync telling the same thing again keeps it.
    pub id: i64,
    /// Which telling this is: a sync telling the same thing again gives the notice a greater
    /// one, so marking seen what was shown never marks what was told since.
    pub rev: i64,
    /// Unix seconds of the sync that last told it.
    pub at: i64,
    pub told: SyncTold,
    /// The book and note it belongs to: as they stand now, or, for one removed since, as they
    /// were when it was told.
    pub place: SyncRowPlace,
    /// The book or note it belonged to when it was told is gone; `place` holds its title then.
    pub place_removed: bool,
}

/// A notice as it was shown, to mark it seen: one told again since stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncNoticeMark {
    pub id: i64,
    pub rev: i64,
}

/// What a notice tells; each says what the same-named part of a [`SyncOutcome`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncTold {
    /// A field edited here and elsewhere at once; the newer edit was kept.
    Conflict {
        row: SyncRow,
        field: String,
        remote_won: bool,
    },
    /// A row from another device that could not be written yet; later syncs try again.
    Held { row: SyncRow },
    /// A note from another device whose path is not a markdown file inside the vault.
    RefusedNote { note_id: i64 },
    /// Another copy of this device's library syncs as this device.
    CopiedHere,
    /// Two copies of another device's library sync as that one device.
    CopiedElsewhere,
    /// A cover another device named was refused here.
    CoverDeclined,
    /// Work on book files (or covers) stopped short; the rows synced all the same.
    FilesFailed { covers: bool, message: String },
    /// A note's file could not be written.
    NoteFileUnwritten {
        note_id: i64,
        reason: UnwrittenReason,
    },
    /// Work on notes' files stopped short.
    NoteFilesFailed { message: String },
}

/// What the last sync that succeeded found standing, until a later one finds otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncStops {
    /// Unix seconds of that sync.
    pub at: i64,
    /// Reading stopped at a change a newer version wrote: nothing after it is read until
    /// Bookmole is updated.
    pub needs_update: bool,
    /// Reading stopped at a change from a device the server does not list yet.
    pub blocked: bool,
    /// Why sending book files stopped for the whole library; `None` when it did not, or that
    /// sync moved no book files.
    pub files_stopped: Option<FileRefusal>,
    /// The same for covers.
    pub covers_stopped: Option<FileRefusal>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "told", rename_all = "snake_case")]
enum Kept {
    Conflict {
        collection: String,
        key: Option<String>,
        field: String,
        remote_won: bool,
    },
    Held {
        collection: String,
        key: Option<String>,
    },
    RefusedNote {
        note_id: i64,
    },
    CopiedHere,
    CopiedElsewhere,
    CoverDeclined,
    FilesFailed {
        covers: bool,
        message: String,
    },
    NoteFileUnwritten {
        note_id: i64,
        reason: String,
    },
    NoteFilesFailed {
        message: String,
    },
}

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    told: Kept,
    #[serde(default)]
    book: Option<(i64, Option<String>)>,
    #[serde(default)]
    note: Option<(i64, Option<String>)>,
}

fn unwritten_name(reason: UnwrittenReason) -> &'static str {
    match reason {
        UnwrittenReason::TooLarge => "too_large",
        UnwrittenReason::NotAFile => "not_a_file",
        UnwrittenReason::Refused => "refused",
    }
}

fn unwritten_from(name: &str) -> Option<UnwrittenReason> {
    Some(match name {
        "too_large" => UnwrittenReason::TooLarge,
        "not_a_file" => UnwrittenReason::NotAFile,
        "refused" => UnwrittenReason::Refused,
        _ => return None,
    })
}

fn refusal_name(r: FileRefusal) -> &'static str {
    match r {
        FileRefusal::NotOffered => "not_offered",
        FileRefusal::NotEntitled => "not_entitled",
        FileRefusal::OverAllowance => "over_allowance",
        FileRefusal::LibraryFull => "library_full",
        FileRefusal::TooLarge => "too_large",
        FileRefusal::NotOnServer => "not_on_server",
        FileRefusal::Damaged => "damaged",
        FileRefusal::NotHeld => "not_held",
        FileRefusal::TryLater => "try_later",
    }
}

fn refusal_from(name: &str) -> FileRefusal {
    match name {
        "not_offered" => FileRefusal::NotOffered,
        "not_entitled" => FileRefusal::NotEntitled,
        "over_allowance" => FileRefusal::OverAllowance,
        "library_full" => FileRefusal::LibraryFull,
        "too_large" => FileRefusal::TooLarge,
        "not_on_server" => FileRefusal::NotOnServer,
        "damaged" => FileRefusal::Damaged,
        "not_held" => FileRefusal::NotHeld,
        _ => FileRefusal::TryLater,
    }
}

/// One notice to keep: its kind, its key within the kind, and what it carries.
struct Telling {
    kind: &'static str,
    key: String,
    kept: Kept,
    place: SyncRowPlace,
}

fn row_key(parts: &[&str]) -> String {
    serde_json::to_string(parts).unwrap_or_default()
}

async fn note_place(conn: &mut SqliteConnection, note_id: i64) -> Result<SyncRowPlace> {
    report::place_of(conn, "notes", Some(&format!("[{note_id}]"))).await
}

/// Every event `outcome` tells, each with the place it belongs to as the sync left it.
async fn tellings(conn: &mut SqliteConnection, outcome: &SyncOutcome) -> Result<Vec<Telling>> {
    let mut out = Vec::new();
    for c in &outcome.conflicts {
        out.push(Telling {
            kind: "conflict",
            key: row_key(&[
                &c.row.collection,
                c.row.key.as_deref().unwrap_or(""),
                &c.field,
            ]),
            kept: Kept::Conflict {
                collection: c.row.collection.clone(),
                key: c.row.key.clone(),
                field: c.field.clone(),
                remote_won: c.remote_won,
            },
            place: c.place.clone(),
        });
    }
    for row in &outcome.held {
        out.push(Telling {
            kind: "held",
            key: row_key(&[&row.collection, row.key.as_deref().unwrap_or("")]),
            kept: Kept::Held {
                collection: row.collection.clone(),
                key: row.key.clone(),
            },
            place: report::place_of(conn, &row.collection, row.key.as_deref()).await?,
        });
    }
    for &note_id in &outcome.refused_notes {
        out.push(Telling {
            kind: "refused_note",
            key: note_id.to_string(),
            kept: Kept::RefusedNote { note_id },
            place: note_place(conn, note_id).await?,
        });
    }
    let alone = |kind: &'static str, kept: Kept| Telling {
        kind,
        key: String::new(),
        kept,
        place: SyncRowPlace::default(),
    };
    if outcome.copied_here {
        out.push(alone("copied_here", Kept::CopiedHere));
    }
    if outcome.copied_elsewhere {
        out.push(alone("copied_elsewhere", Kept::CopiedElsewhere));
    }
    for (covers, files) in [(false, &outcome.files), (true, &outcome.covers)] {
        let Some(files) = files else { continue };
        if files.declined {
            out.push(alone("cover_declined", Kept::CoverDeclined));
        }
        if let Some(failed) = &files.failed {
            out.push(Telling {
                kind: "files_failed",
                key: if covers { "covers" } else { "books" }.into(),
                kept: Kept::FilesFailed {
                    covers,
                    message: failed.to_string(),
                },
                place: SyncRowPlace::default(),
            });
        }
    }
    if let Some(notes) = &outcome.note_files {
        for u in &notes.unwritten {
            out.push(Telling {
                kind: "note_file_unwritten",
                key: u.note_id.to_string(),
                kept: Kept::NoteFileUnwritten {
                    note_id: u.note_id,
                    reason: unwritten_name(u.reason).into(),
                },
                place: note_place(conn, u.note_id).await?,
            });
        }
        if let Some(failed) = &notes.failed {
            out.push(alone(
                "note_files_failed",
                Kept::NoteFilesFailed {
                    message: failed.to_string(),
                },
            ));
        }
    }
    Ok(out)
}

fn titled(t: Option<&SyncTitled>) -> Option<(i64, Option<String>)> {
    t.map(|t| (t.id, t.title.clone()))
}

fn stops_of(outcome: &SyncOutcome, at: i64) -> SyncStops {
    let stopped = |f: &Option<FilesOutcome>| f.as_ref().and_then(|f| f.stopped);
    SyncStops {
        at,
        needs_update: outcome.needs_update,
        blocked: outcome.blocked,
        files_stopped: stopped(&outcome.files),
        covers_stopped: stopped(&outcome.covers),
    }
}

type StopsRow = (i64, bool, bool, Option<String>, Option<String>);

impl Storage {
    /// Keeps what a sync that succeeded told, and what it found standing; answers the notices
    /// it kept that the bound left. With `only_while_syncing`, keeps nothing (`None`) once
    /// the library no longer syncs, as after a leave that ran meanwhile.
    pub(crate) async fn keep_sync_notices(
        &self,
        outcome: &SyncOutcome,
        at: i64,
        only_while_syncing: bool,
    ) -> Result<Option<Vec<SyncNoticeMark>>> {
        let mut conn = self.pool().acquire().await?;
        let tellings = tellings(&mut conn, outcome).await?;
        drop(conn);
        let mut tx = begin::write(self.pool()).await?;
        if only_while_syncing && !super::installed(&mut tx).await? {
            return Ok(None);
        }
        let rev: i64 = sqlx::query_scalar(
            "INSERT INTO sync_notice_rev (id, rev) VALUES (1, 1)
             ON CONFLICT (id) DO UPDATE SET rev = rev + 1 RETURNING rev",
        )
        .fetch_one(&mut *tx)
        .await?;
        let mut kinds: Vec<&str> = Vec::new();
        for t in tellings {
            let data = serde_json::to_string(&Stored {
                told: t.kept,
                book: titled(t.place.book.as_ref()),
                note: titled(t.place.note.as_ref()),
            })?;
            sqlx::query(
                "INSERT INTO sync_notices (kind, key, rev, at, data) VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT (kind, key) DO UPDATE SET rev = excluded.rev, at = excluded.at,
                   data = excluded.data",
            )
            .bind(t.kind)
            .bind(&t.key)
            .bind(rev)
            .bind(at)
            .bind(data)
            .execute(&mut *tx)
            .await?;
            if !kinds.contains(&t.kind) {
                kinds.push(t.kind);
            }
        }
        for kind in kinds {
            sqlx::query(
                "DELETE FROM sync_notices WHERE kind = ?1 AND id NOT IN
                   (SELECT id FROM sync_notices WHERE kind = ?1 ORDER BY rev DESC, id DESC LIMIT ?2)",
            )
            .bind(kind)
            .bind(KEPT_PER_KIND)
            .execute(&mut *tx)
            .await?;
        }
        let stops = stops_of(outcome, at);
        sqlx::query(
            "INSERT INTO sync_standing (id, at, needs_update, blocked, files_stopped, covers_stopped)
             VALUES (1, ?, ?, ?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET at = excluded.at, needs_update = excluded.needs_update,
               blocked = excluded.blocked, files_stopped = excluded.files_stopped,
               covers_stopped = excluded.covers_stopped",
        )
        .bind(stops.at)
        .bind(stops.needs_update)
        .bind(stops.blocked)
        .bind(stops.files_stopped.map(refusal_name))
        .bind(stops.covers_stopped.map(refusal_name))
        .execute(&mut *tx)
        .await?;
        let kept: Vec<i64> =
            sqlx::query_scalar("SELECT id FROM sync_notices WHERE rev = ? ORDER BY id")
                .bind(rev)
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(Some(
            kept.into_iter()
                .map(|id| SyncNoticeMark { id, rev })
                .collect(),
        ))
    }

    pub(crate) async fn sync_stops(&self) -> Result<Option<SyncStops>> {
        let row: Option<StopsRow> = sqlx::query_as(
            "SELECT at, needs_update, blocked, files_stopped, covers_stopped
               FROM sync_standing WHERE id = 1",
        )
        .fetch_optional(self.pool())
        .await?;
        Ok(
            row.map(|(at, needs_update, blocked, files, covers)| SyncStops {
                at,
                needs_update,
                blocked,
                files_stopped: files.as_deref().map(refusal_from),
                covers_stopped: covers.as_deref().map(refusal_from),
            }),
        )
    }

    pub(crate) async fn forget_sync_notices(&self) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        sqlx::query("DELETE FROM sync_notices")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM sync_standing")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

fn told_from(kept: Kept) -> Option<SyncTold> {
    Some(match kept {
        Kept::Conflict {
            collection,
            key,
            field,
            remote_won,
        } => SyncTold::Conflict {
            row: SyncRow { collection, key },
            field,
            remote_won,
        },
        Kept::Held { collection, key } => SyncTold::Held {
            row: SyncRow { collection, key },
        },
        Kept::RefusedNote { note_id } => SyncTold::RefusedNote { note_id },
        Kept::CopiedHere => SyncTold::CopiedHere,
        Kept::CopiedElsewhere => SyncTold::CopiedElsewhere,
        Kept::CoverDeclined => SyncTold::CoverDeclined,
        Kept::FilesFailed { covers, message } => SyncTold::FilesFailed { covers, message },
        Kept::NoteFileUnwritten { note_id, reason } => SyncTold::NoteFileUnwritten {
            note_id,
            reason: unwritten_from(&reason)?,
        },
        Kept::NoteFilesFailed { message } => SyncTold::NoteFilesFailed { message },
    })
}

/// The place `told` belongs to now, and whether what it belonged to when told is gone.
async fn place_now(
    conn: &mut SqliteConnection,
    told: &SyncTold,
    then: SyncRowPlace,
) -> Result<(SyncRowPlace, bool)> {
    let now = match told {
        SyncTold::Conflict { row, .. } | SyncTold::Held { row } => {
            report::place_of(conn, &row.collection, row.key.as_deref()).await?
        }
        SyncTold::RefusedNote { note_id } | SyncTold::NoteFileUnwritten { note_id, .. } => {
            note_place(conn, *note_id).await?
        }
        _ => return Ok((then, false)),
    };
    let removed =
        (then.book.is_some() && now.book.is_none()) || (then.note.is_some() && now.note.is_none());
    Ok((
        SyncRowPlace {
            book: now.book.or(then.book),
            note: now.note.or(then.note),
        },
        removed,
    ))
}

fn place_then(
    book: Option<(i64, Option<String>)>,
    note: Option<(i64, Option<String>)>,
) -> SyncRowPlace {
    let t = |(id, title)| SyncTitled { id, title };
    SyncRowPlace {
        book: book.map(t),
        note: note.map(t),
    }
}

impl Engine {
    /// What the last sync that succeeded found standing, until a later one finds otherwise,
    /// also after a restart: told as the current state, beside [`Engine::sync_status`]. `None`
    /// before a sync has succeeded, and after leaving.
    pub async fn sync_stops(&self) -> Result<Option<SyncStops>> {
        self.storage.sync_stops().await
    }

    /// What syncs on this device told and the reader has not yet been shown, newest first, each
    /// until marked seen; a sync that tells the same thing again keeps its id. Each kind keeps
    /// its newest [`KEPT_PER_KIND`]. Empty when sync is off. A conflict whose book or note was
    /// removed since is still told, with that book's or note's title as it was.
    pub async fn sync_notices(&self) -> Result<Vec<SyncNotice>> {
        let rows: Vec<(i64, i64, i64, String)> =
            sqlx::query_as("SELECT id, rev, at, data FROM sync_notices ORDER BY rev DESC, id DESC")
                .fetch_all(self.storage.pool())
                .await?;
        let mut conn = self.storage.pool().acquire().await?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, rev, at, data) in rows {
            let Ok(stored) = serde_json::from_str::<Stored>(&data) else {
                continue;
            };
            let Some(told) = told_from(stored.told) else {
                continue;
            };
            let (place, place_removed) =
                place_now(&mut conn, &told, place_then(stored.book, stored.note)).await?;
            out.push(SyncNotice {
                id,
                rev,
                at,
                told,
                place,
                place_removed,
            });
        }
        Ok(out)
    }

    /// Stops telling these notices as they were shown. One told again since (a greater
    /// `rev`) stays, as does one kept no longer, which is not an error.
    pub async fn mark_sync_notices_seen(&self, shown: &[SyncNoticeMark]) -> Result<()> {
        let mut tx = begin::write(self.storage.pool()).await?;
        for m in shown {
            sqlx::query("DELETE FROM sync_notices WHERE id = ? AND rev = ?")
                .bind(m.id)
                .bind(m.rev)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Stops telling every notice told at or before `up_to`, the greatest `rev` a listing
    /// showed; what syncs told since stays.
    pub async fn mark_all_sync_notices_seen(&self, up_to: i64) -> Result<()> {
        sqlx::query("DELETE FROM sync_notices WHERE rev <= ?")
            .bind(up_to)
            .execute(self.storage.pool())
            .await?;
        Ok(())
    }

    /// Keeps what a sync that succeeded told; a failure to keep is logged and the sync's
    /// outcome stands.
    pub(super) async fn keep_told(&self, outcome: &mut SyncOutcome) {
        let at = i64::try_from(super::session::now()).unwrap_or(i64::MAX);
        match self.storage.keep_sync_notices(outcome, at, true).await {
            Ok(kept) => outcome.notices = kept.unwrap_or_default(),
            Err(error) => {
                tracing::warn!(%error, "could not keep what the sync told");
                carry_conflicts(self.data_dir(), &outcome.conflicts);
            }
        }
    }
}

/// Keeps `conflicts` for the next sync that succeeds to report, as those of a sync that failed
/// are kept: what could not be kept as notices is not lost. A failure to keep is logged.
fn carry_conflicts(dir: &std::path::Path, conflicts: &[super::SyncConflict]) {
    if conflicts.is_empty() {
        return;
    }
    let mut kept = report::read(dir);
    for c in conflicts {
        let k = report::KeptConflict {
            collection: c.row.collection.clone(),
            key: c.row.key.clone(),
            field: c.field.clone(),
            remote_won: c.remote_won,
        };
        kept.conflicts
            .retain(|o| (&o.collection, &o.key, &o.field) != (&k.collection, &k.key, &k.field));
        kept.conflicts.push(k);
    }
    if let Err(error) = report::write(dir, &kept) {
        tracing::warn!(%error, "could not keep the conflicts a sync could not record");
    }
}
