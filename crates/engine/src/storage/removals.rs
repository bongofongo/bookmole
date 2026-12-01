//! Recently deleted: a removed book keeps its row, hidden from every listing, search and count,
//! until it is restored or removed for good. `books.removed_at` says it is removed and syncs;
//! `book_removals` holds what this device has seen of each removal and never syncs.

use sqlx::Row;

use super::Storage;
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
    /// The earliest this device expects the book to go for good: 30 days after the removal, or
    /// after the newer work that came since. Another device decides by its own clock, never
    /// sooner than 30 days after it learned of the removal, so this is a lower bound.
    pub goes_after: i64,
    /// Work on the book was written or arrived after it was removed.
    pub newer_work: bool,
}

/// When `since` (this device's start of the 30 days, `None` meaning now) and the removal's own
/// time put the book's end, by this device's best reckoning.
fn goes_after(removed_at: i64, since: Option<i64>, newer_work: bool, now: i64) -> i64 {
    let since = since.unwrap_or(now);
    let start = if newer_work {
        since
    } else {
        removed_at.min(since)
    };
    start.saturating_add(REMOVAL_WAIT_SECS)
}

fn row_to_removed(row: &sqlx::sqlite::SqliteRow, now: i64) -> Result<RemovedBook> {
    let removed_at: i64 = row.try_get("rm_removed_at")?;
    let since: Option<i64> = row.try_get("rm_since")?;
    let newer_work = row.try_get::<Option<i64>, _>("rm_newer_work")?.unwrap_or(0) != 0;
    Ok(RemovedBook {
        book: row_to_book(row)?,
        removed_at,
        goes_after: goes_after(removed_at, since, newer_work, now),
        newer_work,
    })
}

const REMOVED_SELECT: &str = "books.removed_at AS rm_removed_at, br.since AS rm_since, \
     br.newer_work AS rm_newer_work";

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
        let mut tx = self.pool().begin().await?;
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
        sqlx::query("UPDATE books SET removed_at = ? WHERE id = ?")
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        settle_in(&mut tx, now).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Brings a book back from Recently deleted. False when it was not there.
    pub async fn restore_book(&self, id: i64) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE books SET removed_at = NULL WHERE id = ? AND removed_at IS NOT NULL",
        )
        .bind(id)
        .execute(self.pool())
        .await?;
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
    pub(crate) async fn every_book(&self) -> Result<Vec<Book>> {
        let sql = format!("SELECT {BOOK_COLUMNS} {BOOK_FROM} ORDER BY books.id");
        let rows = sqlx::query(&sql).fetch_all(self.pool()).await?;
        rows.iter().map(row_to_book).collect()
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
        let mut tx = self.pool().begin().await?;
        settle_in(&mut tx, now).await?;
        tx.commit().await?;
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
    // A clock set back never moves a start, so an end, earlier.
    sqlx::query(
        "UPDATE book_removals SET since = max(coalesce(since, ?1), ?1), restart = 0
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
    let removed: Vec<i64> = sqlx::query_scalar("SELECT id FROM books WHERE removed_at IS NOT NULL")
        .fetch_all(&mut *conn)
        .await?;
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
    Ok(BeforeApply { removed, existing })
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
        // A book removed before this apply takes any new work; one removed by it, as the trigger
        // that recorded the removal judges, only work recorded after its removal.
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
    settle_in(&mut *conn, now).await?;
    newer_work_in(conn, &books, now).await
}

/// The first value of a row's key, as the capture triggers write keys: the row id of a minted
/// row.
fn first_key(key: &str) -> Option<i64> {
    serde_json::from_str::<Vec<serde_json::Value>>(key)
        .ok()?
        .first()?
        .as_i64()
}

/// Whether either of two books folded into one is out of Recently deleted. A fold keeps the
/// book in the library if either of the two was: the reader folds books to keep what they hold,
/// and nothing of a book they see is hidden by it.
pub(super) async fn either_shown(
    conn: &mut sqlx::SqliteConnection,
    a: i64,
    b: i64,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM books WHERE id IN (?, ?) AND removed_at IS NULL)",
    )
    .bind(a)
    .bind(b)
    .fetch_one(conn)
    .await?)
}

/// Brings the book that remains of a fold out of Recently deleted when [`either_shown`] said so.
pub(super) async fn shown_if(
    conn: &mut sqlx::SqliteConnection,
    book: i64,
    shown: bool,
) -> Result<()> {
    if shown {
        sqlx::query("UPDATE books SET removed_at = NULL WHERE id = ?")
            .bind(book)
            .execute(conn)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_is_counted_from_the_earlier_of_the_removal_and_its_arrival() {
        let day = 86_400;
        assert_eq!(
            goes_after(10 * day, Some(12 * day), false, 13 * day),
            40 * day
        );
        // A removal dated ahead of this device's clock does not move the end later than the
        // device's own count.
        assert_eq!(
            goes_after(400 * day, Some(12 * day), false, 13 * day),
            42 * day
        );
        // Newer work restarts the count from its arrival.
        assert_eq!(
            goes_after(10 * day, Some(20 * day), true, 21 * day),
            50 * day
        );
        assert_eq!(goes_after(10 * day, None, true, 21 * day), 51 * day);
    }
}
