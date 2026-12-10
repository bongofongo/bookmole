//! The book store's records: this library's home of files, the files it holds (`store_files`) and
//! where this device holds each (`store_file_places`). Paths here are relative to the store's
//! folder; `crate::book_store` turns them into files.

use fongo_sync_client::protocol::{ContentHash, FileRef};
use sqlx::Row;

use super::begin;
use super::{Storage, now_unix};
use crate::error::{EngineError, Result};
use crate::store_path;

/// Where a library's ebook files live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileHome {
    /// calibre holds them; Bookmole records where.
    #[default]
    Calibre,
    /// Bookmole's book store holds them.
    Bookmole,
}

impl FileHome {
    fn as_str(self) -> &'static str {
        match self {
            FileHome::Calibre => "calibre",
            FileHome::Bookmole => "bookmole",
        }
    }

    fn parse(s: &str) -> Result<FileHome> {
        match s {
            "calibre" => Ok(FileHome::Calibre),
            "bookmole" => Ok(FileHome::Bookmole),
            other => Err(EngineError::Other(format!("unknown file home {other:?}"))),
        }
    }
}

/// This library's choice on this device. Absent row reads as calibre with the default folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileHomeRow {
    pub home: FileHome,
    /// Absolute; `None` is the default folder beside the vault.
    pub root: Option<String>,
    /// When Bookmole became the home, so the one copy from calibre is owed.
    pub calibre_copy_owed_since: Option<i64>,
    pub calibre_copy_done_at: Option<i64>,
    /// The id the store's marker file must hold; `None` until a folder is first used.
    pub store_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreFile {
    pub id: i64,
    /// `None` once the book was removed; the file stays.
    pub book_id: Option<i64>,
    pub format: String,
    pub sha256: String,
    pub size: i64,
    pub original_name: Option<String>,
    pub added_at: i64,
    pub unreferenced_since: Option<i64>,
    /// The file's reference as sync names it; `None` for a file that is never sent.
    pub content: Option<Vec<u8>>,
    /// `None`: this device does not hold the file.
    pub place: Option<StorePlace>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePlace {
    pub rel_path: String,
    pub pending_path: Option<String>,
    pub copied_from: Option<String>,
    pub verified_at: Option<i64>,
    pub damaged_at: Option<i64>,
}

/// What a new `store_files` row says about a file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewStoreFile<'a> {
    pub book_id: i64,
    pub format: &'a str,
    pub sha256: &'a str,
    pub size: i64,
    pub original_name: Option<&'a str>,
}

/// A file arriving on this device: written at `rel_path` (under `.incoming/`), on its way to
/// `pending_path`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Arrival<'a> {
    pub rel_path: &'a str,
    pub pending_path: &'a str,
    pub copied_from: Option<&'a str>,
}

/// One file calibre holds, as its last scan recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibreFileRow {
    pub book_id: i64,
    pub uuid: String,
    pub format: String,
    pub path: String,
}

