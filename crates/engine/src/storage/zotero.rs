//! What this device last read from the Zotero beside it (`zotero_libraries`, `zotero_items`).
//! Never synced: another device has its own Zotero or none.
//!
//! What the bridge keeps in the columns 0051 made:
//! - `zotero_items.version`: the item's version as Zotero gave it, once the item is done with
//!   (its work placed, its highlight written); [`UNFINISHED`] while it is kept and not yet done
//!   with, because the read that took it stopped first or the Zotero read is another now. Such an
//!   item is fetched and placed again at the next read.
//! - `zotero_items.data`: the fields the bridge reads, as Zotero gave them; and under `bookmole`,
//!   for a work, the book this device placed it on ([`ZoteroPlaced`]), and for an annotation, the
//!   book its highlight was written to and the name it was written under ([`ZoteroWritten`]).
//!   Every fold of two books moves both to the book that remains ([`follow_folds_in`]).
//! - `zotero_libraries.name`: as JSON, the Zotero the kept versions are of: its
//!   `Zotero-Server-ID` (Zotero 10 and later) and the zotero.org library it is signed in to; and
//!   the name this device gave that Zotero's library, for one that names itself by neither;
//!   `unsynced` while a work's record waits for its book's id in sync
//!   ([`Storage::fill_record_syncs`]).
//!   `version`: the library's version at the last read that took in every change. `read_at`:
//!   Zotero's time of its newest edit as a read began; every edit before it was taken in once a
//!   read completes.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::{Row, SqliteConnection};

use super::imported_highlights::upsert_imported_in;
use super::{Storage, now_unix};
use crate::error::{EngineError, Result};
use crate::highlight_origin::{ImportedHighlight, ImportedOutcome};

/// `+key`: ordered by `key`, the planner walks the library's every item instead of the parent's.
const CHILDREN_SQL: &str = "SELECT key FROM zotero_items
     WHERE library = ? AND parent_key = ? AND item_type = ? ORDER BY +key LIMIT ?";

/// One Zotero item as last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoteroRow {
    pub key: String,
    pub version: i64,
    pub item_type: String,
    pub parent_key: Option<String>,
    /// The fields of the item's `data` the bridge reads, as JSON.
    pub data: String,
}

/// The version of a kept item not yet done with.
pub(crate) const UNFINISHED: i64 = -1;
/// The key of `data` under which the book a work was placed on is kept. Zotero names no field
/// so, and only the fields the bridge reads come from Zotero.
const PLACED: &str = "bookmole";

/// Item types that hang under another item and are no work of their own.
pub(crate) const CHILD_TYPES: [&str; 3] = ["note", "attachment", "annotation"];

/// SQL: the kept item `z` is a work: an item of its own that is not a note, attachment or
/// annotation, or an attachment of its own that annotations hang under.
const WORK_SQL: &str = "z.parent_key IS NULL
    AND (z.item_type NOT IN ('note', 'attachment', 'annotation')
         OR (z.item_type = 'attachment' AND EXISTS (
             SELECT 1 FROM zotero_items a
              WHERE a.library = z.library AND a.parent_key = z.key
                AND a.item_type = 'annotation')))";

/// SQL: Zotero has the kept item `z` itself in its trash.
const TRASHED_SQL: &str = "COALESCE(json_extract(z.data, '$.deleted') IN (1, 'true'), 0)";

/// SQL: the kept work `w` needs no placing: this device placed it on a book still here (in the
/// library or in Recently deleted); a book holds it by the name `?S` (`users/<id>`) gives it;
/// or the book it was placed on was removed for good, and Zotero has not changed it since. A
/// book removed for good is in `books_gone` where the library syncs, and otherwise left no book
/// holding the work's names, as one folded into another would.
const PLACED_SQL: &str =
    "COALESCE(json_extract(w.data, '$.bookmole.book') IN (SELECT id FROM books)
    OR (?S IS NOT NULL AND EXISTS (
        SELECT 1 FROM item_identifiers i
         WHERE i.scheme = 'zotero' AND i.value = ?S || '/items/' || w.key))
    OR (json_extract(w.data, '$.bookmole.book') IS NOT NULL
        AND COALESCE(json_extract(w.data, '$.bookmole.changed'), 0) = 0
        AND (json_extract(w.data, '$.bookmole.sync') IN (SELECT book FROM books_gone)
             OR NOT EXISTS (
                 SELECT 1 FROM item_identifiers i
                  WHERE i.scheme = 'zotero' AND i.source = 'zotero'
                    AND i.value IN ('library/items/' || w.key, ?S || '/items/' || w.key)))), 0)";

/// What the kept versions of a library are of, and since when Zotero's own edits are looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZoteroSource {
    /// The `Zotero-Server-ID` of the Zotero read; `None` for one that sends none (before 10).
    pub server: Option<String>,
    /// The zotero.org library that Zotero is signed in to (`users/<id>`); `None` where it is not.
    pub library: Option<String>,
    /// The library's version at the last read that took in every change.
    pub version: i64,
    /// Unix seconds by Zotero's clock: its edits before this were all taken in once a read
    /// completes.
    pub since: i64,
    /// This device's name for the Zotero library read, made once and kept through every change
    /// of Zotero: what a highlight is known by where Zotero names its library by neither a
    /// zotero.org library nor its installation.
    pub here: String,
}

impl ZoteroSource {
    /// The library a highlight read from this Zotero is known by: the zotero.org library it is
    /// signed in to, else the installation, else this device's name for it. Two Zoteros that are
    /// not one library never give one highlight, however their keys agree.
    pub(crate) fn highlight_library(&self) -> String {
        match (&self.library, &self.server) {
            (Some(scope), _) => scope.clone(),
            (None, Some(server)) => format!("installation/{server}"),
            (None, None) => format!("here/{}", self.here),
        }
    }
}

/// How surely the name of a highlight's library tells one annotation on every device: a
/// zotero.org library's, then an installation's, then the name one device gave a Zotero.
pub(crate) fn name_strength(name: &str) -> u8 {
    if name.starts_with("here/") {
        0
    } else if name.starts_with("installation/") {
        1
    } else {
        2
    }
}

/// A new name for a Zotero library no other name is known by.
pub(crate) fn new_here() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).ok();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An item as kept, for telling what to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZoteroKept {
    /// The version kept; `None` while the item is not yet done with.
    pub version: Option<i64>,
    /// Zotero has the item itself in its trash.
    pub trashed: bool,
    pub parent_key: Option<String>,
}

/// The book this device placed a work on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ZoteroPlaced {
    pub book: i64,
    /// The book's id in sync, where the library syncs, so that a removal for good is known
    /// after the book is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<String>,
    /// Zotero changed the work after it was placed so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changed: bool,
}

