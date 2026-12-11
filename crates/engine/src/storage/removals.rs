//! Recently deleted: a removed book keeps its row, hidden from every listing, search and count,
//! until it is restored or removed for good. `books.removed_at` says it is removed and syncs;
//! `book_removals` holds what this device has seen of each removal and never syncs.

use sqlx::Row;

use super::Storage;
use super::begin;
use super::books::{BOOK_COLUMNS, BOOK_FROM, row_to_book};
use crate::book::Book;
use crate::error::{EngineError, Result};

/// How long a removed book waits, counted on each device from when it learned of the removal.
pub const REMOVAL_WAIT_SECS: i64 = 30 * 86_400;

/// SQL: is this book in Recently deleted? `book_id` is an expression; NULL is no book, which is
/// not removed.
pub fn removed_sql(book_id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM books rm_b WHERE rm_b.id = {book_id} AND rm_b.removed_at IS NOT NULL)"
    )
}

/// SQL: does this book show? Every book but a removed one; NULL (no book) shows. A book's own id
/// column (`alias.id` over `books`) is read as its row's `removed_at`, which needs no lookup.
pub fn present_sql(book_id: &str) -> String {
    match book_id.strip_suffix(".id") {
        Some(alias @ ("books" | "b")) => format!("{alias}.removed_at IS NULL"),
        _ => format!("NOT {}", removed_sql(book_id)),
    }
}

/// A book in Recently deleted.
#[derive(Debug, Clone)]
pub struct RemovedBook {
    pub book: Book,
    /// When it was removed, by the clock of the device that removed it.
    pub removed_at: i64,
    /// When this device removes the book for good, by its own clock: 30 days after it learned of
    /// the removal, or of the newer work that came since, at the first removal after a sync that
    /// read the whole log. Another device counts by its own clock and may remove it sooner; that
    /// removal then reaches this device. A book the reader asked to remove now goes at the next
    /// removal, so this is now.
    pub goes_after: i64,
    /// Work on the book was written or arrived after it was removed.
    pub newer_work: bool,
    /// The ISBN a book of rescued work keeps without claiming it; restoring the book makes it
    /// its ISBN again.
    pub held_isbn: Option<String>,
    /// The reader asked on this device for the book to go for good now, and it waits for the
    /// next removal, which follows a sync that read the whole log; `goes_after` is then now.
    pub now_asked: bool,
    /// For a book holding work rescued from a book removed for good, that book's title.
    pub rescued_from: Option<String>,
}

/// This device's end of a book's 30 days: `since` (its start here, `None` meaning not yet
/// written, so now) plus the wait. The removal's own time is another device's clock and takes no
/// part, so a clock set wrong elsewhere cannot bring the end here sooner.
fn goes_after(since: Option<i64>, now: i64) -> i64 {
    since.unwrap_or(now).saturating_add(REMOVAL_WAIT_SECS)
}

/// SQL over `books` joined to `book_removals br`: the book is due to go for good at `?now`.
/// What [`RemovedBook::goes_after`] says, and what a removal acts on.
const DUE_SQL: &str = "books.removed_at IS NOT NULL AND br.book_id IS NOT NULL \
     AND (br.now_asked = 1 OR (br.since IS NOT NULL AND br.restart = 0 \
          AND br.since + ?1 <= ?2))";

fn row_to_removed(row: &sqlx::sqlite::SqliteRow, now: i64) -> Result<RemovedBook> {
    let removed_at: i64 = row.try_get("rm_removed_at")?;
    let since: Option<i64> = row.try_get("rm_since")?;
    let newer_work = row.try_get::<Option<i64>, _>("rm_newer_work")?.unwrap_or(0) != 0;
    let now_asked = row.try_get::<Option<i64>, _>("rm_now_asked")?.unwrap_or(0) != 0;
    Ok(RemovedBook {
        book: row_to_book(row)?,
        removed_at,
        goes_after: if now_asked {
            now
        } else {
            goes_after(since, now)
        },
        newer_work,
        held_isbn: row.try_get("rm_held_isbn")?,
        now_asked,
        rescued_from: row.try_get("rm_rescued_from")?,
    })
}

const REMOVED_SELECT: &str = "books.removed_at AS rm_removed_at, br.since AS rm_since, \
     br.newer_work AS rm_newer_work, br.now_asked AS rm_now_asked, \
     books.held_isbn AS rm_held_isbn, books.rescued_from AS rm_rescued_from";