/// The reference sync names a file of this hash and size by, or `None` when the hash is not one
/// the engine writes (64 lowercase hex digits).
pub(crate) fn file_ref(sha256: &str, size: i64) -> Option<FileRef> {
    let size = u64::try_from(size).ok()?;
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let mut hash = [0u8; 32];
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&sha256[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(FileRef {
        hash: ContentHash(hash),
        size,
    })
}

/// `content` as a row of this hash and size holds it.
pub(crate) fn content_of(sha256: &str, size: i64) -> Option<Vec<u8>> {
    file_ref(sha256, size).map(|f| f.encode())
}

/// The hash as `store_files.sha256` writes it.
pub(crate) fn sha256_hex(hash: &ContentHash) -> String {
    hash.0.iter().map(|b| format!("{b:02x}")).collect()
}

const SELECT: &str = "SELECT f.id, f.book_id, f.format, f.sha256, f.size, f.original_name, \
     f.added_at, f.unreferenced_since, f.content, p.rel_path, p.pending_path, p.copied_from, \
     p.verified_at, p.damaged_at \
     FROM store_files f LEFT JOIN store_file_places p ON p.file_id = f.id";

impl Storage {
    pub async fn file_home(&self) -> Result<FileHomeRow> {
        let row = sqlx::query(
            "SELECT home, root, calibre_copy_owed_since, calibre_copy_done_at, store_id
               FROM file_home WHERE id = 1",
        )
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(FileHomeRow::default());
        };
        Ok(FileHomeRow {
            home: FileHome::parse(&row.try_get::<String, _>("home")?)?,
            root: row.try_get("root")?,
            calibre_copy_owed_since: row.try_get("calibre_copy_owed_since")?,
            calibre_copy_done_at: row.try_get("calibre_copy_done_at")?,
            store_id: row
                .try_get::<Option<String>, _>("store_id")?
                .filter(|id| crate::book_store::is_store_id(id)),
        })
    }

    /// Making Bookmole the home owes a copy from calibre unless one is already owed; calibre clears
    /// nothing. Returns the row as it now stands.
    pub(crate) async fn set_file_home(&self, home: FileHome) -> Result<FileHomeRow> {
        let now = now_unix();
        let mut tx = begin::write(self.pool()).await?;
        sqlx::query(
            "INSERT INTO file_home (id, home, updated_at) VALUES (1, 'calibre', ?)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let switching_in = home == FileHome::Bookmole;
        sqlx::query(
            "UPDATE file_home
                SET calibre_copy_owed_since = CASE WHEN ?1 AND home <> 'bookmole'
                                                   THEN ?2 ELSE calibre_copy_owed_since END,
                    calibre_copy_done_at    = CASE WHEN ?1 AND home <> 'bookmole'
                                                   THEN NULL ELSE calibre_copy_done_at END,
                    home = ?3, updated_at = ?2
              WHERE id = 1",
        )
        .bind(switching_in)
        .bind(now)
        .bind(home.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.file_home().await
    }

    pub(crate) async fn set_store_root(&self, root: Option<&str>) -> Result<()> {
        sqlx::query(
            "INSERT INTO file_home (id, home, root, updated_at) VALUES (1, 'calibre', ?1, ?2)
             ON CONFLICT (id) DO UPDATE SET root = ?1, updated_at = ?2",
        )
        .bind(root)
        .bind(now_unix())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub(crate) async fn set_store_id(&self, id: &str) -> Result<()> {
        if !crate::book_store::is_store_id(id) {
            return Err(EngineError::InvalidInput(format!(
                "{id:?} is not a store id"
            )));
        }
        sqlx::query(
            "INSERT INTO file_home (id, home, store_id, updated_at) VALUES (1, 'calibre', ?1, ?2)
             ON CONFLICT (id) DO UPDATE SET store_id = ?1, updated_at = ?2",
        )
        .bind(id)
        .bind(now_unix())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Forgets a file whose arrival was abandoned before it was confirmed.
    pub(crate) async fn delete_store_file(&self, file_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM store_files WHERE id = ?")
            .bind(file_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Records a file as at `rel_path` on this device, replacing any earlier place and its verify.
    pub(crate) async fn set_store_place(
        &self,
        file_id: i64,
        rel_path: &str,
        copied_from: Option<&str>,
    ) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        sqlx::query("DELETE FROM store_file_places WHERE file_id = ?")
            .bind(file_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO store_file_places (file_id, rel_path, path_key, folder_key, copied_from)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(file_id)
        .bind(rel_path)
        .bind(store_path::key(rel_path))
        .bind(store_path::folder_key(rel_path))
        .bind(copied_from)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn set_calibre_copy_done(&self, at: i64) -> Result<()> {
        sqlx::query("UPDATE file_home SET calibre_copy_done_at = ?, updated_at = ? WHERE id = 1")
            .bind(at)
            .bind(at)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub async fn store_file(&self, id: i64) -> Result<Option<StoreFile>> {
        let row = sqlx::query(&format!("{SELECT} WHERE f.id = ?"))
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(row_to_file).transpose()
    }

    pub async fn store_files_for_book(&self, book_id: i64) -> Result<Vec<StoreFile>> {
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE f.book_id = ? ORDER BY f.added_at, f.id"
        ))
        .bind(book_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    pub(crate) async fn store_file_for(
        &self,
        book_id: i64,
        sha256: &str,
    ) -> Result<Option<StoreFile>> {
        let row = sqlx::query(&format!("{SELECT} WHERE f.book_id = ? AND f.sha256 = ?"))
            .bind(book_id)
            .bind(sha256)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(row_to_file).transpose()
    }

    /// Oldest first.
    pub async fn unreferenced_store_files(&self) -> Result<Vec<StoreFile>> {
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE f.book_id IS NULL ORDER BY f.unreferenced_since, f.id"
        ))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    /// Every record of a file with these bytes, by id.
    pub(crate) async fn store_files_of(&self, file: &FileRef) -> Result<Vec<StoreFile>> {
        let size = i64::try_from(file.size)
            .map_err(|_| EngineError::InvalidInput("a file larger than any disk".into()))?;
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE f.sha256 = ? AND f.size = ? ORDER BY f.id"
        ))
        .bind(sha256_hex(&file.hash))
        .bind(size)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    /// The files sync names, one book's or every book's, in book then added order.
    pub(crate) async fn synced_store_files(&self, book_id: Option<i64>) -> Result<Vec<StoreFile>> {
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE f.content IS NOT NULL AND (?1 IS NULL OR f.book_id = ?1)
              ORDER BY f.book_id, f.added_at, f.id"
        ))
        .bind(book_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    /// Records that the reader asked for `file_id`'s file on this device; asking again keeps the
    /// first time.
    pub(crate) async fn ask_store_file(&self, file_id: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO store_file_asks (file_id, asked_at) VALUES (?, ?)
             ON CONFLICT (file_id) DO NOTHING",
        )
        .bind(file_id)
        .bind(now_unix())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub(crate) async fn clear_store_file_ask(&self, file_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM store_file_asks WHERE file_id = ?")
            .bind(file_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// The records asked for on this device, first asked first.
    pub(crate) async fn asked_store_files(&self) -> Result<Vec<StoreFile>> {
        let rows = sqlx::query(&format!(
            "{SELECT} JOIN store_file_asks a ON a.file_id = f.id ORDER BY a.asked_at, f.id"
        ))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    /// This device no longer holds the file only where its place is still the arrival at
    /// `rel_path` on its way to `pending`, which this caller recorded.
    pub(crate) async fn delete_store_arrival(
        &self,
        file_id: i64,
        rel_path: &str,
        pending: &str,
    ) -> Result<()> {
        sqlx::query(
            "DELETE FROM store_file_places
              WHERE file_id = ? AND rel_path = ? AND pending_path IS ?",
        )
        .bind(file_id)
        .bind(rel_path)
        .bind(pending)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Records a file arriving on this device for a record whose earlier place, if any, it
    /// replaces.
    pub(crate) async fn replace_store_place(
        &self,
        file_id: i64,
        arrival: &Arrival<'_>,
    ) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        sqlx::query("DELETE FROM store_file_places WHERE file_id = ?")
            .bind(file_id)
            .execute(&mut *tx)
            .await?;
        insert_place(&mut tx, file_id, arrival).await?;
        tx.commit().await?;
        Ok(())
    }

    /// This device no longer holds the file.
    pub(crate) async fn delete_store_place(&self, file_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM store_file_places WHERE file_id = ?")
            .bind(file_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Every file this device holds, by id.
    pub(crate) async fn placed_store_files(&self) -> Result<Vec<StoreFile>> {
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE p.file_id IS NOT NULL ORDER BY f.id"
        ))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    /// The files recorded, held here or not, by id: `limit` of them (every one when negative)
    /// from `offset`.
    pub(crate) async fn store_files_page(&self, limit: i64, offset: i64) -> Result<Vec<StoreFile>> {
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE {} ORDER BY f.id LIMIT ? OFFSET ?",
            super::present_sql("f.book_id")
        ))
        .bind(limit.max(-1))
        .bind(offset.max(0))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    pub(crate) async fn moving_store_files(&self) -> Result<Vec<StoreFile>> {
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE p.pending_path IS NOT NULL ORDER BY f.id"
        ))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    /// Whether a file of another book, or an unreferenced one, holds or is moving into a folder
    /// with this key.
    pub(crate) async fn store_folder_taken(&self, folder_key: &str, book_id: i64) -> Result<bool> {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM store_file_places p JOIN store_files f ON f.id = p.file_id
                             WHERE p.folder_key = ? AND f.book_id IS NOT ?)",
        )
        .bind(folder_key)
        .bind(book_id)
        .fetch_one(self.pool())
        .await?;
        if held {
            return Ok(true);
        }
        Ok(self.moving_store_files().await?.iter().any(|f| {
            f.book_id != Some(book_id)
                && f.place
                    .as_ref()
                    .and_then(|p| p.pending_path.as_deref())
                    .is_some_and(|p| store_path::folder_key(p) == folder_key)
        }))
    }

    /// Whether a file other than `except` is at, or moving to, a path with this key.
    pub(crate) async fn store_path_taken(
        &self,
        path_key: &str,
        except: Option<i64>,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM store_file_places
                             WHERE (path_key = ?1 OR pending_key = ?1) AND file_id IS NOT ?2)",
        )
        .bind(path_key)
        .bind(except)
        .fetch_one(self.pool())
        .await?)
    }

    pub(crate) async fn insert_store_file(
        &self,
        file: &NewStoreFile<'_>,
        arrival: &Arrival<'_>,
    ) -> Result<i64> {
        let mut tx = begin::write(self.pool()).await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO store_files
                (book_id, format, sha256, size, original_name, added_at, content)
             VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(file.book_id)
        .bind(file.format)
        .bind(file.sha256)
        .bind(file.size)
        .bind(file.original_name)
        .bind(now_unix())
        .bind(content_of(file.sha256, file.size))
        .fetch_one(&mut *tx)
        .await?;
        insert_place(&mut tx, id, arrival).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Records that `file_id` is moving to `pending`, without moving it.
    pub async fn set_store_pending(&self, file_id: i64, pending: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE store_file_places SET pending_path = ?, pending_key = ? WHERE file_id = ?",
        )
        .bind(pending)
        .bind(pending.map(store_path::key))
        .bind(file_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// The file is now at its pending path.
    pub(crate) async fn finish_store_move(&self, file_id: i64) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        let pending: Option<String> =
            sqlx::query_scalar("SELECT pending_path FROM store_file_places WHERE file_id = ?")
                .bind(file_id)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        if let Some(pending) = pending {
            sqlx::query(
                "UPDATE store_file_places
                    SET rel_path = ?, path_key = ?, folder_key = ?,
                        pending_path = NULL, pending_key = NULL
                  WHERE file_id = ?",
            )
            .bind(&pending)
            .bind(store_path::key(&pending))
            .bind(store_path::folder_key(&pending))
            .bind(file_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn set_store_verified(
        &self,
        file_id: i64,
        at: i64,
        damaged: bool,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE store_file_places SET verified_at = ?1,
                    damaged_at = CASE WHEN ?2 THEN COALESCE(damaged_at, ?1) ELSE NULL END
              WHERE file_id = ?3",
        )
        .bind(at)
        .bind(damaged)
        .bind(file_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Records the file a re-add left at `rel_path` when it stored the book's good copy beside it:
    /// a file of no book, so it is listed as unreferenced until the reader removes it.
    pub(crate) async fn record_left_behind(
        &self,
        format: &str,
        sha256: &str,
        size: i64,
        rel_path: &str,
    ) -> Result<i64> {
        let now = now_unix();
        let mut tx = begin::write(self.pool()).await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO store_files (book_id, format, sha256, size, added_at, unreferenced_since)
             VALUES (NULL, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(format)
        .bind(sha256)
        .bind(size)
        .bind(now)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO store_file_places (file_id, rel_path, path_key, folder_key)
             VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(rel_path)
        .bind(store_path::key(rel_path))
        .bind(store_path::folder_key(rel_path))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The file copied from this calibre path for this book, if this device holds one.
    pub(crate) async fn store_file_copied_from(
        &self,
        book_id: i64,
        path: &str,
    ) -> Result<Option<StoreFile>> {
        let row = sqlx::query(&format!(
            "{SELECT} WHERE p.copied_from = ? AND f.book_id = ? ORDER BY f.id LIMIT 1"
        ))
        .bind(path)
        .bind(book_id)
        .fetch_optional(self.pool())
        .await?;
        row.as_ref().map(row_to_file).transpose()
    }

    /// Every file a calibre scan recorded, with its book, in book then path order; and the calibre
    /// places with none recorded, as `(book_id, uuid)`.
    pub(crate) async fn calibre_files(&self) -> Result<(Vec<CalibreFileRow>, Vec<(i64, String)>)> {
        let rows = sqlx::query(
            "SELECT c.book_id, f.ref, f.format, f.path
               FROM copy_place_files f
               JOIN copy_places p ON p.kind = f.kind AND p.ref = f.ref
               JOIN copies c ON c.id = p.copy_id
              WHERE f.kind = 'calibre'
              ORDER BY c.book_id, f.path",
        )
        .fetch_all(self.pool())
        .await?;
        let files = rows
            .iter()
            .map(|r| {
                Ok(CalibreFileRow {
                    book_id: r.try_get("book_id")?,
                    uuid: r.try_get("ref")?,
                    format: r.try_get("format")?,
                    path: r.try_get("path")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let bare = sqlx::query(
            "SELECT c.book_id, p.ref
               FROM copy_places p JOIN copies c ON c.id = p.copy_id
              WHERE p.kind = 'calibre'
                AND NOT EXISTS (SELECT 1 FROM copy_place_files f
                                 WHERE f.kind = p.kind AND f.ref = p.ref)
              ORDER BY c.book_id, p.ref",
        )
        .fetch_all(self.pool())
        .await?
        .iter()
        .map(|r| Ok((r.try_get("book_id")?, r.try_get("ref")?)))
        .collect::<Result<Vec<_>>>()?;
        Ok((files, bare))
    }
}

async fn insert_place(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    file_id: i64,
    arrival: &Arrival<'_>,
) -> Result<()> {
    let Arrival {
        rel_path,
        pending_path,
        copied_from,
    } = *arrival;
    sqlx::query(
        "INSERT INTO store_file_places
            (file_id, rel_path, path_key, folder_key, pending_path, pending_key, copied_from)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(file_id)
    .bind(rel_path)
    .bind(store_path::key(rel_path))
    .bind(store_path::folder_key(rel_path))
    .bind(pending_path)
    .bind(store_path::key(pending_path))
    .bind(copied_from)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn row_to_file(row: &sqlx::sqlite::SqliteRow) -> Result<StoreFile> {
    let rel_path: Option<String> = row.try_get("rel_path")?;
    let place = match rel_path {
        Some(rel_path) => Some(StorePlace {
            rel_path,
            pending_path: row.try_get("pending_path")?,
            copied_from: row.try_get("copied_from")?,
            verified_at: row.try_get("verified_at")?,
            damaged_at: row.try_get("damaged_at")?,
        }),
        None => None,
    };
    Ok(StoreFile {
        id: row.try_get("id")?,
        book_id: row.try_get("book_id")?,
        format: row.try_get("format")?,
        sha256: row.try_get("sha256")?,
        size: row.try_get("size")?,
        original_name: row.try_get("original_name")?,
        added_at: row.try_get("added_at")?,
        unreferenced_since: row.try_get("unreferenced_since")?,
        content: row.try_get("content")?,
        place,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;

    async fn seeded() -> (Storage, i64) {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        (s, id)
    }

    #[tokio::test]
    async fn an_untouched_library_keeps_its_files_in_calibre_at_the_default_folder() {
        let (s, _) = seeded().await;
        assert_eq!(s.file_home().await.unwrap(), FileHomeRow::default());
        assert_eq!(FileHomeRow::default().home, FileHome::Calibre);
    }

    #[tokio::test]
    async fn making_bookmole_the_home_owes_one_copy_and_repeating_it_owes_no_other() {
        let (s, _) = seeded().await;
        let first = s.set_file_home(FileHome::Bookmole).await.unwrap();
        assert_eq!(first.home, FileHome::Bookmole);
        let owed = first.calibre_copy_owed_since.expect("a copy is owed");
        s.set_calibre_copy_done(owed + 5).await.unwrap();

        let again = s.set_file_home(FileHome::Bookmole).await.unwrap();
        assert_eq!(again.calibre_copy_owed_since, Some(owed));
        assert_eq!(again.calibre_copy_done_at, Some(owed + 5));

        let back = s.set_file_home(FileHome::Calibre).await.unwrap();
        assert_eq!(back.home, FileHome::Calibre);
        assert_eq!(back.calibre_copy_done_at, Some(owed + 5));
        let in_again = s.set_file_home(FileHome::Bookmole).await.unwrap();
        assert_eq!(in_again.calibre_copy_done_at, None, "a new copy is owed");
    }

    #[tokio::test]
    async fn the_root_is_kept_apart_from_the_home() {
        let (s, _) = seeded().await;
        s.set_store_root(Some("/Volumes/Books")).await.unwrap();
        let row = s.file_home().await.unwrap();
        assert_eq!(row.home, FileHome::Calibre);
        assert_eq!(row.root.as_deref(), Some("/Volumes/Books"));
        s.set_store_root(None).await.unwrap();
        assert_eq!(s.file_home().await.unwrap().root, None);
    }

    #[tokio::test]
    async fn removing_a_book_leaves_its_file_recorded_as_unreferenced() {
        let (s, book) = seeded().await;
        let id = s
            .insert_store_file(
                &NewStoreFile {
                    book_id: book,
                    format: "epub",
                    sha256: "aa11",
                    size: 3,
                    original_name: None,
                },
                &Arrival {
                    rel_path: ".incoming/x",
                    pending_path: "A/B/B.epub",
                    copied_from: None,
                },
            )
            .await
            .unwrap();
        s.delete_book(book).await.unwrap();
        let file = s.store_file(id).await.unwrap().expect("the record stays");
        assert_eq!(file.book_id, None);
        assert!(file.unreferenced_since.is_some());
        assert!(file.place.is_some(), "and so does this device's place");
        assert_eq!(s.unreferenced_store_files().await.unwrap(), vec![file]);
    }

    #[tokio::test]
    async fn a_folder_another_book_holds_is_taken_whatever_its_case() {
        let (s, book) = seeded().await;
        let other = book + 1000;
        s.insert_store_file(
            &NewStoreFile {
                book_id: book,
                format: "epub",
                sha256: "aa11",
                size: 3,
                original_name: None,
            },
            &Arrival {
                rel_path: "George Eliot/Middlemarch/Middlemarch.epub",
                pending_path: "George Eliot/Middlemarch/Middlemarch.epub",
                copied_from: None,
            },
        )
        .await
        .unwrap();
        let k = store_path::key("george eliot/MIDDLEMARCH");
        assert!(!s.store_folder_taken(&k, book).await.unwrap());
        assert!(s.store_folder_taken(&k, other).await.unwrap());
        assert!(
            s.store_path_taken(
                &store_path::key("GEORGE ELIOT/middlemarch/middlemarch.EPUB"),
                None
            )
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn a_move_records_both_paths_until_it_is_finished() {
        let (s, book) = seeded().await;
        let id = s
            .insert_store_file(
                &NewStoreFile {
                    book_id: book,
                    format: "epub",
                    sha256: "aa11",
                    size: 3,
                    original_name: None,
                },
                &Arrival {
                    rel_path: ".incoming/x",
                    pending_path: "A/B/B.epub",
                    copied_from: None,
                },
            )
            .await
            .unwrap();
        let place = s.store_file(id).await.unwrap().unwrap().place.unwrap();
        assert_eq!(place.rel_path, ".incoming/x");
        assert_eq!(place.pending_path.as_deref(), Some("A/B/B.epub"));
        assert!(
            s.store_path_taken(&store_path::key("a/b/b.epub"), None)
                .await
                .unwrap()
        );

        s.finish_store_move(id).await.unwrap();
        let place = s.store_file(id).await.unwrap().unwrap().place.unwrap();
        assert_eq!(place.rel_path, "A/B/B.epub");
        assert_eq!(place.pending_path, None);
        s.finish_store_move(id).await.unwrap();
        assert_eq!(
            s.store_file(id)
                .await
                .unwrap()
                .unwrap()
                .place
                .unwrap()
                .rel_path,
            "A/B/B.epub"
        );
    }
}
