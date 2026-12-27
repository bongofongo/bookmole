//! What this device knows of notes' files in its vault: what it last wrote or read in, which
//! notes another device changed since, and the files left for the reader. None of it syncs.

use sqlx::{Row, SqliteConnection};

use super::{Storage, now_unix};
use crate::error::Result;

/// What this device last wrote to, or read in full from, the file at `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoteFileRecord {
    pub path: String,
    /// `None` once the note it was written for is gone.
    pub note_id: Option<i64>,
    pub title: String,
    /// `None` when the file there is not one this device wrote or read in.
    pub file_sha256: Option<String>,
    pub body_sha256: String,
}

/// What a file the reader is to look at is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteFileNoticeKind {
    /// The reader's edit was kept, and another device's text written beside it.
    Conflict,
    /// The note moved on another device; its old file held the reader's edit and was left.
    LeftAfterMove,
    /// The note was deleted on another device; its file was left.
    LeftAfterDelete,
}

impl NoteFileNoticeKind {
    fn as_str(self) -> &'static str {
        match self {
            NoteFileNoticeKind::Conflict => "conflict",
            NoteFileNoticeKind::LeftAfterMove => "moved",
            NoteFileNoticeKind::LeftAfterDelete => "deleted",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "conflict" => Some(NoteFileNoticeKind::Conflict),
            "moved" => Some(NoteFileNoticeKind::LeftAfterMove),
            "deleted" => Some(NoteFileNoticeKind::LeftAfterDelete),
            _ => None,
        }
    }
}

/// A file in the vault that sync did not write over or remove, so the reader decides what
/// becomes of it. Paths are relative to the vault, joined with `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteFileNotice {
    pub id: i64,
    pub kind: NoteFileNoticeKind,
    /// `None` for a note that is gone.
    pub note_id: Option<i64>,
    /// The note's title when the file was left or kept.
    pub title: String,
    /// The file kept or left.
    pub file: String,
    /// [`NoteFileNoticeKind::Conflict`]: the other device's text, beside `file`.
    pub copy: Option<String>,
    /// [`NoteFileNoticeKind::LeftAfterMove`]: where the note's file is now.
    pub moved_to: Option<String>,
    /// Unix seconds.
    pub at: i64,
}

impl NoteFileNotice {
    /// The file whose disappearance settles the notice.
    pub(crate) fn settled_by(&self) -> &str {
        match self.kind {
            NoteFileNoticeKind::Conflict => self.copy.as_deref().unwrap_or(&self.file),
            _ => &self.file,
        }
    }
}

/// A note's row and body as its file is written from them.
#[derive(Debug, Clone)]
pub(crate) struct NoteToWrite {
    pub id: i64,
    pub file_path: String,
    pub title: String,
    pub kind: String,
    pub book_id: Option<i64>,
    pub reading_id: Option<i64>,
    pub highlight_id: Option<i64>,
    pub page: Option<i64>,
    pub location: Option<String>,
    pub created_at: i64,
    /// `None` while the body has not arrived.
    pub body: Option<String>,
}

fn record_of(r: &sqlx::sqlite::SqliteRow) -> Result<NoteFileRecord> {
    Ok(NoteFileRecord {
        path: r.try_get("path")?,
        note_id: r.try_get("note_id")?,
        title: r.try_get("title")?,
        file_sha256: r.try_get("file_sha256")?,
        body_sha256: r.try_get("body_sha256")?,
    })
}

fn notice_of(r: &sqlx::sqlite::SqliteRow) -> Result<Option<NoteFileNotice>> {
    let kind: String = r.try_get("kind")?;
    let Some(kind) = NoteFileNoticeKind::parse(&kind) else {
        return Ok(None);
    };
    Ok(Some(NoteFileNotice {
        id: r.try_get("id")?,
        kind,
        note_id: r.try_get("note_id")?,
        title: r.try_get("title")?,
        file: r.try_get("path")?,
        copy: r.try_get("copy_path")?,
        moved_to: r.try_get("moved_to")?,
        at: r.try_get("at")?,
    }))
}