/// A file of the content store whose book was removed for good. It stays on disk until the
/// reader removes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftBookFile {
    pub sha256: String,
    pub format: String,
    pub original_name: Option<String>,
    pub size: i64,
    /// The title of the book it belonged to.
    pub title: String,
    pub left_at: i64,
}

/// A book removed for good, as this device knew it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoneBook {
    pub title: String,
    pub authors: Vec<String>,
}

/// What a removal for good did, besides deleting the book.
#[derive(Debug, Clone)]
pub(crate) struct RemovedForGood {
    pub book: GoneBook,
    /// The book's cover file, which no other book uses: the caller removes it from disk.
    pub orphaned_cover: Option<String>,
}

/// A notice of what a removal for good did, kept until the reader dismisses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalNotice {
    pub id: i64,
    pub kind: RemovalNoticeKind,
    pub book: GoneBook,
    /// The new book of a [`RemovalNoticeKind::Moved`] notice, while it exists.
    pub book_id: Option<i64>,
    /// This device's clock for removals when it happened.
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalNoticeKind {
    /// This device removed the book for good.
    Removed,
    /// Another device removed for good a book this device showed in the library: a restore made
    /// here reached the server after the removal, or the removal had not reached this device.
    RemovedElsewhere,
    /// Work written here that the device removing the book never saw was moved to a new book in
    /// Recently deleted, marked as newer work.
    Moved,
}

impl RemovalNoticeKind {
    fn as_str(self) -> &'static str {
        match self {
            RemovalNoticeKind::Removed => "removed",
            RemovalNoticeKind::RemovedElsewhere => "removed_elsewhere",
            RemovalNoticeKind::Moved => "moved",
        }
    }

    fn parse(s: &str) -> Option<RemovalNoticeKind> {
        Some(match s {
            "removed" => RemovalNoticeKind::Removed,
            "removed_elsewhere" => RemovalNoticeKind::RemovedElsewhere,
            "moved" => RemovalNoticeKind::Moved,
            _ => return None,
        })
    }
}

pub(crate) async fn add_notice(
    conn: &mut sqlx::SqliteConnection,
    kind: RemovalNoticeKind,
    book: &GoneBook,
    book_id: Option<i64>,
    at: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO removal_notices (kind, title, authors, book_id, at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(kind.as_str())
    .bind(&book.title)
    .bind(serde_json::to_string(&book.authors)?)
    .bind(book_id)
    .bind(at)
    .execute(conn)
    .await?;
    Ok(())
}

/// The book's title and authors as stored, `None` for no such book.
pub(crate) async fn gone_book(
    conn: &mut sqlx::SqliteConnection,
    id: i64,
) -> Result<Option<GoneBook>> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT title, authors FROM books WHERE id = ?")
            .bind(id)
            .fetch_optional(conn)
            .await?;
    Ok(row.map(|(title, authors)| GoneBook {
        title,
        authors: serde_json::from_str(&authors).unwrap_or_default(),
    }))
}