/// The highlight this device wrote of an annotation: on which book, under which name, and which
/// row it is. A read that finds the annotation's work on another book, or knows it by another
/// name, moves that highlight rather than writing a second. The row is followed wherever another
/// device takes it, never looked for by the annotation's key: another library's annotation may
/// share the key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ZoteroWritten {
    pub book: i64,
    pub highlight: String,
    /// The highlight's id here.
    #[serde(default)]
    pub id: Option<i64>,
    /// Its `created_at`. `highlights.id` is no `AUTOINCREMENT`: the largest id, deleted, is given
    /// to the next row, which this tells apart unless both came in one second.
    #[serde(default)]
    pub at: Option<i64>,
    /// The largest `zotero_highlights_gone.seq` when the id was recorded: a larger one for the id
    /// means the row was deleted since, and the id is another row's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<i64>,
    /// Its id in sync, once sync collected it: the trail to the row it was folded into after it
    /// is gone from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<String>,
}

/// Where a highlight this device wrote of an annotation is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WrittenAt {
    pub id: i64,
    pub book: i64,
    pub name: String,
}

/// What taking an item found of it as kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Taken {
    /// Not kept before.
    New,
    /// Kept with other fields.
    Changed,
    /// Kept as it is, but not yet done with.
    Unfinished,
    /// Kept as it is, at another version: only the version is written.
    Restamped,
    /// Kept as it is, at this version: nothing is written.
    Same,
}

impl Taken {
    /// Whether the item is to be done with, and kept [`UNFINISHED`] until it is.
    pub(crate) fn to_do(self) -> bool {
        matches!(self, Taken::New | Taken::Changed | Taken::Unfinished)
    }
}

fn row_of(r: &sqlx::sqlite::SqliteRow) -> Result<ZoteroRow> {
    Ok(ZoteroRow {
        key: r.try_get("key")?,
        version: r.try_get("version")?,
        item_type: r.try_get("item_type")?,
        parent_key: r.try_get("parent_key")?,
        data: r.try_get("data")?,
    })
}

/// The fields Zotero gave of a kept `data`, without what this device wrote beside them.
fn zotero_fields(data: &str) -> Option<Value> {
    let mut v: Value = serde_json::from_str(data).ok()?;
    v.as_object_mut()?.remove(PLACED);
    Some(v)
}

fn limit_of(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

/// Records, in the caller's transaction, that this device placed the kept work `key` on the
/// book `book`, and keeps the work unfinished until its annotations are written.
pub(crate) async fn set_placed_in(
    conn: &mut SqliteConnection,
    library: &str,
    key: &str,
    book: i64,
) -> Result<()> {
    let placed = ZoteroPlaced {
        book,
        sync: crate::sync::book_gid(&mut *conn, book).await?,
        changed: false,
    };
    sqlx::query(
        "UPDATE zotero_items SET data = json_set(data, '$.bookmole', json(?3)), version = ?4
          WHERE library = ?1 AND key = ?2",
    )
    .bind(library)
    .bind(key)
    .bind(serde_json::to_string(&placed)?)
    .bind(UNFINISHED)
    .execute(&mut *conn)
    .await?;
    if placed.sync.is_none() {
        await_book_ids(conn, library).await?;
    }
    Ok(())
}

/// Marks that a record of `library` waits for an id in sync, its work's book's or its
/// highlight's: a row has none until sync collects it, and none at all while the library does
/// not sync.
async fn await_book_ids(conn: &mut SqliteConnection, library: &str) -> Result<()> {
    sqlx::query(
        "UPDATE zotero_libraries SET name = json_set(COALESCE(name, '{}'), '$.unsynced', 1)
          WHERE library = ? AND json_extract(name, '$.unsynced') IS NOT 1",
    )
    .bind(library)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Off, no record is given its book's id in sync later, as a test of the repair's following
    /// of folds alone needs.
    pub(crate) static FILL_SYNCS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Records given their book's id in sync in one transaction of [`Storage::fill_record_syncs`].
pub(crate) const FILL_CHUNK: usize = 2_000;
/// Between two of those transactions, so that another writer waiting on the lock takes it.
const FILL_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

/// Works' records written before their books had an id in sync, whose books have one now.
/// Reads the sync kernel's own `fongo_ids` (`local` is a book's id): `Replica::gids_in` gives
/// each row its group's id, not its own.
const FILLABLE_SQL: &str = "SELECT z.rowid FROM zotero_items z
      WHERE z.item_type <> 'annotation' AND instr(z.data, '\"bookmole\"') > 0
        AND json_extract(z.data, '$.bookmole.sync') IS NULL
        AND EXISTS (SELECT 1 FROM fongo_ids i
                     WHERE i.collection = 'books'
                       AND i.local = json_extract(z.data, '$.bookmole.book'))
      ORDER BY z.rowid";

/// `?1`: the rows of [`FILLABLE_SQL`] to fill.
const FILL_SQL: &str = "UPDATE zotero_items SET data = json_set(data, '$.bookmole.sync',
          (SELECT lower(hex(i.gid)) FROM fongo_ids i
            WHERE i.collection = 'books' AND i.local = json_extract(data, '$.bookmole.book')))
  WHERE rowid IN (SELECT value FROM json_each(?1))
    AND json_extract(data, '$.bookmole.sync') IS NULL
    AND EXISTS (SELECT 1 FROM fongo_ids i
                 WHERE i.collection = 'books' AND i.local = json_extract(data, '$.bookmole.book'))";

/// SQL: the highlight the record of the annotation `z` names is here, the row it wrote.
const WRITTEN_HERE_SQL: &str = "EXISTS (SELECT 1 FROM highlights h
      WHERE h.id = json_extract(z.data, '$.bookmole.id')
        AND h.created_at = json_extract(z.data, '$.bookmole.at'))
  AND NOT EXISTS (SELECT 1 FROM zotero_highlights_gone g
      WHERE g.id = json_extract(z.data, '$.bookmole.id')
        AND g.seq > coalesce(json_extract(z.data, '$.bookmole.gone'), 0))";

/// Annotations' records written before their highlights had an id in sync, whose highlights
/// have one now, as [`FILLABLE_SQL`] for works.
fn fillable_highlights_sql() -> String {
    format!(
        "SELECT z.rowid FROM zotero_items z
          WHERE z.item_type = 'annotation' AND instr(z.data, '\"bookmole\"') > 0
            AND json_extract(z.data, '$.bookmole.gid') IS NULL AND {WRITTEN_HERE_SQL}
            AND EXISTS (SELECT 1 FROM fongo_ids i
                         WHERE i.collection = 'highlights'
                           AND i.local = json_extract(z.data, '$.bookmole.id'))
          ORDER BY z.rowid"
    )
}

/// `?1`: the rows of [`fillable_highlights_sql`] to fill.
fn fill_highlights_sql() -> String {
    format!(
        "UPDATE zotero_items AS z SET data = json_set(z.data, '$.bookmole.gid',
              (SELECT lower(hex(i.gid)) FROM fongo_ids i
                WHERE i.collection = 'highlights'
                  AND i.local = json_extract(z.data, '$.bookmole.id')))
          WHERE z.rowid IN (SELECT value FROM json_each(?1))
            AND json_extract(z.data, '$.bookmole.gid') IS NULL AND {WRITTEN_HERE_SQL}
            AND EXISTS (SELECT 1 FROM fongo_ids i
                         WHERE i.collection = 'highlights'
                           AND i.local = json_extract(z.data, '$.bookmole.id'))"
    )
}

