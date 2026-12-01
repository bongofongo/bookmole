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
        sqlx::query("UPDATE book_removals SET since = ? WHERE book_id = ? AND since IS NULL")
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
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

    /// Brings `book_removals` in line with the books as they stand, with `now` as this device's
    /// time: a start the triggers left open is written, a removed book this device has no
    /// record of (one a merge brought in) starts now, and a record of a book in the library goes.
    pub async fn settle_removals(&self, now: i64) -> Result<()> {
        let mut tx = self.pool().begin().await?;
        sqlx::query(
            "INSERT OR IGNORE INTO book_removals (book_id, since, newer_work)
             SELECT id, NULL, 0 FROM books WHERE removed_at IS NOT NULL",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM book_removals
              WHERE book_id IN (SELECT id FROM books WHERE removed_at IS NULL)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE book_removals SET since = ? WHERE since IS NULL")
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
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
        sqlx::query("UPDATE books SET removed_at = NULL WHERE id = ? AND removed_at IS NOT NULL")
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