/// Removes book `id` for good in the caller's transaction, after which no row of it is left but
/// what the reader keeps: its notes, with no book; its stored files, as files of no book, named
/// by no synced field, so that the server can let them go once every device has; the content
/// store's files, listed in `book_files_left`. Nothing is deleted from disk.
pub(crate) async fn remove_for_good_in(
    conn: &mut sqlx::SqliteConnection,
    id: i64,
    now: i64,
) -> Result<RemovedForGood> {
    let book = gone_book(&mut *conn, id)
        .await?
        .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))?;
    // First, so that another device has it no later than the book's deletion.
    if let Some(gid) = crate::sync::book_gid(&mut *conn, id).await? {
        sqlx::query("INSERT OR IGNORE INTO books_gone (book, at) VALUES (?, ?)")
            .bind(gid)
            .bind(now)
            .execute(&mut *conn)
            .await?;
    }
    let on_lists = super::lists::lists_of_book(&mut *conn, id).await?;
    sqlx::query("UPDATE notes SET book_id = NULL WHERE book_id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE store_files
            SET content = NULL, book_id = NULL,
                unreferenced_since = coalesce(unreferenced_since, ?2)
          WHERE book_id = ?1",
    )
    .bind(id)
    .bind(super::now_unix())
    .execute(&mut *conn)
    .await?;
    // Deleted before the book, so that another device reads each of these deletions no later
    // than the book's, and can tell work the remover saw from work it never did.
    for table in [
        "flashcards",
        "highlights",
        "reading_events",
        "readings",
        "copies",
        "book_list_entries",
    ] {
        sqlx::query(&format!("DELETE FROM {table} WHERE book_id = ?"))
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    let cover: Option<String> =
        sqlx::query_scalar("DELETE FROM books WHERE id = ? RETURNING cover_path")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    super::lists::compact_lists(&mut *conn, &on_lists).await?;
    let mut orphaned_cover = None;
    if let Some(path) = cover {
        let others: i64 = sqlx::query_scalar("SELECT count(*) FROM books WHERE cover_path = ?")
            .bind(&path)
            .fetch_one(&mut *conn)
            .await?;
        if others == 0 {
            orphaned_cover = Some(path);
        }
    }
    add_notice(&mut *conn, RemovalNoticeKind::Removed, &book, None, now).await?;
    if crate::sync::installed(&mut *conn).await? {
        sqlx::query("INSERT OR IGNORE INTO removal_purge (id) VALUES (1)")
            .execute(&mut *conn)
            .await?;
    }
    Ok(RemovedForGood {
        book,
        orphaned_cover,
    })
}

impl Storage {
    /// This device's time for removals, in unix seconds: the one clock every part of the rule
    /// reads.
    pub(crate) fn removal_now(&self) -> i64 {
        let now = super::now_unix();
        #[cfg(test)]
        let now = now + self.clock_ahead.load(std::sync::atomic::Ordering::Relaxed);
        now
    }

