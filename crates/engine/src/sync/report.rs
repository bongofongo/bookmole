//! What the last sync leaves for a reader to see after a restart, kept in the data directory
//! beside the sync identity: when it ended, whether it succeeded, and the rows written here that
//! it held back for their size. And which book or note a synced row belongs to.

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;

use super::session::SyncRow;
use crate::error::Result;

pub(crate) const FILE_NAME: &str = "sync-report.json";
const TEMPORARY: &str = ".sync-report-";
const ARRIVED_FILE_NAME: &str = "sync-arrived.json";

/// The last time a sync wrote here something a page shows, by any process that opened this
/// data directory: rows from other devices, rows a sync could write or join only now, books
/// removed for good, and files that arrived (covers, notes' files, book files).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncArrivals {
    /// Differs from every mark before it. `None` when no sync has written anything here, or the
    /// library does not sync.
    pub mark: Option<String>,
    /// Unix seconds.
    pub at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct KeptArrival {
    mark: String,
    at: i64,
    /// The device the library was synced as when the mark was written.
    device: String,
}

/// The mark kept in `dir`, if it was written for `device`, which this library syncs as now. A
/// mark for any other is of a library since left: a sync or a file pass under way in another
/// process when the library was left can write its mark after the leave removed the file.
pub(super) fn arrivals(dir: &Path, device: &str) -> SyncArrivals {
    std::fs::read(dir.join(ARRIVED_FILE_NAME))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<KeptArrival>(&bytes).ok())
        .filter(|kept| kept.device == device)
        .map_or_else(SyncArrivals::default, |kept| SyncArrivals {
            mark: Some(kept.mark),
            at: Some(kept.at),
        })
}

/// Records that a sync as `device` wrote here something a page shows. A failure to record is
/// logged.
// Its own file, written whole under no lock: the file pass of one sync and the rows of the next
// may both write, and either mark is new to every reader, where a count could lose a step.
pub(super) fn arrived(dir: &Path, device: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let kept = KeptArrival {
        mark: format!("{:x}-{:x}", now.as_nanos(), std::process::id()),
        at: i64::try_from(now.as_secs()).unwrap_or(i64::MAX),
        device: device.to_owned(),
    };
    let written = serde_json::to_vec(&kept)
        .map_err(crate::error::EngineError::from)
        .and_then(|bytes| write_whole(dir, ARRIVED_FILE_NAME, &bytes));
    if let Err(error) = written {
        tracing::warn!(%error, "could not record that a sync brought something in");
    }
}

/// Whether a sync's applies and steps wrote rows here, marking it ([`arrived`]) twice. First
/// when it learns of the first rows, their transaction not yet committed: a sync stopped at any
/// time after that, its process killed, has moved the mark. Then when dropped, however the
/// sync ends: a page that read the first mark may have loaded before those rows were committed.
#[derive(Debug, Default)]
pub(crate) struct Wrote {
    /// The data directory and the device synced as; `None` marks nothing.
    marks: Option<(std::path::PathBuf, String)>,
    wrote: bool,
}

impl Wrote {
    pub(super) fn marking(dir: &Path, device: String) -> Self {
        Wrote {
            marks: Some((dir.to_path_buf(), device)),
            wrote: false,
        }
    }

    /// Only ever set: an apply that failed after its writes, or was repeated after a rollback,
    /// may have left them.
    pub(crate) fn set(&mut self, wrote: bool) {
        if wrote && !self.wrote {
            self.wrote = true;
            self.mark();
        }
    }

    pub(crate) fn any(&self) -> bool {
        self.wrote
    }

    fn mark(&self) {
        if let Some((dir, device)) = &self.marks {
            arrived(dir, device);
        }
    }
}

impl Drop for Wrote {
    fn drop(&mut self) {
        if self.wrote {
            self.mark();
        }
    }
}

/// A book or a note, by id, with its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTitled {
    pub id: i64,
    pub title: Option<String>,
}

/// The book and the note a synced row belongs to, where it belongs to one: a note's body
/// belongs to the note and to the note's book, a highlight to its book, a book to itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncRowPlace {
    pub book: Option<SyncTitled>,
    pub note: Option<SyncTitled>,
}

/// A row written here that sync holds back whole, because a change to `field` is larger than
/// the sync server accepts. Everything else is sent; the row is sent once the value is
/// shortened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRowTooLarge {
    pub row: SyncRow,
    pub field: String,
    pub place: SyncRowPlace,
}

