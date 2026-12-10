//! What this device last read from the Zotero beside it (`zotero_libraries`, `zotero_items`).
//! Never synced: another device has its own Zotero or none.

use sqlx::Row;

use super::{Storage, now_unix};
use crate::error::Result;

/// One Zotero item as last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoteroRow {
    pub key: String,
    pub version: i64,
    pub item_type: String,
    pub parent_key: Option<String>,
    /// The item's `data` object as Zotero gave it, as JSON.
    pub data: String,
}

/// Keeps a row unless a later version of the item is already kept.
const PUT_ITEM: &str = "INSERT INTO zotero_items
        (library, key, version, item_type, parent_key, data, read_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
     ON CONFLICT (library, key) DO UPDATE SET
         version = ?3, item_type = ?4, parent_key = ?5, data = ?6, read_at = ?7
     WHERE excluded.version >= zotero_items.version";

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

/// SQL: Zotero has the kept item `z` in its trash.
const TRASHED_SQL: &str = "COALESCE(json_extract(z.data, '$.deleted') IN (1, 'true'), 0)";

/// SQL: the `zotero` identifier row `i` names the item `z.key` of the reader's own library, by
/// either name: the one with no number, or the one in `?S` (`users/<id>`, or NULL for none).
const HOLDS_SQL: &str = "i.value IN ('library/items/' || z.key, ?S || '/items/' || z.key)";

fn row_of(r: &sqlx::sqlite::SqliteRow) -> Result<ZoteroRow> {
    Ok(ZoteroRow {
        key: r.try_get("key")?,
        version: r.try_get("version")?,
        item_type: r.try_get("item_type")?,
        parent_key: r.try_get("parent_key")?,
        data: r.try_get("data")?,
    })
}

impl Storage {
    pub(crate) async fn set_zotero_version(&self, library: &str, version: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO zotero_libraries (library, version, read_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (library) DO UPDATE SET version = ?2, read_at = ?3",
        )
        .bind(library)
        .bind(version)
        .bind(now_unix())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Keeps each of `rows`, in one transaction, unless a later version of it is already kept.
    pub(crate) async fn put_zotero_items(&self, library: &str, rows: &[ZoteroRow]) -> Result<()> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let now = now_unix();
        for row in rows {
            sqlx::query(PUT_ITEM)
                .bind(library)
                .bind(&row.key)
                .bind(row.version)
                .bind(&row.item_type)
                .bind(&row.parent_key)
                .bind(&row.data)
                .bind(now)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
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
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool())
        .await?)
    }

    /// Every item kept of `library` with the version it was kept at, at most `limit`.
    pub(crate) async fn zotero_versions(
        &self,
        library: &str,
        limit: usize,
    ) -> Result<std::collections::HashMap<String, i64>> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT key, version FROM zotero_items WHERE library = ? ORDER BY key LIMIT ?",
        )
        .bind(library)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Forgets the items `keys` of `library`: Zotero no longer has them.
    pub(crate) async fn forget_zotero_items(&self, library: &str, keys: &[String]) -> Result<()> {
        for chunk in keys.chunks(500) {
            sqlx::query(
                "DELETE FROM zotero_items
                  WHERE library = ?1 AND key IN (SELECT value FROM json_each(?2))",
            )
            .bind(library)
            .bind(serde_json::to_string(chunk)?)
            .execute(self.pool())
            .await?;
        }
        Ok(())
    }

    /// The keys of works kept from Zotero that no book holds by a `zotero` identifier of its
    /// key, at most `limit`, in order: what an earlier read could not place. A work is an item
    /// of its own that is not a note, attachment or annotation, or an attachment of its own
    /// that annotations hang under. One Zotero put in its trash is no work to place. A book in
    /// Recently deleted holds what it held.
    pub(crate) async fn zotero_unplaced(
        &self,
        library: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT z.key FROM zotero_items z
              WHERE z.library = ?1 AND {WORK_SQL} AND NOT {TRASHED_SQL}
                AND NOT EXISTS (
                    SELECT 1 FROM item_identifiers i
                     WHERE i.scheme = 'zotero' AND {holds})
              ORDER BY z.key LIMIT ?2",
            holds = HOLDS_SQL.replace("?S", "?3")
        ))
        .bind(library)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .bind(scope)
        .fetch_all(self.pool())
        .await?)
    }

    /// The keys of works kept from Zotero that a book holds by the name of `library` that names
    /// no number (`library/items/<KEY>`) and not also by `scope`'s, at most `limit`: works read
    /// before this Zotero was signed in to zotero.org. Another device's book holding `scope`'s
    /// name does not count: this device's must take it to join that one.
    pub(crate) async fn zotero_unscoped(
        &self,
        library: &str,
        scope: &str,
        limit: usize,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT z.key FROM zotero_items z
              WHERE z.library = ?1 AND {WORK_SQL}
                AND EXISTS (
                    SELECT 1 FROM item_identifiers i
                     WHERE i.scheme = 'zotero' AND i.value = 'library/items/' || z.key
                       AND NOT EXISTS (
                           SELECT 1 FROM item_identifiers j
                            WHERE j.book_id = i.book_id AND j.scheme = 'zotero'
                              AND j.value = ?2 || '/items/' || z.key))
              ORDER BY z.key LIMIT ?3"
        ))
        .bind(library)
        .bind(scope)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool())
        .await?)
    }

    /// How many annotations kept from Zotero, of a kind a highlight holds and not in its trash,
    /// hang under a work no book holds, or under an attachment not kept.
    pub(crate) async fn zotero_waiting(&self, library: &str, scope: Option<&str>) -> Result<usize> {
        let n: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM zotero_items a
               LEFT JOIN zotero_items z
                 ON z.library = a.library AND z.key = a.parent_key
              WHERE a.library = ?1 AND a.item_type = 'annotation'
                AND json_extract(a.data, '$.annotationType')
                    IN ('highlight', 'underline', 'note', 'text')
                AND NOT {trashed}
                AND (z.key IS NULL OR NOT EXISTS (
                    SELECT 1 FROM item_identifiers i
                     WHERE i.scheme = 'zotero'
                       AND {holds}))",
            trashed = TRASHED_SQL.replace("z.", "a."),
            holds = HOLDS_SQL
                .replace("z.key", "COALESCE(z.parent_key, z.key)")
                .replace("?S", "?2")
        ))
        .bind(library)
        .bind(scope)
        .fetch_one(self.pool())
        .await?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// The book holding a `zotero` identifier of the item `key` of the reader's own library, by
    /// the name with no number or the one in `scope`, in the library or in Recently deleted: a
    /// live one before one removed, then one holding the name with no number, so a work read
    /// before this Zotero was signed in gains the other name on its own book, which then joins
    /// the book another device made of it.
    pub(crate) async fn book_holding_zotero_key(
        &self,
        key: &str,
        scope: Option<&str>,
    ) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT i.book_id FROM item_identifiers i
              WHERE i.scheme = 'zotero' AND {}
              ORDER BY NOT {}, i.value <> 'library/items/' || ?1, i.book_id LIMIT 1",
            HOLDS_SQL.replace("z.key", "?1").replace("?S", "?2"),
            super::present_sql("i.book_id")
        ))
        .bind(key)
        .bind(scope)
        .fetch_optional(self.pool())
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