    /// Puts a book in Recently deleted as of `now`. False when it was there already, which
    /// changes nothing: the 30 days are not restarted by removing it again.
    pub async fn remove_book(&self, id: i64, now: i64) -> Result<bool> {
        let mut tx = begin::write(self.pool()).await?;
        let removed: Option<Option<i64>> =
            sqlx::query_scalar("SELECT removed_at FROM books WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        match removed {
            None => return Err(EngineError::NotFound(format!("book id {id}"))),
            Some(Some(_)) => return Ok(false),
            Some(None) => {}
        }
        knowing_folds(&mut tx, id, now).await?;
        settle_in(&mut tx, now).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Brings a book back from Recently deleted. False when it was not there.
    pub async fn restore_book(&self, id: i64) -> Result<bool> {
        let mut tx = begin::write(self.pool()).await?;
        let done = sqlx::query(
            "UPDATE books SET removed_at = NULL WHERE id = ? AND removed_at IS NOT NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        held_isbn_back(&mut tx, id).await?;
        tx.commit().await?;
        if done.rows_affected() == 0 && self.get_book(id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {id}")));
        }
        Ok(done.rows_affected() > 0)
    }

    /// Every book in Recently deleted, latest removal first.
    pub async fn removed_books(&self, now: i64) -> Result<Vec<RemovedBook>> {
        let sql = format!(
            "SELECT {BOOK_COLUMNS}, {REMOVED_SELECT} {BOOK_FROM}
               LEFT JOIN book_removals br ON br.book_id = books.id
              WHERE books.removed_at IS NOT NULL
              ORDER BY books.removed_at DESC, books.id DESC"
        );
        let rows = sqlx::query(&sql).fetch_all(self.pool()).await?;
        rows.iter().map(|r| row_to_removed(r, now)).collect()
    }

    /// The book as it stands in Recently deleted, or `None` when it is in the library.
    pub async fn book_removal(&self, id: i64, now: i64) -> Result<Option<RemovedBook>> {
        let sql = format!(
            "SELECT {BOOK_COLUMNS}, {REMOVED_SELECT} {BOOK_FROM}
               LEFT JOIN book_removals br ON br.book_id = books.id
              WHERE books.id = ? AND books.removed_at IS NOT NULL"
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(|r| row_to_removed(r, now)).transpose()
    }

    /// Every book, those in Recently deleted too, by id: what an import matches against.
    /// Every book's id, title and authors, those in Recently deleted too: what matching reads.
    pub(crate) async fn every_title(&self) -> Result<Vec<(i64, Option<String>, Vec<String>)>> {
        let rows: Vec<(i64, Option<String>, Option<String>)> =
            sqlx::query_as("SELECT id, title, authors FROM books ORDER BY id")
                .fetch_all(self.pool())
                .await?;
        Ok(rows
            .into_iter()
            .map(|(id, title, authors)| {
                let authors = authors
                    .and_then(|a| serde_json::from_str(&a).ok())
                    .unwrap_or_default();
                (id, title, authors)
            })
            .collect())
    }

    /// The rule for every pull from a reader's device (KOReader over USB, a sidecar, a wireless
    /// push, its statistics; a Kindle; Apple Books; Preview) that matched `book_id`: a book in
    /// Recently deleted stays there, what was new is kept under it, and when anything was
    /// (`added`) that is newer work and its 30 days start again at `now`. What to say of it is
    /// returned.
    pub(crate) async fn pulled_into(
        &self,
        book_id: i64,
        added: bool,
        dry_run: bool,
        now: i64,
    ) -> Result<Option<crate::diagnostic::Diagnostic>> {
        if !self.is_removed(book_id).await? {
            return Ok(None);
        }
        if added && !dry_run {
            self.newer_work_on(book_id, now).await?;
        }
        let title = self
            .get_book(book_id)
            .await?
            .map(|b| b.display_title().to_string())
            .unwrap_or_default();
        Ok(Some(
            crate::diagnostic::Diagnostic::book_in_recently_deleted(book_id, &title, added),
        ))
    }

    pub(crate) async fn removed_book_ids(&self) -> Result<std::collections::HashSet<i64>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM books WHERE removed_at IS NOT NULL")
                .fetch_all(self.pool())
                .await?
                .into_iter()
                .collect(),
        )
    }

    /// Whether the book is in Recently deleted. A book that does not exist is not.
    pub async fn is_removed(&self, id: i64) -> Result<bool> {
        Ok(
            sqlx::query_scalar::<_, bool>(&format!("SELECT {}", removed_sql("?1")))
                .bind(id)
                .fetch_one(self.pool())
                .await?,
        )
    }

    /// [`settle_in`] in a transaction of its own.
    pub async fn settle_removals(&self, now: i64) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        settle_in(&mut tx, now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Books due to go for good at `now` by this device's count, after id `after`, at most
    /// `limit`, by id.
    pub(crate) async fn due_removals(&self, now: i64, after: i64, limit: i64) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT books.id FROM books JOIN book_removals br ON br.book_id = books.id
              WHERE {DUE_SQL} AND books.id > ?4 ORDER BY books.id LIMIT ?3"
        ))
        .bind(REMOVAL_WAIT_SECS)
        .bind(now)
        .bind(limit)
        .bind(after)
        .fetch_all(self.pool())
        .await?)
    }

    /// Removes book `id` for good in a transaction of its own, if it is still due at `now`;
    /// `None` when it is not (restored, given newer work, or already gone).
    pub(crate) async fn remove_if_due(&self, id: i64, now: i64) -> Result<Option<RemovedForGood>> {
        let mut tx = begin::write(self.pool()).await?;
        // A write first, so the transaction holds the write lock from its first read.
        settle_in(&mut tx, now).await?;
        let due: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM books JOIN book_removals br ON br.book_id = books.id
                             WHERE books.id = ?3 AND {DUE_SQL})"
        ))
        .bind(REMOVAL_WAIT_SECS)
        .bind(now)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !due {
            tx.commit().await?;
            return Ok(None);
        }
        let removed = remove_for_good_in(&mut tx, id, now).await?;
        tx.commit().await?;
        Ok(Some(removed))
    }

    /// Asks for book `id`, in Recently deleted, to go for good at the next removal. False when it
    /// is not in Recently deleted.
    pub(crate) async fn ask_removal_now(&self, id: i64, now: i64) -> Result<bool> {
        let mut tx = begin::write(self.pool()).await?;
        settle_in(&mut tx, now).await?;
        let done = sqlx::query(
            "UPDATE book_removals SET now_asked = 1
              WHERE book_id = ? AND book_id IN (SELECT id FROM books WHERE removed_at IS NOT NULL)",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() > 0)
    }

    /// Notices of removals for good, oldest first.
    pub async fn removal_notices(&self) -> Result<Vec<RemovalNotice>> {
        self.removal_notices_after(0).await
    }

    pub(crate) async fn removal_notices_after(&self, after: i64) -> Result<Vec<RemovalNotice>> {
        let rows: Vec<(i64, String, String, String, Option<i64>, i64)> = sqlx::query_as(
            "SELECT id, kind, title, authors, book_id, at FROM removal_notices
              WHERE id > ? ORDER BY id",
        )
        .bind(after)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, kind, title, authors, book_id, at)| {
                Some(RemovalNotice {
                    id,
                    kind: RemovalNoticeKind::parse(&kind)?,
                    book: GoneBook {
                        title,
                        authors: serde_json::from_str(&authors).unwrap_or_default(),
                    },
                    book_id,
                    at,
                })
            })
            .collect())
    }

    pub(crate) async fn last_removal_notice(&self) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT coalesce(max(id), 0) FROM removal_notices")
                .fetch_one(self.pool())
                .await?,
        )
    }

    /// Forgets a notice. False when there was none of that id.
    pub async fn dismiss_removal_notice(&self, id: i64) -> Result<bool> {
        let done = sqlx::query("DELETE FROM removal_notices WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Files of the content store whose book was removed for good, still on disk, oldest first.
    pub async fn left_book_files(&self) -> Result<Vec<LeftBookFile>> {
        let rows: Vec<(String, String, Option<String>, i64, String, i64)> = sqlx::query_as(
            "SELECT sha256, format, original_name, size, title, left_at FROM book_files_left
              ORDER BY left_at, sha256",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(sha256, format, original_name, size, title, left_at)| LeftBookFile {
                    sha256,
                    format,
                    original_name,
                    size,
                    title,
                    left_at,
                },
            )
            .collect())
    }

    /// Whether a record of the book store that has a book names the same bytes as `file`, or
    /// the same place.
    pub(crate) async fn booked_file_shares(
        &self,
        file: &super::store_files::StoreFile,
    ) -> Result<bool> {
        let rel = file.place.as_ref().map(|p| p.rel_path.clone());
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM store_files f LEFT JOIN store_file_places p ON p.file_id = f.id
                 WHERE f.book_id IS NOT NULL AND f.id <> ?1
                   AND (f.sha256 = ?2 OR p.rel_path = ?3 OR p.pending_path = ?3))",
        )
        .bind(file.id)
        .bind(&file.sha256)
        .bind(rel)
        .fetch_one(self.pool())
        .await?)
    }

    pub(crate) async fn forget_left_book_file(&self, sha256: &str) -> Result<()> {
        sqlx::query("DELETE FROM book_files_left WHERE sha256 = ?")
            .bind(sha256)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub(crate) async fn purge_owed(&self) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM removal_purge)")
                .fetch_one(self.pool())
                .await?,
        )
    }

    pub(crate) async fn purge_done(&self) -> Result<()> {
        sqlx::query("DELETE FROM removal_purge")
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Work a reader's own device that had not heard of the removal brought to `book`, such as
    /// highlights pulled from an e-reader: it is newer work, and the 30 days start again now. A
    /// book in the library is left as it is.
    pub async fn newer_work_on(&self, book: i64, now: i64) -> Result<()> {
        newer_work_in(&mut *self.pool().acquire().await?, &[book], now).await
    }
}