const RECORD: &str = "SELECT path, note_id, title, file_sha256, body_sha256 FROM note_files";
const NOTICE: &str =
    "SELECT id, kind, note_id, title, path, copy_path, moved_to, at FROM note_file_notices";

/// A note row an apply deleted, as it stood before: id, path and title.
pub(crate) type GoneNote = (i64, String, String);

/// Marks notes another device changed, or brought in, as due for their files, and lets go of
/// the files of notes it deleted. A deleted note's file is no other note's, even one that
/// arrived at its path or under its id in the same apply: its record loses its note, and a
/// path with no record gets one, so the file left there is reported. Called in the
/// transaction that applied the change.
pub(super) async fn note_rows_arrived(
    conn: &mut SqliteConnection,
    present: &[i64],
    gone: &[GoneNote],
) -> Result<()> {
    for (id, path, title) in gone {
        sqlx::query("UPDATE note_files SET note_id = NULL WHERE note_id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO note_files (path, note_id, title, file_sha256, body_sha256, at)
             VALUES (?1, NULL, ?2, NULL, '', ?3)",
        )
        .bind(path)
        .bind(title)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        for sql in [
            "DELETE FROM note_files_due WHERE note_id = ?",
            "DELETE FROM note_files_looked WHERE note_id = ?",
        ] {
            sqlx::query(sql).bind(id).execute(&mut *conn).await?;
        }
    }
    for &id in present {
        sqlx::query("INSERT OR IGNORE INTO note_files_due (note_id) VALUES (?)")
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Marks notes whose body another device's edit won over one made here, in the transaction
/// that applied it: their files are kept whatever their hash.
pub(crate) async fn note_bodies_contested(
    conn: &mut SqliteConnection,
    notes: &[i64],
) -> Result<()> {
    for &id in notes {
        sqlx::query(
            "INSERT INTO note_files_due (note_id, contested) VALUES (?, 1)
             ON CONFLICT(note_id) DO UPDATE SET contested = 1",
        )
        .bind(id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// A file as last looked at: its size and modification time in nanoseconds, or nothing there.
pub(crate) type Looked = Option<(i64, Option<i64>)>;

impl Storage {
    /// Records that the file at `path` holds, for `note_id`, bytes hashing to `file_sha256` and
    /// a body hashing to `body_sha256`.
    pub(crate) async fn record_note_file(
        &self,
        path: &str,
        note_id: i64,
        title: &str,
        file_sha256: Option<&str>,
        body_sha256: &str,
    ) -> Result<()> {
        let mut conn = self.pool().acquire().await?;
        record_note_file_in(&mut conn, path, note_id, title, file_sha256, body_sha256).await
    }

    /// Records that note `note_id`'s file at `path` was looked at and left as it was.
    pub(crate) async fn note_file_looked(
        &self,
        note_id: i64,
        path: &str,
        seen: Looked,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO note_files_looked (note_id, path, size, modified) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(note_id) DO UPDATE SET path = excluded.path, size = excluded.size,
                 modified = excluded.modified",
        )
        .bind(note_id)
        .bind(path)
        .bind(seen.map(|(size, _)| size))
        .bind(seen.and_then(|(_, modified)| modified))
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Notes looked at before, not due, and still at the path they were looked at under, with
    /// what was seen: those to look at again only if their file changed.
    pub(crate) async fn looked_notes(&self) -> Result<Vec<(i64, String, Looked)>> {
        let rows: Vec<(i64, String, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT l.note_id, l.path, l.size, l.modified
               FROM note_files_looked l JOIN notes n ON n.id = l.note_id AND n.file_path = l.path
              WHERE l.note_id NOT IN (SELECT note_id FROM note_files_due)
              ORDER BY l.note_id",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, path, size, modified)| (id, path, size.map(|s| (s, modified))))
            .collect())
    }

    pub(crate) async fn forget_note_file(&self, path: &str) -> Result<()> {
        sqlx::query("DELETE FROM note_files WHERE path = ?")
            .bind(path)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// What was recorded for the file at `path` while it was `note_id`'s.
    pub(crate) async fn note_file_record(
        &self,
        path: &str,
        note_id: i64,
    ) -> Result<Option<NoteFileRecord>> {
        sqlx::query(&format!("{RECORD} WHERE path = ? AND note_id = ?"))
            .bind(path)
            .bind(note_id)
            .fetch_optional(self.pool())
            .await?
            .as_ref()
            .map(record_of)
            .transpose()
    }

    /// The files recorded for `note_id` at a path other than `path`: where it was before a move.
    pub(crate) async fn note_files_elsewhere(
        &self,
        note_id: i64,
        path: &str,
    ) -> Result<Vec<NoteFileRecord>> {
        let rows = sqlx::query(&format!(
            "{RECORD} WHERE note_id = ? AND path <> ? ORDER BY path"
        ))
        .bind(note_id)
        .bind(path)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(record_of).collect()
    }

    /// Files recorded for notes that are gone.
    pub(crate) async fn orphaned_note_files(&self) -> Result<Vec<NoteFileRecord>> {
        let rows = sqlx::query(&format!(
            "{RECORD} WHERE note_id IS NULL
                         OR NOT EXISTS (SELECT 1 FROM notes n WHERE n.id = note_files.note_id)
              ORDER BY path"
        ))
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(record_of).collect()
    }

    /// The notes whose files to look at: those due, those with a record elsewhere, and those
    /// with no record at their path that were not looked at under that path before.
    pub(crate) async fn notes_to_write(&self) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT n.id FROM notes n
              WHERE n.id IN (SELECT note_id FROM note_files_due)
                 OR (NOT EXISTS (SELECT 1 FROM note_files f
                                  WHERE f.path = n.file_path AND f.note_id = n.id)
                     AND NOT EXISTS (SELECT 1 FROM note_files_looked l
                                      WHERE l.note_id = n.id AND l.path = n.file_path))
                 OR EXISTS (SELECT 1 FROM note_files f
                             WHERE f.note_id = n.id AND f.path <> n.file_path)
              ORDER BY n.id",
        )
        .fetch_all(self.pool())
        .await?)
    }

    /// `Some(contested)` when the note is due.
    pub(crate) async fn note_file_due(&self, note_id: i64) -> Result<Option<bool>> {
        let found: Option<i64> =
            sqlx::query_scalar("SELECT contested FROM note_files_due WHERE note_id = ?")
                .bind(note_id)
                .fetch_optional(self.pool())
                .await?;
        Ok(found.map(|c| c != 0))
    }

    pub(crate) async fn note_file_done(&self, note_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM note_files_due WHERE note_id = ?")
            .bind(note_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Due marks of notes that are gone, which nothing else clears.
    pub(crate) async fn forget_gone_due(&self) -> Result<()> {
        sqlx::query(
            "DELETE FROM note_files_due
              WHERE NOT EXISTS (SELECT 1 FROM notes n WHERE n.id = note_files_due.note_id)",
        )
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub(crate) async fn note_to_write(&self, note_id: i64) -> Result<Option<NoteToWrite>> {
        let row = sqlx::query(
            "SELECT n.id, n.file_path, n.title, n.kind, n.book_id, n.reading_id, n.highlight_id,
                    n.page, n.location, n.created_at, b.body
               FROM notes n LEFT JOIN note_bodies b ON b.note_id = n.id
              WHERE n.id = ?",
        )
        .bind(note_id)
        .fetch_optional(self.pool())
        .await?;
        row.map(|r| {
            Ok(NoteToWrite {
                id: r.try_get("id")?,
                file_path: r.try_get("file_path")?,
                title: r.try_get("title")?,
                kind: r.try_get("kind")?,
                book_id: r.try_get("book_id")?,
                reading_id: r.try_get("reading_id")?,
                highlight_id: r.try_get("highlight_id")?,
                page: r.try_get("page")?,
                location: r.try_get("location")?,
                created_at: r.try_get("created_at")?,
                body: r.try_get("body")?,
            })
        })
        .transpose()
    }

    /// Records or renews a notice, keyed by its kind and the file it is about.
    pub(crate) async fn put_note_file_notice(
        &self,
        kind: NoteFileNoticeKind,
        note_id: Option<i64>,
        title: &str,
        file: &str,
        copy: Option<(&str, &str)>,
        moved_to: Option<&str>,
    ) -> Result<NoteFileNotice> {
        let row = sqlx::query(
            "INSERT INTO note_file_notices
                    (kind, note_id, title, path, copy_path, copy_sha256, moved_to, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(kind, path) DO UPDATE SET note_id = excluded.note_id,
                 title = excluded.title, copy_path = excluded.copy_path,
                 copy_sha256 = excluded.copy_sha256, moved_to = excluded.moved_to,
                 at = excluded.at
             RETURNING id, kind, note_id, title, path, copy_path, moved_to, at",
        )
        .bind(kind.as_str())
        .bind(note_id)
        .bind(title)
        .bind(file)
        .bind(copy.map(|(p, _)| p))
        .bind(copy.map(|(_, h)| h))
        .bind(moved_to)
        .bind(now_unix())
        .fetch_one(self.pool())
        .await?;
        notice_of(&row)?.ok_or_else(|| crate::error::EngineError::Other("notice kind".into()))
    }

    /// The conflict copy written beside `file`, and the hash of its bytes as written.
    pub(crate) async fn conflict_copy_of(&self, file: &str) -> Result<Option<(String, String)>> {
        let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT copy_path, copy_sha256 FROM note_file_notices
              WHERE kind = 'conflict' AND path = ?",
        )
        .bind(file)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.and_then(|(p, h)| Some((p?, h?))))
    }

    pub(crate) async fn note_file_notices(&self) -> Result<Vec<NoteFileNotice>> {
        let rows = sqlx::query(&format!("{NOTICE} ORDER BY at, id"))
            .fetch_all(self.pool())
            .await?;
        Ok(rows
            .iter()
            .map(notice_of)
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect())
    }

    /// Drops the notice that `file` was left by a deleted note: a live note has it now.
    pub(crate) async fn forget_left_after_delete(&self, file: &str) -> Result<()> {
        sqlx::query("DELETE FROM note_file_notices WHERE kind = ? AND path = ?")
            .bind(NoteFileNoticeKind::LeftAfterDelete.as_str())
            .bind(file)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub(crate) async fn forget_note_file_notice(&self, id: i64) -> Result<bool> {
        let done = sqlx::query("DELETE FROM note_file_notices WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The notes with no record at their path whose file may already be this device's own:
    /// id, path, title and the indexed body. Those looked at under that path are left out.
    pub(crate) async fn unrecorded_note_files(&self) -> Result<Vec<(i64, String, String, String)>> {
        Ok(sqlx::query_as(
            "SELECT n.id, n.file_path, n.title, b.body
               FROM notes n JOIN note_bodies b ON b.note_id = n.id
              WHERE NOT EXISTS (SELECT 1 FROM note_files f WHERE f.path = n.file_path)
                AND NOT EXISTS (SELECT 1 FROM note_files_looked l
                                 WHERE l.note_id = n.id AND l.path = n.file_path)
              ORDER BY n.id",
        )
        .fetch_all(self.pool())
        .await?)
    }
}

/// [`Storage::record_note_file`] on a connection the caller holds, as inside its transaction.
pub(crate) async fn record_note_file_in(
    conn: &mut SqliteConnection,
    path: &str,
    note_id: i64,
    title: &str,
    file_sha256: Option<&str>,
    body_sha256: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO note_files (path, note_id, title, file_sha256, body_sha256, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(path) DO UPDATE SET note_id = excluded.note_id,
             title = excluded.title, file_sha256 = excluded.file_sha256,
             body_sha256 = excluded.body_sha256, at = excluded.at",
    )
    .bind(path)
    .bind(note_id)
    .bind(title)
    .bind(file_sha256)
    .bind(body_sha256)
    .bind(now_unix())
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM note_files_looked WHERE note_id = ?")
        .bind(note_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