/// When a sync ended, and whether it succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncEnded {
    /// Unix seconds.
    pub ended_at: i64,
    pub succeeded: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Kept {
    #[serde(default)]
    pub(super) ended_at: Option<i64>,
    #[serde(default)]
    pub(super) succeeded: bool,
    #[serde(default)]
    pub(super) succeeded_at: Option<i64>,
    #[serde(default)]
    pub(super) too_large: Vec<KeptRow>,
    /// Conflicts the kernel returned to a sync that then failed, and so forgot: the next sync
    /// that succeeds reports them, first.
    #[serde(default)]
    pub(super) conflicts: Vec<KeptConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeptConflict {
    pub(super) collection: String,
    pub(super) key: Option<String>,
    pub(super) field: String,
    pub(super) remote_won: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeptRow {
    pub(super) collection: String,
    pub(super) key: String,
    pub(super) field: String,
}

impl Kept {
    pub(super) fn last_sync(&self) -> Option<SyncEnded> {
        self.ended_at.map(|ended_at| SyncEnded {
            ended_at,
            succeeded: self.succeeded,
        })
    }
}

/// What the last sync kept; nothing when no sync has ended here, or the file cannot be read.
pub(super) fn read(dir: &Path) -> Kept {
    let Ok(bytes) = std::fs::read(dir.join(FILE_NAME)) else {
        return Kept::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub(super) fn write(dir: &Path, kept: &Kept) -> Result<()> {
    write_whole(dir, FILE_NAME, &serde_json::to_vec(kept)?)
}

fn write_whole(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(TEMPORARY)
        .tempfile_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn remove(dir: &Path) -> Result<()> {
    for name in [FILE_NAME, ARRIVED_FILE_NAME] {
        match std::fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// The book and note the row at `key` of `collection` belongs to, read as the row stands now:
/// nothing for a row that is gone or that belongs to neither.
pub(super) async fn place_of(
    conn: &mut SqliteConnection,
    collection: &str,
    key: Option<&str>,
) -> Result<SyncRowPlace> {
    let Some(key) = key else {
        return Ok(SyncRowPlace::default());
    };
    let Ok(key) = serde_json::from_str::<Vec<serde_json::Value>>(key) else {
        return Ok(SyncRowPlace::default());
    };
    let first = key.first().and_then(serde_json::Value::as_i64);
    let (book, note) = match collection {
        "books" => (first, None),
        "notes" | "note_bodies" | "citations" | "review_ratings" => (None, first),
        "copies" | "readings" | "highlights" | "flashcards" | "store_files" => {
            let Some(id) = first else {
                return Ok(SyncRowPlace::default());
            };
            let sql = format!("SELECT book_id FROM {collection} WHERE id = ?");
            (
                sqlx::query_scalar::<_, Option<i64>>(&sql)
                    .bind(id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .flatten(),
                None,
            )
        }
        "book_tags" | "field_provenance" | "reading_events" => (first, None),
        "book_list_entries" => (key.get(1).and_then(serde_json::Value::as_i64), None),
        "external_ids" => {
            let (Some(source), Some(id)) = (
                key.first().and_then(serde_json::Value::as_str),
                key.get(1).and_then(serde_json::Value::as_str),
            ) else {
                return Ok(SyncRowPlace::default());
            };
            (
                sqlx::query_scalar::<_, i64>(
                    "SELECT book_id FROM external_ids WHERE source = ? AND external_id = ?",
                )
                .bind(source)
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
                None,
            )
        }
        _ => (None, None),
    };
    let mut place = SyncRowPlace::default();
    let mut book = book;
    if let Some(id) = note
        && let Some((title, of_book)) = sqlx::query_as::<_, (String, Option<i64>)>(
            "SELECT n.title,
                    COALESCE(n.book_id, (SELECT h.book_id FROM highlights h WHERE h.id = n.highlight_id))
               FROM notes n WHERE n.id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
    {
        place.note = Some(SyncTitled {
            id,
            title: Some(title),
        });
        book = book.or(of_book);
    }
    if let Some(id) = book
        && let Some(title) =
            sqlx::query_scalar::<_, Option<String>>("SELECT title FROM books WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?
    {
        place.book = Some(SyncTitled { id, title });
    }
    Ok(place)
}