/// Brings `book_removals` in line with the books as they stand, with `now` as this device's
/// time, in the caller's transaction: a start the triggers left open is written, a removed book
/// this device has no record of (one a merge brought in) starts now, and a record of a book in
/// the library goes. Called by every write that can change a removal, so a start is stored when
/// it happens and never slides with the clock.
pub(crate) async fn settle_in(conn: &mut sqlx::SqliteConnection, now: i64) -> Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO book_removals (book_id, since, newer_work)
         SELECT id, NULL, 0 FROM books WHERE removed_at IS NOT NULL",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "DELETE FROM book_removals
          WHERE NOT EXISTS (SELECT 1 FROM books
                             WHERE books.id = book_removals.book_id
                               AND books.removed_at IS NOT NULL)",
    )
    .execute(&mut *conn)
    .await?;
    // A clock set back never moves a start, so an end, earlier. A later removal ends an ask to
    // remove the book now: a sync shows only the latest removal, so a restore made elsewhere
    // between the two arrives as nothing more than this.
    sqlx::query(
        "UPDATE book_removals SET since = max(coalesce(since, ?1), ?1),
                now_asked = CASE restart WHEN 1 THEN 0 ELSE now_asked END, restart = 0
          WHERE since IS NULL OR restart = 1",
    )
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Marks newer work on those of `books` in Recently deleted and starts their 30 days at `now`.
pub(crate) async fn newer_work_in(
    conn: &mut sqlx::SqliteConnection,
    books: &[i64],
    now: i64,
) -> Result<()> {
    if books.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE book_removals SET since = max(coalesce(since, ?1), ?1), newer_work = 1
          WHERE book_id IN (SELECT value FROM json_each(?2))
            AND book_id IN (SELECT id FROM books WHERE removed_at IS NOT NULL)",
    )
    .bind(now)
    .bind(serde_json::to_string(books)?)
    .execute(conn)
    .await?;
    Ok(())
}

