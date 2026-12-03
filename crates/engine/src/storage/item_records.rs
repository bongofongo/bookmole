//! A provider's record of one item written in one transaction: the book's columns with their
//! claims, its details, its identifiers, and the joins those identifiers make.

use sqlx::SqliteConnection;

use super::same_items::{Joined, OnError, join};
use super::{Source, Storage, books, copies, identifiers, item_fields};
use crate::book::Book;
use crate::copies::NewCopy;
use crate::error::Result;

/// What a record writes.
pub(crate) struct RecordWrite<'a> {
    pub book: &'a Book,
    pub claims: &'a [(&'static str, Source)],
    /// Details by CSL variable name, written as `source`'s.
    pub fields: &'a [(String, String)],
    /// Identifiers as `(scheme, value)`, linked as `source`'s.
    pub identifiers: &'a [(String, String)],
    pub source: Source,
}

/// Where a record went.
#[derive(Debug)]
pub(crate) struct RecordWritten {
    /// The book that holds the record now, after any join.
    pub book_id: i64,
    /// Whether the record made a new book.
    pub created: bool,
    pub joined: Joined,
}

/// A live book holding one of `ids`, the lowest first.
async fn holder_of(conn: &mut SqliteConnection, ids: &[(String, String)]) -> Result<Option<i64>> {
    for (scheme, value) in ids {
        let held: Option<i64> = sqlx::query_scalar(
            "SELECT i.book_id FROM item_identifiers i JOIN books b ON b.id = i.book_id
              WHERE i.scheme = ? AND i.value = ? AND b.removed_at IS NULL
              ORDER BY i.book_id LIMIT 1",
        )
        .bind(scheme)
        .bind(value)
        .fetch_optional(&mut *conn)
        .await?;
        if held.is_some() {
            return Ok(held);
        }
    }
    Ok(None)
}

/// The book holding an ISBN of `book`, in the library or not.
async fn isbn_holder(conn: &mut SqliteConnection, book: &Book) -> Result<Option<i64>> {
    for isbn in [&book.isbn_13, &book.isbn_10].into_iter().flatten() {
        let held: Option<i64> =
            sqlx::query_scalar("SELECT id FROM books WHERE isbn_10 = ?1 OR isbn_13 = ?1")
                .bind(isbn)
                .fetch_optional(&mut *conn)
                .await?;
        if held.is_some() {
            return Ok(held);
        }
    }
    Ok(None)
}

/// `book` without the ISBNs a book other than `id` holds: the two stay two, as books carrying
/// different ISBNs do, rather than the write failing on the second book's key.
async fn without_others_isbns(conn: &mut SqliteConnection, id: i64, book: &Book) -> Result<Book> {
    let mut book = book.clone();
    for isbn in [&mut book.isbn_13, &mut book.isbn_10] {
        if let Some(value) = isbn.as_deref() {
            let other: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM books WHERE (isbn_10 = ?1 OR isbn_13 = ?1) AND id != ?2",
            )
            .bind(value)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
            if other.is_some() {
                *isbn = None;
            }
        }
    }
    Ok(book)
}

impl Storage {
    /// Writes `record` onto the book `onto`, else onto the book in the library holding one of its
    /// identifiers, else the book holding one of its ISBNs; failing all three, makes a book of it
    /// with `first_copy`'s copy when one is given. A value the user gave is never overwritten.
    /// Then joins the book with any other holding one of its identifiers. One transaction: an
    /// error leaves nothing written.
    pub(crate) async fn write_item_record(
        &self,
        record: RecordWrite<'_>,
        onto: Option<i64>,
        first_copy: Option<fn(i64) -> NewCopy>,
    ) -> Result<RecordWritten> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let target = match onto {
            Some(id) => Some(id),
            None => holder_of(&mut tx, record.identifiers).await?,
        };
        let (id, created) = match target {
            Some(id) => {
                let book = without_others_isbns(&mut tx, id, record.book).await?;
                books::enrich_in(&mut tx, id, &book, record.claims).await?;
                (id, false)
            }
            None => {
                let existed = isbn_holder(&mut tx, record.book).await?.is_some();
                let id = books::upsert_book_in(&mut tx, record.book, record.claims).await?;
                if !existed && let Some(first_copy) = first_copy {
                    copies::insert_copy(&mut tx, &first_copy(id)).await?;
                }
                (id, !existed)
            }
        };
        for (field, value) in record.fields {
            item_fields::set_field_in(&mut tx, id, field, value, record.source).await?;
        }
        for (scheme, value) in record.identifiers {
            identifiers::link_in(&mut tx, id, scheme, value, record.source).await?;
        }
        let joined = join(&mut tx, Some(id), OnError::Stop).await?;
        let book_id = if joined.remains.contains(&id) || joined.remains.is_empty() {
            id
        } else {
            holder_of(&mut tx, record.identifiers).await?.unwrap_or(id)
        };
        tx.commit().await?;
        Ok(RecordWritten {
            book_id,
            created,
            joined,
        })
    }
}