/// `?1`: the folds as `[[goes, stays], ...]`. The records are read once, however many folds.
const FOLLOW_SQL: &str = "UPDATE zotero_items SET data = json_set(data, '$.bookmole.book',
          (SELECT value ->> 1 FROM json_each(?1)
            WHERE value ->> 0 = json_extract(data, '$.bookmole.book')))
  WHERE instr(data, '\"bookmole\"') > 0
    AND json_extract(data, '$.bookmole.book') IN (SELECT value ->> 0 FROM json_each(?1))
  RETURNING library, key, item_type, json_extract(data, '$.bookmole.book')";

/// Moves, in the caller's transaction, what this device recorded of Zotero items on each book
/// folded away to the book that remains of its fold, `(goes, stays)`: the works placed there and
/// the highlights written there. One look through the records for all of them.
pub(crate) async fn follow_folds_in(
    conn: &mut SqliteConnection,
    folds: &[(i64, i64)],
) -> Result<()> {
    if folds.is_empty() {
        return Ok(());
    }
    let pairs = serde_json::to_string(folds)?;
    let moved: Vec<(String, String, String, i64)> = sqlx::query_as(FOLLOW_SQL)
        .bind(pairs)
        .fetch_all(&mut *conn)
        .await?;
    let works: Vec<&(String, String, String, i64)> = moved
        .iter()
        .filter(|(_, _, item_type, _)| item_type != "annotation")
        .collect();
    if works.is_empty() {
        return Ok(());
    }
    // A work's record names its book in sync too, by which a removal for good is known.
    let mut stays: Vec<i64> = works.iter().map(|w| w.3).collect();
    stays.sort_unstable();
    stays.dedup();
    let gids = crate::sync::book_gids(&mut *conn, &stays).await?;
    let mut waiting = Vec::new();
    for (library, key, _, book) in works {
        let sync = gids.get(book);
        sqlx::query(
            "UPDATE zotero_items SET data = CASE WHEN ?3 IS NULL
                     THEN json_remove(data, '$.bookmole.sync')
                     ELSE json_set(data, '$.bookmole.sync', ?3) END
              WHERE library = ?1 AND key = ?2",
        )
        .bind(library)
        .bind(key)
        .bind(sync)
        .execute(&mut *conn)
        .await?;
        if sync.is_none() && !waiting.contains(library) {
            waiting.push(library.clone());
        }
    }
    for library in waiting {
        await_book_ids(conn, &library).await?;
    }
    Ok(())
}

impl Storage {
    pub(crate) async fn zotero_source(&self, library: &str) -> Result<Option<ZoteroSource>> {
        let row: Option<(Option<String>, i64, i64)> =
            sqlx::query_as("SELECT name, version, read_at FROM zotero_libraries WHERE library = ?")
                .bind(library)
                .fetch_optional(self.pool())
                .await?;
        Ok(row.map(|(name, version, since)| {
            let name: Value = name
                .and_then(|n| serde_json::from_str(&n).ok())
                .unwrap_or(Value::Null);
            let text = |k: &str| name.get(k).and_then(Value::as_str).map(str::to_string);
            ZoteroSource {
                server: text("server"),
                library: text("library"),
                version,
                since,
                here: text("here").unwrap_or_else(new_here),
            }
        }))
    }