/// Collections whose rows are work on a book, with how to find the book from a row's key.
/// Collections whose rows are work on a book, keyed by a row id, each with how to read a row's
/// book and the time it was recorded, which the trigger that records a removal reads too.
const WORK: [(&str, &str); 6] = [
    (
        "highlights",
        "SELECT id, book_id, created_at FROM highlights",
    ),
    (
        "readings",
        "SELECT id, book_id, last_modified FROM readings",
    ),
    (
        "flashcards",
        "SELECT id, book_id, created_at FROM flashcards",
    ),
    ("copies", "SELECT id, book_id, updated_at FROM copies"),
    ("notes", "SELECT id, book_id, created_at FROM notes"),
    ("note_bodies", "SELECT id, book_id, created_at FROM notes"),
];

/// What an apply is judged against, read in its transaction before it: the books in Recently
/// deleted, and the passages and notes they already had, whose edits are not newer work.
#[derive(Debug, Default)]
pub(crate) struct BeforeApply {
    removed: Vec<i64>,
    tokens: std::collections::HashMap<i64, Option<String>>,
    existing: std::collections::HashSet<(&'static str, i64)>,
}

/// Rows of these collections are newer work only when new: an edit to a passage or a note
/// already there may come from a device that knew of the removal, which this one cannot tell.
const NEW_ONLY: [(&str, &str); 3] = [
    ("highlights", "SELECT id FROM highlights WHERE book_id = ?"),
    ("notes", "SELECT id FROM notes WHERE book_id = ?"),
    (
        "note_bodies",
        "SELECT note_id FROM note_bodies WHERE note_id IN (SELECT id FROM notes WHERE book_id = ?)",
    ),
];

pub(crate) async fn before_apply(conn: &mut sqlx::SqliteConnection) -> Result<BeforeApply> {
    let tokens: std::collections::HashMap<i64, Option<String>> =
        sqlx::query_as("SELECT id, removal_token FROM books WHERE removed_at IS NOT NULL")
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
    let mut removed: Vec<i64> = tokens.keys().copied().collect();
    removed.sort_unstable();
    let mut existing = std::collections::HashSet::new();
    for &book in &removed {
        for (collection, sql) in NEW_ONLY {
            let ids: Vec<i64> = sqlx::query_scalar(sql)
                .bind(book)
                .fetch_all(&mut *conn)
                .await?;
            existing.extend(ids.into_iter().map(|id| (collection, id)));
        }
    }
    Ok(BeforeApply {
        removed,
        tokens,
        existing,
    })
}

/// What another device sent: rows of work an apply wrote are newer work on their books if those
/// were in Recently deleted before it ([`before_apply`]), passages and notes only when new; work
/// arriving in the same apply as the removal is newer work when recorded after the removal, as
/// the trigger that records a removal judges work already there. Then [`settle_in`]. In the
/// apply's transaction.
pub(crate) async fn arrived_in(
    conn: &mut sqlx::SqliteConnection,
    touched: &[fongo_sync_sqlite::Touched],
    before: &BeforeApply,
    now: i64,
) -> Result<()> {
    let removed: std::collections::HashMap<i64, i64> =
        sqlx::query_as("SELECT id, removed_at FROM books WHERE removed_at IS NOT NULL")
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
    let mut books = Vec::new();
    if !removed.is_empty() {
        // A book removed before this apply takes any new work; one removed by it, or first known
        // here by it, as the trigger that recorded the removal judges, only work recorded after
        // its removal.
        let mut judge = |book: i64, at: Option<i64>| {
            let newer = before.removed.contains(&book)
                || matches!((removed.get(&book), at), (Some(r), Some(at)) if at > *r);
            if newer && !books.contains(&book) {
                books.push(book);
            }
        };
        for (collection, select) in WORK {
            let ids: Vec<i64> = touched
                .iter()
                .filter(|t| !t.deleted && t.collection == collection)
                .filter_map(|t| first_key(&t.key))
                .filter(|id| {
                    !(NEW_ONLY.iter().any(|(c, _)| *c == collection)
                        && before.existing.contains(&(collection, *id)))
                })
                .collect();
            if ids.is_empty() {
                continue;
            }
            let rows: Vec<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(&format!(
                "{select} WHERE id IN (SELECT value FROM json_each(?))"
            ))
            .bind(serde_json::to_string(&ids)?)
            .fetch_all(&mut *conn)
            .await?;
            for (_, book, at) in rows {
                if let Some(book) = book.filter(|b| removed.contains_key(b)) {
                    judge(book, at);
                }
            }
        }
        // A day read is keyed by its book, day and source.
        for t in touched
            .iter()
            .filter(|t| !t.deleted && t.collection == "reading_events")
        {
            let Ok(key) = serde_json::from_str::<(i64, String, String)>(&t.key) else {
                continue;
            };
            if !removed.contains_key(&key.0) {
                continue;
            }
            let at: Option<Option<i64>> = sqlx::query_scalar(
                "SELECT created_at FROM reading_events WHERE book_id = ? AND day = ? AND source = ?",
            )
            .bind(key.0)
            .bind(&key.1)
            .bind(&key.2)
            .fetch_optional(&mut *conn)
            .await?;
            judge(key.0, at.flatten());
        }
    }
    another_removal_in(&mut *conn, before).await?;
    settle_in(&mut *conn, now).await?;
    newer_work_in(conn, &books, now).await
}

/// A book in Recently deleted before an apply and after it, under another removal's token, was
/// removed again elsewhere: its 30 days begin again, as the trigger on `removed_at` has them
/// begin when the time moved. The token is read because two removals can carry one time.
async fn another_removal_in(conn: &mut sqlx::SqliteConnection, before: &BeforeApply) -> Result<()> {
    if before.tokens.is_empty() {
        return Ok(());
    }
    let now: Vec<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, removal_token FROM books WHERE removed_at IS NOT NULL")
            .fetch_all(&mut *conn)
            .await?;
    let again: Vec<i64> = now
        .into_iter()
        .filter(|(id, token)| before.tokens.get(id).is_some_and(|was| was != token))
        .map(|(id, _)| id)
        .collect();
    if again.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE book_removals SET restart = 1
          WHERE book_id IN (SELECT value FROM json_each(?))",
    )
    .bind(serde_json::to_string(&again)?)
    .execute(conn)
    .await?;
    Ok(())
}

