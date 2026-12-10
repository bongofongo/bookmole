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

/// Item types that hang under another item and are no work of their own.
pub(crate) const CHILD_TYPES: [&str; 3] = ["note", "attachment", "annotation"];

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
    /// The library version last read whole; `None` before the first whole read.
    pub(crate) async fn zotero_version(&self, library: &str) -> Result<Option<i64>> {
        Ok(
            sqlx::query_scalar("SELECT version FROM zotero_libraries WHERE library = ?")
                .bind(library)
                .fetch_optional(self.pool())
                .await?,
        )
    }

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

    /// Keeps `row` unless a later version of the item is already kept.
    pub(crate) async fn put_zotero_item(&self, library: &str, row: &ZoteroRow) -> Result<()> {
        sqlx::query(
            "INSERT INTO zotero_items (library, key, version, item_type, parent_key, data, read_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (library, key) DO UPDATE SET
                 version = ?3, item_type = ?4, parent_key = ?5, data = ?6, read_at = ?7
             WHERE excluded.version >= zotero_items.version",
        )
        .bind(library)
        .bind(&row.key)
        .bind(row.version)
        .bind(&row.item_type)
        .bind(&row.parent_key)
        .bind(&row.data)
        .bind(now_unix())
        .execute(self.pool())
        .await?;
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

    /// The key and type of each item kept under `parent`, at most `limit`, by key.
    pub(crate) async fn zotero_children(
        &self,
        library: &str,
        parent: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT key, item_type FROM zotero_items
              WHERE library = ? AND parent_key = ? ORDER BY key LIMIT ?",
        )
        .bind(library)
        .bind(parent)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool())
        .await?)
    }

    /// The keys of works kept from Zotero that no live book holds by their `zotero` identifier,
    /// at most `limit`, in order: what an earlier read could not place.
    pub(crate) async fn zotero_unplaced(&self, library: &str, limit: usize) -> Result<Vec<String>> {
        let children: Vec<String> = CHILD_TYPES.iter().map(|t| format!("'{t}'")).collect();
        Ok(sqlx::query_scalar(&format!(
            "SELECT z.key FROM zotero_items z
              WHERE z.library = ?1 AND z.parent_key IS NULL AND z.item_type NOT IN ({})
                AND NOT EXISTS (
                    SELECT 1 FROM item_identifiers i
                     WHERE i.scheme = 'zotero' AND i.value = ?1 || '/items/' || z.key
                       AND {})
              ORDER BY z.key LIMIT ?2",
            children.join(", "),
            super::present_sql("i.book_id")
        ))
        .bind(library)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool())
        .await?)
    }

    /// The live book holding the `zotero` identifier `value`, by whatever source, lowest first.
    pub(crate) async fn book_holding_zotero(&self, value: &str) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT i.book_id FROM item_identifiers i
              WHERE i.scheme = 'zotero' AND i.value = ? AND {}
              ORDER BY i.book_id LIMIT 1",
            super::present_sql("i.book_id")
        ))
        .bind(value)
        .fetch_optional(self.pool())
        .await?)
    }
}