    pub(crate) async fn set_zotero_source(
        &self,
        library: &str,
        source: &ZoteroSource,
    ) -> Result<()> {
        let name = serde_json::json!({
            "server": source.server, "library": source.library, "here": source.here
        });
        sqlx::query(
            "INSERT INTO zotero_libraries (library, name, version, read_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (library) DO UPDATE SET
               name = CASE WHEN json_extract(zotero_libraries.name, '$.unsynced') = 1
                           THEN json_set(?2, '$.unsynced', 1) ELSE ?2 END,
               version = ?3, read_at = ?4",
        )
        .bind(library)
        .bind(name.to_string())
        .bind(source.version)
        .bind(source.since)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Which of the kept items `keys` Zotero has in its trash, in one look.
    pub(crate) async fn zotero_trashed(
        &self,
        library: &str,
        keys: &[&String],
    ) -> Result<std::collections::BTreeSet<String>> {
        if keys.is_empty() {
            return Ok(std::collections::BTreeSet::new());
        }
        let found: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT z.key FROM zotero_items z
              WHERE z.library = ?1 AND z.key IN (SELECT value FROM json_each(?2))
                AND {TRASHED_SQL}"
        ))
        .bind(library)
        .bind(serde_json::to_string(keys)?)
        .fetch_all(self.pool())
        .await?;
        Ok(found.into_iter().collect())
    }

    /// Whether anything of `library` is kept.
    pub(crate) async fn zotero_has_items(&self, library: &str) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM zotero_items WHERE library = ?)")
                .bind(library)
                .fetch_one(self.pool())
                .await?,
        )
    }

    /// Makes every item kept of `library` not yet done with: the versions kept are of a Zotero
    /// other than the one read now, and each item is to be fetched and placed again.
    pub(crate) async fn unfinish_zotero_library(&self, library: &str) -> Result<()> {
        sqlx::query("UPDATE zotero_items SET version = ?2 WHERE library = ?1")
            .bind(library)
            .bind(UNFINISHED)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Keeps each of `rows` as Zotero gave it, in one transaction, and says what each found: an
    /// item new or changed, or not yet done with before, is kept [`UNFINISHED`] until
    /// [`Storage::finish_zotero_items`]; one the same at another version only takes the version.
    /// The book a work was placed on stays with it, marked changed where Zotero changed it.
    pub(crate) async fn take_zotero_items(
        &self,
        library: &str,
        rows: &[ZoteroRow],
    ) -> Result<Vec<Taken>> {
        let mut tx = self.begin_write().await?;
        let now = now_unix();
        let mut taken = Vec::with_capacity(rows.len());
        for row in rows {
            let kept: Option<(i64, String, Option<String>, String)> = sqlx::query_as(
                "SELECT version, item_type, parent_key, data FROM zotero_items
                  WHERE library = ? AND key = ?",
            )
            .bind(library)
            .bind(&row.key)
            .fetch_optional(&mut *tx)
            .await?;
            let (t, placed) = match &kept {
                None => (Taken::New, None),
                Some((version, item_type, parent_key, data)) => {
                    let fields = zotero_fields(data);
                    let same = *item_type == row.item_type
                        && *parent_key == row.parent_key
                        && fields.is_some()
                        && fields == serde_json::from_str(&row.data).ok();
                    let placed = serde_json::from_str::<Value>(data)
                        .ok()
                        .and_then(|mut v| v.as_object_mut()?.remove(PLACED));
                    let t = match (same, *version) {
                        (false, _) => Taken::Changed,
                        (true, UNFINISHED) => Taken::Unfinished,
                        (true, v) if v == row.version => Taken::Same,
                        (true, _) => Taken::Restamped,
                    };
                    (t, placed)
                }
            };
            match t {
                Taken::Same => {}
                Taken::Restamped => {
                    sqlx::query(
                        "UPDATE zotero_items SET version = ?3, read_at = ?4
                          WHERE library = ?1 AND key = ?2",
                    )
                    .bind(library)
                    .bind(&row.key)
                    .bind(row.version)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                }
                Taken::New | Taken::Changed | Taken::Unfinished => {
                    let mut data: Value = serde_json::from_str(&row.data)?;
                    if let (Some(o), Some(mut p)) = (data.as_object_mut(), placed) {
                        if t == Taken::Changed
                            && let Some(p) = p.as_object_mut()
                        {
                            p.insert("changed".into(), Value::Bool(true));
                        }
                        o.insert(PLACED.to_string(), p);
                    }
                    sqlx::query(
                        "INSERT INTO zotero_items
                                (library, key, version, item_type, parent_key, data, read_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                         ON CONFLICT (library, key) DO UPDATE SET
                             version = ?3, item_type = ?4, parent_key = ?5, data = ?6,
                             read_at = ?7",
                    )
                    .bind(library)
                    .bind(&row.key)
                    .bind(UNFINISHED)
                    .bind(&row.item_type)
                    .bind(&row.parent_key)
                    .bind(data.to_string())
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                }
            }
            taken.push(t);
        }
        tx.commit().await?;
        Ok(taken)
    }

    /// Keeps each of `items` (key and version) as done with, where it is still unfinished.
    pub(crate) async fn finish_zotero_items(
        &self,
        library: &str,
        items: &[(String, i64)],
    ) -> Result<()> {
        for chunk in items.chunks(500) {
            let mut tx = self.begin_write().await?;
            for (key, version) in chunk {
                sqlx::query(
                    "UPDATE zotero_items SET version = ?3
                      WHERE library = ?1 AND key = ?2 AND version = ?4",
                )
                .bind(library)
                .bind(key)
                .bind(version)
                .bind(UNFINISHED)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        }
        Ok(())
    }

    pub(crate) async fn zotero_item(&self, library: &str, key: &str) -> Result<Option<ZoteroRow>> {
        sqlx::query(
            "SELECT key, version, item_type, parent_key, data FROM zotero_items
              WHERE library = ? AND key = ?",
        )
        .bind(library)
        .bind(key)
        .fetch_optional(self.pool())
        .await?
        .as_ref()
        .map(row_of)
        .transpose()
    }

    /// The keys of the items of type `item_type` kept under `parent`, at most `limit`, by key.
    pub(crate) async fn zotero_children(
        &self,
        library: &str,
        parent: &str,
        item_type: &str,
        limit: usize,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(CHILDREN_SQL)
            .bind(library)
            .bind(parent)
            .bind(item_type)
            .bind(limit_of(limit))
            .fetch_all(self.pool())
            .await?)
    }

    /// Every item kept of `library`, at most `limit`.
    pub(crate) async fn zotero_kept(
        &self,
        library: &str,
        limit: usize,
    ) -> Result<HashMap<String, ZoteroKept>> {
        let rows: Vec<(String, i64, Option<String>, bool)> = sqlx::query_as(&format!(
            "SELECT z.key, z.version, z.parent_key, {TRASHED_SQL} FROM zotero_items z
              WHERE z.library = ? ORDER BY z.key LIMIT ?"
        ))
        .bind(library)
        .bind(limit_of(limit))
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(key, version, parent_key, trashed)| {
                let kept = ZoteroKept {
                    version: (version != UNFINISHED).then_some(version),
                    trashed,
                    parent_key,
                };
                (key, kept)
            })
            .collect())
    }

    /// The book this device placed the kept work `key` on, as it recorded it.
    pub(crate) async fn zotero_placed(
        &self,
        library: &str,
        key: &str,
    ) -> Result<Option<ZoteroPlaced>> {
        let placed: Option<Option<String>> = sqlx::query_scalar(
            "SELECT json_extract(data, '$.bookmole') FROM zotero_items
              WHERE library = ? AND key = ?",
        )
        .bind(library)
        .bind(key)
        .fetch_optional(self.pool())
        .await?;
        Ok(placed.flatten().and_then(|p| serde_json::from_str(&p).ok()))
    }

    /// Forgets which book the kept work `key` was placed on.
    pub(crate) async fn unset_zotero_placed(&self, library: &str, key: &str) -> Result<()> {
        sqlx::query(
            "UPDATE zotero_items SET data = json_remove(data, '$.bookmole')
              WHERE library = ? AND key = ?",
        )
        .bind(library)
        .bind(key)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// The keys of works kept from Zotero, done with and not in its trash, that need placing
    /// (see [`PLACED_SQL`]), at most `limit`, by key: those an earlier read could not place, and
    /// those whose book was folded into another.
    pub(crate) async fn zotero_unplaced(
        &self,
        library: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT z.key FROM zotero_items z
              WHERE z.library = ?1 AND z.version <> ?4 AND {WORK_SQL} AND NOT {TRASHED_SQL}
                AND NOT {placed}
              ORDER BY z.key LIMIT ?2",
            placed = PLACED_SQL.replace("w.", "z.").replace("?S", "?3")
        ))
        .bind(library)
        .bind(limit_of(limit))
        .bind(scope)
        .bind(UNFINISHED)
        .fetch_all(self.pool())
        .await?)
    }

    /// How many annotations kept from Zotero, of a kind a highlight holds and not in its trash,
    /// hang under a work that needs placing, or under an attachment not kept.
    pub(crate) async fn zotero_waiting(&self, library: &str, scope: Option<&str>) -> Result<usize> {
        let n: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM zotero_items z
               LEFT JOIN zotero_items t ON t.library = z.library AND t.key = z.parent_key
               LEFT JOIN zotero_items w
                 ON w.library = z.library AND w.key = COALESCE(t.parent_key, t.key)
              WHERE z.library = ?1 AND z.item_type = 'annotation'
                AND json_extract(z.data, '$.annotationType')
                    IN ('highlight', 'underline', 'note', 'text')
                AND NOT {TRASHED_SQL}
                AND (w.key IS NULL OR NOT {placed})",
            placed = PLACED_SQL.replace("?S", "?2")
        ))
        .bind(library)
        .bind(scope)
        .fetch_one(self.pool())
        .await?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Whether the book `id` is here, in the library or in Recently deleted.
    pub(crate) async fn book_present(&self, id: i64) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM books WHERE id = ?)")
                .bind(id)
                .fetch_one(self.pool())
                .await?,
        )
    }

    /// Whether the book a work was placed on, `placed`, now gone, was removed for good rather
    /// than folded into another: it is in `books_gone`, or no book holds any of `names`, the
    /// work's `zotero` identifiers, which a fold hands on.
    pub(crate) async fn zotero_gone_for_good(
        &self,
        placed: &ZoteroPlaced,
        names: &[String],
    ) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT COALESCE(?1 IN (SELECT book FROM books_gone), 0)
                 OR NOT EXISTS (
                     SELECT 1 FROM item_identifiers
                      WHERE scheme = 'zotero' AND source = 'zotero'
                        AND value IN (SELECT value FROM json_each(?2)))",
        )
        .bind(placed.sync.as_deref())
        .bind(serde_json::to_string(names)?)
        .fetch_one(self.pool())
        .await?)
    }

    /// The books holding the `zotero` identifier `value`, in the library or in Recently deleted,
    /// those in the library first, at most `limit`.
    pub(crate) async fn books_holding_zotero(&self, value: &str, limit: usize) -> Result<Vec<i64>> {
        self.books_holding_identifier("zotero", value, limit).await
    }

    /// Every book holding a Zotero item, of any library.
    pub(crate) async fn books_holding_any_zotero(&self) -> Result<std::collections::HashSet<i64>> {
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT book_id FROM item_identifiers WHERE scheme = 'zotero'",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(ids.into_iter().collect())
    }

    /// The books holding the identifier `scheme:value`, as [`Storage::books_holding_zotero`].
    pub(crate) async fn books_holding_identifier(
        &self,
        scheme: &str,
        value: &str,
        limit: usize,
    ) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT i.book_id FROM item_identifiers i
              WHERE i.scheme = ?3 AND i.value = ?1
              ORDER BY NOT {}, i.book_id LIMIT ?2",
            super::present_sql("i.book_id")
        ))
        .bind(value)
        .bind(limit_of(limit))
        .bind(scheme)
        .fetch_all(self.pool())
        .await?)
    }

    /// Whether the book `id` holds the `zotero` identifier of an item of a zotero.org library
    /// other than `scope` (`users/<id>`).
    pub(crate) async fn holds_other_zotero_library(&self, id: i64, scope: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM item_identifiers
              WHERE book_id = ?1 AND scheme = 'zotero'
                AND (substr(value, 1, 6) = 'users/' OR substr(value, 1, 7) = 'groups/')
                AND substr(value, 1, length(?2) + 1) <> ?2 || '/')",
        )
        .bind(id)
        .bind(scope)
        .fetch_one(self.pool())
        .await?)
    }

    /// The `(scheme, value)` of each identifier the book `id` holds of `schemes`, by any source.
    pub(crate) async fn identifiers_of(
        &self,
        id: i64,
        schemes: &[&str],
    ) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT scheme, value FROM item_identifiers
              WHERE book_id = ?1 AND scheme IN (SELECT value FROM json_each(?2))
              ORDER BY scheme, value",
        )
        .bind(id)
        .bind(serde_json::to_string(schemes)?)
        .fetch_all(self.pool())
        .await?)
    }

    /// The highlights of origin Zotero known by any of `origin_ids`, on any book.
    pub(crate) async fn zotero_highlights(&self, origin_ids: &[String]) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM highlights
              WHERE origin = 'zotero' AND origin_id IN (SELECT value FROM json_each(?))
              ORDER BY id",
        )
        .bind(serde_json::to_string(origin_ids)?)
        .fetch_all(self.pool())
        .await?)
    }

    /// Where the highlight this device wrote of the annotation `key`, as `was` records it, is
    /// now: the row it wrote, on whatever book and under whatever name another device gave it;
    /// where that row was folded away, the one it was folded into. `None` where it is gone, or
    /// is no longer a Zotero highlight of that annotation.
    pub(crate) async fn zotero_highlight_written(
        &self,
        key: &str,
        was: &ZoteroWritten,
    ) -> Result<Option<WrittenAt>> {
        const AT: &str = "SELECT id, book_id, origin_id FROM highlights WHERE origin = 'zotero'";
        let mut conn = self.pool().acquire().await?;
        let mut found: Option<(i64, i64, Option<String>)> = match (was.id, was.at) {
            (Some(id), Some(at)) => {
                sqlx::query_as(&format!(
                    "{AT} AND id = ? AND created_at = ?
                       AND NOT EXISTS (SELECT 1 FROM zotero_highlights_gone
                                        WHERE id = highlights.id AND seq > ?)"
                ))
                .bind(id)
                .bind(at)
                .bind(was.gone.unwrap_or(0))
                .fetch_optional(&mut *conn)
                .await?
            }
            _ => {
                sqlx::query_as(&format!(
                    "{AT} AND book_id = ? AND origin_id = ? ORDER BY id LIMIT 1"
                ))
                .bind(was.book)
                .bind(&was.highlight)
                .fetch_optional(&mut *conn)
                .await?
            }
        };
        if let (Some((id, _, _)), Some(gid)) = (&found, &was.gid)
            && !crate::sync::highlight_carries(&mut conn, *id, gid).await?
        {
            found = None;
        }
        if found.is_none()
            && let Some(gid) = &was.gid
            && let Some(id) = crate::sync::highlight_of_gid(&mut conn, gid).await?
        {
            found = sqlx::query_as(&format!("{AT} AND id = ?"))
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?;
        }
        let annotation = format!("/items/{key}");
        Ok(found.and_then(|(id, book, name)| {
            let name = name.filter(|n| n.ends_with(&annotation))?;
            Some(WrittenAt { id, book, name })
        }))
    }

    /// Moves this device's record of the kept work `key` to the book `book`, leaving whether the
    /// work is done with as it is.
    pub(crate) async fn move_zotero_placed(
        &self,
        library: &str,
        key: &str,
        book: i64,
    ) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let sync = crate::sync::book_gid(&mut tx, book).await?;
        let moved = sqlx::query(
            "UPDATE zotero_items SET data = CASE WHEN ?4 IS NULL
                     THEN json_remove(json_set(data, '$.bookmole.book', ?3), '$.bookmole.sync')
                     ELSE json_set(data, '$.bookmole.book', ?3, '$.bookmole.sync', ?4) END
              WHERE library = ?1 AND key = ?2 AND json_extract(data, '$.bookmole.book') IS NOT NULL",
        )
        .bind(library)
        .bind(key)
        .bind(book)
        .bind(sync.as_deref())
        .execute(&mut *tx)
        .await?;
        if sync.is_none() && moved.rows_affected() > 0 {
            await_book_ids(&mut tx, library).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Writes into each work's record the id its book has in sync, where the record was written
    /// before the book had one, so that the fold trail ([`Storage::zotero_folded_into`]) leads
    /// from it once the book is folded away. Runs after a sync, outside its transactions, in
    /// transactions of [`FILL_CHUNK`] records; reads the records only while a library is marked
    /// as waiting. Gives the records filled in each transaction, and how long it took.
    pub(crate) async fn fill_record_syncs(&self) -> Result<Vec<(usize, std::time::Duration)>> {
        #[cfg(test)]
        if !FILL_SYNCS.with(std::cell::Cell::get) {
            return Ok(Vec::new());
        }
        let waiting: Vec<String> = sqlx::query_scalar(
            "SELECT library FROM zotero_libraries WHERE json_extract(name, '$.unsynced') = 1",
        )
        .fetch_all(self.pool())
        .await?;
        if waiting.is_empty() || !crate::sync::installed(&mut *self.pool().acquire().await?).await?
        {
            return Ok(Vec::new());
        }
        let mut filled = Vec::new();
        for (fillable, fill) in [
            (FILLABLE_SQL.to_string(), FILL_SQL.to_string()),
            (fillable_highlights_sql(), fill_highlights_sql()),
        ] {
            let rows: Vec<i64> = sqlx::query_scalar(&fillable).fetch_all(self.pool()).await?;
            for chunk in rows.chunks(FILL_CHUNK) {
                if !filled.is_empty() {
                    tokio::time::sleep(FILL_PAUSE).await;
                }
                let began = std::time::Instant::now();
                let mut tx = self.begin_write().await?;
                let done = sqlx::query(&fill)
                    .bind(serde_json::to_string(chunk)?)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                let records = usize::try_from(done.rows_affected()).unwrap_or(usize::MAX);
                filled.push((records, began.elapsed()));
            }
        }
        // In one transaction with the look, so that no record written meanwhile loses its mark.
        let mut tx = self.begin_write().await?;
        let still: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT DISTINCT z.library FROM zotero_items z
              WHERE z.item_type <> 'annotation' AND instr(z.data, '\"bookmole\"') > 0
                AND json_extract(z.data, '$.bookmole.sync') IS NULL
                AND EXISTS (SELECT 1 FROM books b
                             WHERE b.id = json_extract(z.data, '$.bookmole.book'))
             UNION
             SELECT z.library FROM zotero_items z
              WHERE z.item_type = 'annotation' AND instr(z.data, '\"bookmole\"') > 0
                AND json_extract(z.data, '$.bookmole.gid') IS NULL AND {WRITTEN_HERE_SQL}"
        ))
        .fetch_all(&mut *tx)
        .await?;
        for library in waiting.iter().filter(|l| !still.contains(l)) {
            sqlx::query(
                "UPDATE zotero_libraries SET name = json_remove(name, '$.unsynced')
                  WHERE library = ?",
            )
            .bind(library)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(filled)
    }

    /// The book a book known in sync as `sync`, gone from here, was folded into, where the library
    /// syncs: the fold's trail.
    pub(crate) async fn zotero_folded_into(&self, sync: &str) -> Result<Option<i64>> {
        let mut conn = self.pool().acquire().await?;
        let Some(id) = crate::sync::book_of_gid(&mut conn, sync).await? else {
            return Ok(None);
        };
        Ok(sqlx::query_scalar("SELECT id FROM books WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?)
    }

    /// Keeps the name `here` this device gave the Zotero library of `library`, where none is kept.
    pub(crate) async fn keep_zotero_here(&self, library: &str, here: &str) -> Result<()> {
        sqlx::query(
            "UPDATE zotero_libraries SET name = json_set(COALESCE(name, '{}'), '$.here', ?2)
              WHERE library = ?1 AND json_extract(name, '$.here') IS NULL",
        )
        .bind(library)
        .bind(here)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Where this device wrote the highlight of the kept annotation `key`, as it recorded it.
    pub(crate) async fn zotero_written(
        &self,
        library: &str,
        key: &str,
    ) -> Result<Option<ZoteroWritten>> {
        let written: Option<Option<String>> = sqlx::query_scalar(
            "SELECT json_extract(data, '$.bookmole') FROM zotero_items
              WHERE library = ? AND key = ?",
        )
        .bind(library)
        .bind(key)
        .fetch_optional(self.pool())
        .await?;
        Ok(written
            .flatten()
            .and_then(|w| serde_json::from_str(&w).ok()))
    }

    /// Writes each of `highlights`, `(annotation, book, highlight)`, as
    /// [`Storage::upsert_imported_highlight`] does, and records for each kept annotation which
    /// highlight it is; in one transaction, so that no highlight is ever where the record does not
    /// lead. A highlight refused as invalid is refused alone, and its record left as it was.
    pub(crate) async fn write_zotero_highlights(
        &self,
        library: &str,
        highlights: &[(String, i64, ImportedHighlight)],
    ) -> Result<Vec<Result<ImportedOutcome>>> {
        if highlights.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.begin_write().await?;
        let mut outcomes = Vec::with_capacity(highlights.len());
        let mut waits = false;
        for (key, book_id, h) in highlights {
            match upsert_imported_in(&mut tx, *book_id, h).await {
                Ok(outcome) => {
                    let name = h.origin_id.as_deref().unwrap_or_default();
                    waits |=
                        set_written_in(&mut tx, library, key, *book_id, name, outcome.id()).await?;
                    outcomes.push(Ok(outcome));
                }
                Err(e) if !matches!(e, EngineError::InvalidInput(_)) => return Err(e),
                Err(e) => outcomes.push(Err(e)),
            }
        }
        if waits {
            await_book_ids(&mut tx, library).await?;
        }
        tx.commit().await?;
        Ok(outcomes)
    }

    /// Moves the highlight `from` of the kept annotation `key` to the book `to` under `h`'s
    /// name, with everything the reader hangs off it; where `to` already holds a highlight by
    /// that name, the two are folded into it. Records which highlight it now is, in the same
    /// transaction. Gives that highlight; `None` where `from` is gone.
    pub(crate) async fn carry_zotero_highlight(
        &self,
        library: &str,
        key: &str,
        from: &WrittenAt,
        to: i64,
        h: &ImportedHighlight,
    ) -> Result<Option<i64>> {
        let name = h.origin_id.clone().unwrap_or_default();
        let mut tx = self.begin_write().await?;
        let here: Option<i64> = sqlx::query_scalar("SELECT book_id FROM highlights WHERE id = ?")
            .bind(from.id)
            .fetch_optional(&mut *tx)
            .await?;
        let (id, was_book) = match here {
            Some(book) => (from.id, book),
            None => return Ok(None),
        };
        let hash = super::imported_highlights::imported_identity_hash(h);
        let held: Option<i64> =
            sqlx::query_scalar("SELECT id FROM highlights WHERE book_id = ? AND identity_hash = ?")
                .bind(to)
                .bind(&hash)
                .fetch_optional(&mut *tx)
                .await?;
        if was_book != to {
            // What hangs off the highlight goes with it, as the reader's merge takes it along: a
            // card of a word the new book has a card of gives way to that one.
            for sql in [
                "UPDATE notes SET book_id = ?3 WHERE highlight_id = ?1 AND book_id = ?2",
                "DELETE FROM flashcards WHERE highlight_id = ?1 AND book_id = ?2
                    AND word IN (SELECT word FROM flashcards WHERE book_id = ?3)",
                "UPDATE flashcards SET book_id = ?3 WHERE highlight_id = ?1 AND book_id = ?2",
                "UPDATE readings SET card_highlight_id = NULL
                  WHERE card_highlight_id = ?1 AND book_id = ?2 AND ?3 IS NOT NULL",
            ] {
                sqlx::query(sql)
                    .bind(id)
                    .bind(was_book)
                    .bind(to)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        let now = match held {
            Some(keep) if keep != id => {
                super::highlights::fold_highlight(&mut tx, id, keep).await?;
                keep
            }
            _ => {
                // A copy or reading of the book it leaves is not the new book's.
                sqlx::query(
                    "UPDATE highlights SET book_id = ?2, origin_id = ?3, identity_hash = ?4,
                            copy_id = CASE WHEN book_id = ?2 THEN copy_id END,
                            reading_id = CASE WHEN book_id = ?2 THEN reading_id END
                      WHERE id = ?1",
                )
                .bind(id)
                .bind(to)
                .bind(&name)
                .bind(&hash)
                .execute(&mut *tx)
                .await?;
                id
            }
        };
        if set_written_in(&mut tx, library, key, to, &name, now).await? {
            await_book_ids(&mut tx, library).await?;
        }
        tx.commit().await?;
        Ok(Some(now))
    }
}

/// Records, in the caller's transaction, that the highlight of the kept annotation `key` is the
/// row `id`, on the book `book` under `name`. The id in sync recorded stays where the row does.
/// True where the record has no id in sync.
async fn set_written_in(
    conn: &mut SqliteConnection,
    library: &str,
    key: &str,
    book: i64,
    name: &str,
    id: i64,
) -> Result<bool> {
    let waits: Option<bool> = sqlx::query_scalar(
        "UPDATE zotero_items SET data = json_set(data, '$.bookmole', json_object(
                'book', ?3, 'highlight', ?4, 'id', ?5,
                'at', (SELECT created_at FROM highlights WHERE id = ?5),
                'gone', (SELECT coalesce(max(seq), 0) FROM zotero_highlights_gone),
                'gid', CASE WHEN json_extract(data, '$.bookmole.id') = ?5
                             AND json_extract(data, '$.bookmole.at')
                                 = (SELECT created_at FROM highlights WHERE id = ?5)
                             AND NOT EXISTS (SELECT 1 FROM zotero_highlights_gone
                                  WHERE id = ?5
                                    AND seq > coalesce(json_extract(data, '$.bookmole.gone'), 0))
                            THEN json_extract(data, '$.bookmole.gid') END))
          WHERE library = ?1 AND key = ?2
          RETURNING json_extract(data, '$.bookmole.gid') IS NULL",
    )
    .bind(library)
    .bind(key)
    .bind(book)
    .bind(name)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(waits.unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::Book;
    use crate::highlight_origin::HighlightOrigin;

    /// A highlight carried to a book that already holds one by the name it now has folds into
    /// that one, and its cards go along to that book, as a merge takes them: a card of a word the
    /// book has a card of gives way to it. No card is left on a book its highlight is not on.
    #[tokio::test]
    async fn a_highlight_folded_into_one_the_new_book_holds_takes_its_cards_along() {
        let (here, there) = (
            "here/0a1b2c3d4e5f6071/items/ANNOTAT1",
            "users/42/items/ANNOTAT1",
        );
        let named = |name: &str| {
            let mut h = ImportedHighlight::new(HighlightOrigin::Zotero, name, "Miss Brooke");
            h.origin_id = Some(name.into());
            h
        };
        for clash in [false, true] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let mut books = Vec::new();
            for title in ["Middlemarch", "Provincial Life in Middlemarch"] {
                let book = Book {
                    title: Some(title.into()),
                    ..Default::default()
                };
                books.push(s.upsert_book(&book, None).await.unwrap());
            }
            let (from, to) = (books[0], books[1]);
            let written = s
                .write_zotero_highlights(
                    "library",
                    &[
                        ("ANNOTAT1".into(), from, named(here)),
                        ("ANNOTAT1".into(), to, named(there)),
                    ],
                )
                .await
                .unwrap();
            assert!(written.iter().all(Result::is_ok), "{written:?}");
            let on = |book: i64| {
                let pool = s.pool().clone();
                async move {
                    sqlx::query_scalar::<_, i64>("SELECT id FROM highlights WHERE book_id = ?")
                        .bind(book)
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                }
            };
            let (carried, twin) = (on(from).await, on(to).await);
            s.insert_flashcard(from, Some(carried), "Brooke", None)
                .await
                .unwrap();
            let theirs = if clash { "Brooke" } else { "Dorothea" };
            s.insert_flashcard(to, Some(twin), theirs, None)
                .await
                .unwrap();

            let was = WrittenAt {
                id: carried,
                book: from,
                name: here.into(),
            };
            let moved = s
                .carry_zotero_highlight("library", "ANNOTAT1", &was, to, &named(there))
                .await
                .unwrap();
            assert_eq!(moved, Some(twin));
            let highlights: Vec<(i64, i64)> = sqlx::query_as("SELECT id, book_id FROM highlights")
                .fetch_all(s.pool())
                .await
                .unwrap();
            assert_eq!(highlights, [(twin, to)], "{clash}");
            let cards: Vec<(i64, Option<i64>, Option<i64>, String)> = sqlx::query_as(
                "SELECT f.book_id, f.highlight_id, h.book_id, f.word FROM flashcards f
                   LEFT JOIN highlights h ON h.id = f.highlight_id ORDER BY f.word",
            )
            .fetch_all(s.pool())
            .await
            .unwrap();
            let card = |word: &str| (to, Some(twin), Some(to), word.to_string());
            let expected = if clash {
                vec![card("Brooke")]
            } else {
                vec![card("Brooke"), card("Dorothea")]
            };
            assert_eq!(cards, expected, "{clash}");
        }
    }

    /// A highlight carried onto a book that holds its twin hands its references to the twin, as
    /// every fold of a passage does.
    #[tokio::test]
    async fn a_carried_highlight_folded_into_its_twin_hands_it_its_references() {
        use crate::refs::RefKind;
        let (here, there) = (
            "here/0a1b2c3d4e5f6071/items/ANNOTAT1",
            "users/42/items/ANNOTAT1",
        );
        let named = |name: &str| {
            let mut h = ImportedHighlight::new(HighlightOrigin::Zotero, name, "Miss Brooke");
            h.origin_id = Some(name.into());
            h
        };
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut books = Vec::new();
        for title in ["Middlemarch", "Provincial Life in Middlemarch"] {
            let book = Book {
                title: Some(title.into()),
                ..Default::default()
            };
            books.push(s.upsert_book(&book, None).await.unwrap());
        }
        let (from, to) = (books[0], books[1]);
        s.write_zotero_highlights(
            "library",
            &[
                ("ANNOTAT1".into(), from, named(here)),
                ("ANNOTAT1".into(), to, named(there)),
            ],
        )
        .await
        .unwrap();
        let on = async |book: i64| -> i64 {
            sqlx::query_scalar("SELECT id FROM highlights WHERE book_id = ?")
                .bind(book)
                .fetch_one(s.pool())
                .await
                .unwrap()
        };
        let (carried, twin) = (on(from).await, on(to).await);
        let refs = [
            s.ensure_ref(RefKind::Passage, carried).await.unwrap(),
            s.ensure_ref(RefKind::Passage, twin).await.unwrap(),
        ];
        let was = WrittenAt {
            id: carried,
            book: from,
            name: here.into(),
        };
        let moved = s
            .carry_zotero_highlight("library", "ANNOTAT1", &was, to, &named(there))
            .await
            .unwrap();
        assert_eq!(moved, Some(twin));
        for r in refs {
            assert_eq!(
                s.resolve_ref(Some(RefKind::Passage), r).await.unwrap(),
                Some((RefKind::Passage, twin))
            );
        }
    }

    /// Several folds at once, as one apply brings them: each record moves to the book that
    /// remains of its own book's fold, in one read of the records, and no other record moves.
    #[tokio::test]
    async fn the_records_follow_every_fold_of_an_apply_in_one_read() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {FOLLOW_SQL}"))
            .bind("[]")
            .fetch_all(s.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| r.try_get::<String, _>("detail").unwrap())
            .collect();
        let scans = plan.iter().filter(|d| d.contains("zotero_items")).count();
        assert_eq!(scans, 1, "{plan:?}");

        let records = [
            ("WORKAAA1", "journalArticle", 2),
            ("ANNA0001", "annotation", 2),
            ("WORKBBB2", "book", 3),
            ("WORKCCC3", "book", 4),
            ("WORKDDD4", "book", 1),
        ];
        for (key, item_type, book) in records {
            sqlx::query(
                "INSERT INTO zotero_items (library, key, version, item_type, data, read_at)
                 VALUES ('library', ?, 1, ?, ?, 0)",
            )
            .bind(key)
            .bind(item_type)
            .bind(json!({"title": "Middlemarch", "bookmole": {"book": book}}).to_string())
            .execute(s.pool())
            .await
            .unwrap();
        }
        let mut conn = s.pool().acquire().await.unwrap();
        follow_folds_in(&mut conn, &[(2, 1), (3, 4)]).await.unwrap();
        let books: Vec<(String, i64)> = sqlx::query_as(
            "SELECT key, json_extract(data, '$.bookmole.book') FROM zotero_items ORDER BY key",
        )
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        let expected = [
            ("ANNA0001", 1),
            ("WORKAAA1", 1),
            ("WORKBBB2", 4),
            ("WORKCCC3", 4),
            ("WORKDDD4", 1),
        ];
        assert_eq!(books, expected.map(|(k, b)| (k.to_string(), b)).to_vec());
    }

    /// A library of `works` works, each with a PDF and two annotations, whose books have ids in
    /// sync and whose records have none, as after the first sync of a library read whole (the
    /// kernel's rows for the books written directly: collecting that many books takes minutes).
    /// One more work is on a book sync has not collected yet. Gives the time to fill them all.
    async fn fill_cost(works: usize) -> std::time::Duration {
        let dir = tempfile::tempdir().unwrap();
        let s = Storage::connect(&format!("sqlite://{}", dir.path().join("app.db").display()))
            .await
            .unwrap();
        let setup = std::time::Instant::now();
        crate::sync::replica()
            .unwrap()
            .install(&mut s.pool().acquire().await.unwrap())
            .await
            .unwrap();
        let late = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let first = late + 1;
        for sql in [
            "INSERT INTO zotero_libraries (library, name, version, read_at)
             VALUES ('library', '{\"unsynced\":1}', 1, 0)",
            "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 + ?2 - 1)
             INSERT INTO zotero_items (library, key, version, item_type, parent_key, data, read_at)
             SELECT 'library', printf('W%07d', i), 1, 'book', NULL,
                    json_object('title', 'Middlemarch', 'bookmole', json_object('book', i)), 0
               FROM n
             UNION ALL
             SELECT 'library', printf('P%07d', i), 1, 'attachment', printf('W%07d', i),
                    json_object('title', 'Full Text PDF'), 0
               FROM n
             UNION ALL
             SELECT 'library', printf('%s%07d', a.k, i), 1, 'annotation', printf('P%07d', i),
                    json_object('annotationText', 'Miss Brooke', 'bookmole',
                                json_object('book', i, 'highlight', 'users/42/items/A' || i)), 0
               FROM n, (SELECT 'A' AS k UNION ALL SELECT 'B') AS a",
            "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 + ?2 - 1)
             INSERT INTO fongo_ids (collection, key, gid, local, image)
             SELECT 'books', '[' || i || ']', randomblob(16), i, x'' FROM n",
        ] {
            sqlx::query(sql)
                .bind(first)
                .bind(i64::try_from(works).unwrap())
                .execute(s.pool())
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO zotero_items (library, key, version, item_type, data, read_at)
             VALUES ('library', 'LATEWORK', 1, 'book', ?, 0)",
        )
        .bind(json!({"title": "Middlemarch", "bookmole": {"book": late}}).to_string())
        .execute(s.pool())
        .await
        .unwrap();
        let marked = || async {
            sqlx::query_scalar::<_, Option<i64>>(
                "SELECT json_extract(name, '$.unsynced') FROM zotero_libraries",
            )
            .fetch_one(s.pool())
            .await
            .unwrap()
        };

        println!("{works} works: made in {:?}", setup.elapsed());
        let began = std::time::Instant::now();
        let filled = s.fill_record_syncs().await.unwrap();
        let took = began.elapsed();
        assert_eq!(filled.iter().map(|f| f.0).sum::<usize>(), works);
        assert!(filled.iter().all(|f| f.0 <= FILL_CHUNK), "{filled:?}");
        let longest = filled.iter().map(|f| f.1).max().unwrap_or_default();
        println!(
            "{works} works: filled in {} transactions, the longest {longest:?}; {took:?} in all",
            filled.len()
        );
        let wrong: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM zotero_items z
              WHERE z.item_type <> 'annotation' AND z.key <> 'LATEWORK'
                AND json_extract(z.data, '$.bookmole.sync') IS NOT
                    (SELECT lower(hex(i.gid)) FROM fongo_ids i
                      WHERE i.collection = 'books'
                        AND i.local = json_extract(z.data, '$.bookmole.book'))",
        )
        .fetch_one(s.pool())
        .await
        .unwrap();
        assert_eq!(wrong, 0);
        // The records are read once, each book's id found by its index.
        let plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {FILLABLE_SQL}"))
            .fetch_all(s.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| r.try_get::<String, _>("detail").unwrap())
            .collect();
        assert_eq!(
            plan.iter()
                .filter(|d| d.starts_with("SCAN"))
                .collect::<Vec<_>>(),
            ["SCAN z"],
            "{plan:?}"
        );
        // The work on a book sync has not collected keeps its library marked, until it is gone.
        assert_eq!(marked().await, Some(1));
        sqlx::query("DELETE FROM zotero_items WHERE key = 'LATEWORK'")
            .execute(s.pool())
            .await
            .unwrap();
        assert!(s.fill_record_syncs().await.unwrap().is_empty());
        assert_eq!(marked().await, None);
        took
    }

    /// The first sync of a library of 10,000 works read whole gives their records their books'
    /// ids in sync a few thousand at a time, each transaction short.
    #[tokio::test]
    async fn records_are_given_their_books_ids_a_chunk_at_a_time() {
        fill_cost(10_000).await;
    }

    #[tokio::test]
    #[ignore = "a measurement; run in a release build"]
    async fn the_records_of_a_hundred_thousand_works_are_given_their_books_ids() {
        fill_cost(100_000).await;
    }

    #[tokio::test]
    async fn the_children_of_an_item_are_found_by_their_parent_not_the_whole_library() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {CHILDREN_SQL}"))
            .fetch_all(s.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| r.try_get::<String, _>("detail").unwrap())
            .collect();
        assert!(
            plan.iter()
                .any(|d| d.contains("idx_zotero_items_parent (library=? AND parent_key=?)")),
            "{plan:?}"
        );
    }
}