/// The first value of a row's key, as the capture triggers write keys: the row id of a minted
/// row.
fn first_key(key: &str) -> Option<i64> {
    serde_json::from_str::<Vec<serde_json::Value>>(key)
        .ok()?
        .first()?
        .as_i64()
}

/// A rescued book's ISBN is its own again once it is out of Recently deleted, where no other
/// book has it. One already holding an ISBN of that kind keeps its own, and the held one goes.
async fn held_isbn_back(conn: &mut sqlx::SqliteConnection, id: i64) -> Result<()> {
    for (column, length) in [("isbn_13", 13), ("isbn_10", 10)] {
        sqlx::query(&format!(
            "UPDATE books SET {column} = held_isbn, held_isbn = NULL
              WHERE id = ?1 AND removed_at IS NULL AND {column} IS NULL
                AND length(held_isbn) = {length}
                AND NOT EXISTS (SELECT 1 FROM books o WHERE o.{column} = books.held_isbn)"
        ))
        .bind(id)
        .execute(&mut *conn)
        .await?;
        sqlx::query(&format!(
            "UPDATE books SET held_isbn = NULL
              WHERE id = ?1 AND removed_at IS NULL AND {column} IS NOT NULL
                AND length(held_isbn) = {length}"
        ))
        .bind(id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Removes book `id` as of `now` as a removal of its own (`removal_token`) that knows of every
/// fold the book holds here (`book_removal_knew`). What earlier removals knew goes: only the
/// current removal's knowledge is read.
async fn knowing_folds(conn: &mut sqlx::SqliteConnection, id: i64, now: i64) -> Result<()> {
    let token: String = sqlx::query_scalar("SELECT lower(hex(randomblob(8)))")
        .fetch_one(&mut *conn)
        .await?;
    // Sync sends rows in the order of their last writes and may cut between any two, and a
    // device judges a removed book by the token it holds when it catches up. So what this
    // removal knew goes before its token, and the knowledge of the removal it replaces, and any
    // fold not yet collected, after. A fold collected or sent before a knowing removal, while
    // another device holds a removal that did not know it, can still bring the book back there.
    sqlx::query(
        "INSERT OR IGNORE INTO book_removal_knew (book_id, removal_token, mark)
         SELECT book_id, ?, mark FROM book_folds WHERE book_id = ?",
    )
    .bind(&token)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE books SET removed_at = ?, removal_token = ? WHERE id = ?")
        .bind(now)
        .bind(&token)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    // Also drops what another device's removal knew whose token has not arrived; should that
    // token then win, it stands knowing nothing and the book is shown.
    sqlx::query("DELETE FROM book_removal_knew WHERE book_id = ? AND removal_token != ?")
        .bind(id)
        .bind(&token)
        .execute(&mut *conn)
        .await?;
    sqlx::query("UPDATE book_folds SET mark = mark WHERE book_id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Brings back each book in Recently deleted that holds a fold its removal did not know of: a
/// fold leaves the book in the library ([`show_folded`]), and a removal made without knowing of
/// it could not have meant to remove what it joined. With two removals crossing, the one whose
/// `removal_token` stands decides, and must have known every fold. The write is an ordinary
/// edit, so it reaches every device. Read from the rows alone, so a sync that failed before
/// getting here loses nothing.
pub(crate) async fn keep_folds_shown(conn: &mut sqlx::SqliteConnection) -> Result<usize> {
    let done = sqlx::query(
        "UPDATE books SET removed_at = NULL
          WHERE removed_at IS NOT NULL
            AND EXISTS (SELECT 1 FROM book_folds f
                         WHERE f.book_id = books.id
                           AND NOT EXISTS (SELECT 1 FROM book_removal_knew k
                                            WHERE k.book_id = books.id
                                              AND k.removal_token IS books.removal_token
                                              AND k.mark = f.mark))",
    )
    .execute(conn)
    .await?;
    Ok(done.rows_affected() as usize)
}

/// Ends a fold of two books into `book`: it is in the library, whether either book was or
/// neither, with a rescued book's ISBN its own again, and holds a fold of its own
/// (`book_folds`), so a removal not knowing of this fold is undone ([`keep_folds_shown`]). Only
/// a removal writes what a removal knew. Two books in Recently deleted folded into one come back
/// too: the rule would bring the book back at the next sync that read the whole log, and a
/// library that does not sync shows it the same.
pub(crate) async fn show_folded(conn: &mut sqlx::SqliteConnection, book: i64) -> Result<()> {
    sqlx::query("UPDATE books SET removed_at = NULL WHERE id = ? AND removed_at IS NOT NULL")
        .bind(book)
        .execute(&mut *conn)
        .await?;
    held_isbn_back(conn, book).await?;
    sqlx::query("INSERT INTO book_folds (book_id, mark) VALUES (?, lower(hex(randomblob(8))))")
        .bind(book)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A fold of `goes` into `stays` gives `stays` the folds `goes` holds and what its removals
/// knew, as sync does when the two become one record.
pub(crate) async fn repoint_folds(
    conn: &mut sqlx::SqliteConnection,
    goes: i64,
    stays: i64,
) -> Result<()> {
    for table in ["book_folds", "book_removal_knew"] {
        sqlx::query(&format!(
            "UPDATE OR IGNORE {table} SET book_id = ? WHERE book_id = ?"
        ))
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
        sqlx::query(&format!("DELETE FROM {table} WHERE book_id = ?"))
            .bind(goes)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_is_counted_from_when_this_device_learned_of_the_removal() {
        let day = 86_400;
        assert_eq!(goes_after(Some(12 * day), 13 * day), 42 * day);
        // Newer work restarts the count from its arrival, which `since` holds.
        assert_eq!(goes_after(Some(20 * day), 21 * day), 50 * day);
        assert_eq!(goes_after(None, 21 * day), 51 * day);
    }
}
