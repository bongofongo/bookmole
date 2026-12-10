//! What this device last read from the Zotero beside it (`zotero_libraries`, `zotero_items`).
//! Never synced: another device has its own Zotero or none.
//!
//! What the bridge keeps in the columns 0051 made:
//! - `zotero_items.version`: the item's version as Zotero gave it, once the item is done with
//!   (its work placed, its highlight written); [`UNFINISHED`] while it is kept and not yet done
//!   with, because the read that took it stopped first or the Zotero read is another now. Such an
//!   item is fetched and placed again at the next read.
//! - `zotero_items.data`: the fields the bridge reads, as Zotero gave them; and under `bookmole`,
//!   for a work, the book this device placed it on ([`ZoteroPlaced`]).
//! - `zotero_libraries.name`: as JSON, the Zotero the kept versions are of: its
//!   `Zotero-Server-ID` (Zotero 10 and later) and the zotero.org library it is signed in to.
//!   `version`: the library's version at the last read that took in every change. `read_at`:
//!   Zotero's time of its newest edit as a read began; every edit before it was taken in once a
//!   read completes.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::{Row, SqliteConnection};

use super::{Storage, now_unix};
use crate::error::Result;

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
            }
        }))
    }

    pub(crate) async fn set_zotero_source(
        &self,
        library: &str,
        source: &ZoteroSource,
    ) -> Result<()> {
        let name = serde_json::json!({"server": source.server, "library": source.library});
        sqlx::query(
            "INSERT INTO zotero_libraries (library, name, version, read_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (library) DO UPDATE SET name = ?2, version = ?3, read_at = ?4",
        )
        .bind(library)
        .bind(name.to_string())
        .bind(source.version)
        .bind(source.since)
        .execute(self.pool())
        .await?;
        Ok(())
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
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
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
            let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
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
        Ok(sqlx::query_scalar(
            "SELECT key FROM zotero_items
              WHERE library = ? AND parent_key = ? AND item_type = ? ORDER BY key LIMIT ?",
        )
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
        Ok(sqlx::query_scalar(&format!(
            "SELECT i.book_id FROM item_identifiers i
              WHERE i.scheme = 'zotero' AND i.value = ?1
              ORDER BY NOT {}, i.book_id LIMIT ?2",
            super::present_sql("i.book_id")
        ))
        .bind(value)
        .bind(limit_of(limit))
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

    /// The highlights of origin Zotero with `origin_id`, on any book.
    pub(crate) async fn zotero_highlights(&self, origin_id: &str) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM highlights WHERE origin = 'zotero' AND origin_id = ? ORDER BY id",
        )
        .bind(origin_id)
        .fetch_all(self.pool())
        .await?)
    }
}
