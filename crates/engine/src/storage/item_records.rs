//! A provider's record of one item written in one transaction: the book's columns with their
//! claims, its details, its identifiers, and the joins those identifiers make.

use sqlx::SqliteConnection;

use super::begin;
use super::same_items::{Joined, OnError, join};
use super::{Source, Storage, books, copies, identifiers, item_fields};
use crate::book::Book;
use crate::copies::NewCopy;
use crate::error::{EngineError, Result};

/// What a record writes.
pub(crate) struct RecordWrite<'a> {
    pub book: &'a Book,
    pub claims: &'a [(&'static str, Source)],
    /// Details by CSL variable name, written as `source`'s.
    pub fields: &'a [(String, String)],
    /// Identifiers as `(scheme, value)`, linked as `source`'s.
    pub identifiers: &'a [(String, String)],
    /// Identifiers the record names for another form of the work, linked as `related_source`'s.
    pub related: &'a [(String, String)],
    /// Identifiers linked as `source`'s that never find the book a record lands on: they name
    /// the item only on this device, and another device's item may carry the same.
    pub own: &'a [(String, String)],
    pub source: Source,
    pub related_source: &'a str,
    /// The kept Zotero work `(library, key)` to record as placed on the book written.
    pub zotero: Option<(&'a str, &'a str)>,
}

/// Most identifiers one record links.
const MOST_IDENTIFIERS: usize = 16;

/// Where a record went.
#[derive(Debug)]
pub(crate) struct RecordWritten {
    /// The book that holds the record now, after any join.
    pub book_id: i64,
    /// Whether the record made a new book.
    pub created: bool,
    pub joined: Joined,
    /// Details and identifiers left out because they are not ones the library can hold, as
    /// `field` or `scheme:value`.
    pub skipped: Vec<String>,
}

/// A live book holding one of `ids` by a provider's record of it, the lowest first. A book the
/// reader gave one is not taken here: [`crate::Engine::landing`] decides whether a record lands
/// on it.
async fn holder_of(conn: &mut SqliteConnection, ids: &[(String, String)]) -> Result<Option<i64>> {
    for (scheme, value) in ids {
        let held: Option<i64> = sqlx::query_scalar(&format!(
            "SELECT i.book_id FROM item_identifiers i JOIN books b ON b.id = i.book_id
              WHERE i.scheme = ? AND i.value = ? AND b.removed_at IS NULL AND {}
              ORDER BY i.book_id LIMIT 1",
            identifiers::by_provider_record_sql("i.source")
        ))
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

/// The live book a join left holding one of `ids`, by whatever source.
async fn survivor_of(conn: &mut SqliteConnection, ids: &[(String, String)]) -> Result<Option<i64>> {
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
        let held = books::isbn_holder_in(&mut *conn, isbn, None).await?;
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
        if let Some(value) = isbn.as_deref()
            && books::isbn_holder_in(&mut *conn, value, Some(id))
                .await?
                .is_some()
        {
            *isbn = None;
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
        let mut tx = begin::write(self.pool()).await?;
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
                let id = books::upsert_book_in(&mut tx, record.book, record.claims, None).await?;
                if !existed && let Some(first_copy) = first_copy {
                    copies::insert_copy(&mut tx, &first_copy(id)).await?;
                }
                (id, !existed)
            }
        };
        // A detail or an identifier the library cannot hold is left out, not the record: each
        // is refused before anything of it is written.
        let mut skipped = Vec::new();
        for (field, value) in record.fields {
            match item_fields::set_field_in(&mut tx, id, field, value, record.source).await {
                Ok(_) => {}
                Err(EngineError::InvalidInput(_)) => skipped.push(field.clone()),
                Err(e) => return Err(e),
            }
        }
        let links = record
            .identifiers
            .iter()
            .chain(record.own)
            .map(|i| (i, record.source.as_str()))
            .chain(record.related.iter().map(|i| (i, record.related_source)));
        for (n, ((scheme, value), source)) in links.enumerate() {
            if n >= MOST_IDENTIFIERS {
                skipped.push(format!("{scheme}:{value}"));
                continue;
            }
            match identifiers::link_in_as(&mut tx, id, scheme, value, source).await {
                Ok(_) => {}
                Err(EngineError::InvalidInput(_)) => skipped.push(format!("{scheme}:{value}")),
                Err(e) => return Err(e),
            }
        }
        let joined = join(&mut tx, Some(id), OnError::Stop).await?;
        let book_id = if joined.remains.contains(&id) || joined.remains.is_empty() {
            id
        } else {
            match survivor_of(&mut tx, record.identifiers).await? {
                Some(survivor) => survivor,
                // Joined by an ISBN alone.
                None => isbn_holder(&mut tx, record.book).await?.unwrap_or(id),
            }
        };
        if let Some((library, key)) = record.zotero {
            super::zotero::set_placed_in(&mut tx, library, key, book_id).await?;
        }
        tx.commit().await?;
        Ok(RecordWritten {
            book_id,
            created,
            joined,
            skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record of an ISBN two books hold, one form each, joins them where their titles agree,
    /// and names the book that remains, though the record has no other identifier to find it by.
    #[tokio::test]
    async fn a_record_joined_by_its_isbn_alone_names_the_book_that_remains() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let middlemarch = |isbn_10: Option<&str>| Book {
            title: Some("Middlemarch".into()),
            isbn_10: isbn_10.map(Into::into),
            ..Default::default()
        };
        s.upsert_book(&middlemarch(Some("0141439548")), None)
            .await
            .unwrap();
        let newer = s.upsert_book(&middlemarch(None), None).await.unwrap();
        sqlx::query("UPDATE books SET isbn_13 = '9780141439549' WHERE id = ?")
            .bind(newer)
            .execute(s.pool())
            .await
            .unwrap();
        let record = Book {
            isbn_13: Some("9780141439549".into()),
            publisher: Some("Penguin".into()),
            ..middlemarch(Some("0141439548"))
        };
        let written = s
            .write_item_record(
                RecordWrite {
                    book: &record,
                    claims: &[],
                    fields: &[],
                    identifiers: &[],
                    related: &[],
                    own: &[],
                    source: Source::OpenLibrary,
                    related_source: "",
                    zotero: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(written.joined.joined, 1);
        let books: Vec<i64> = sqlx::query_scalar("SELECT id FROM books")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(books, [written.book_id]);
    }
}
