//! Identifiers of items other than their ISBNs (`item_identifiers`), each stored as its scheme
//! normalises it (`crate::identifiers`).

use sqlx::{Row, SqliteConnection};

use super::{Source, Storage, now_unix};
use crate::error::{EngineError, Result};
use crate::identifiers;

/// One identifier of an item, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemIdentifier {
    pub scheme: String,
    pub value: String,
    /// Who said the item has it. Text, since a newer build may write a source this one does not
    /// name.
    pub source: String,
    /// Unix seconds.
    pub created_at: i64,
}

/// A joining identifier held by more than one live book: the books, ascending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shared {
    pub scheme: String,
    pub value: String,
    pub books: Vec<i64>,
}

/// The JSON array of the schemes whose identifiers join, bound where a query names them.
fn joining_json() -> String {
    serde_json::to_string(&identifiers::joining().collect::<Vec<_>>()).unwrap_or_default()
}

impl Storage {
    /// Gives book `book_id` the identifier `value` of `scheme`, normalised, and every identifier it
    /// implies (an arXiv DOI its arXiv id). Linking one the book has already changes nothing.
    /// Returns what the book now holds of these, as stored.
    pub async fn link_item_identifier(
        &self,
        book_id: i64,
        scheme: &str,
        value: &str,
        source: Source,
    ) -> Result<Vec<(&'static str, String)>> {
        let mut tx = self.pool().begin().await?;
        let linked = link_in(&mut tx, book_id, scheme, value, source).await?;
        tx.commit().await?;
        Ok(linked)
    }

    pub async fn item_identifiers(&self, book_id: i64) -> Result<Vec<ItemIdentifier>> {
        let rows = sqlx::query(
            "SELECT scheme, value, source, created_at FROM item_identifiers
              WHERE book_id = ? ORDER BY scheme, value",
        )
        .bind(book_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| {
                Ok(ItemIdentifier {
                    scheme: r.try_get("scheme")?,
                    value: r.try_get("value")?,
                    source: r.try_get("source")?,
                    created_at: r.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Takes the identifier from the book; whether it had it. The identifiers it implies stay.
    pub async fn unlink_item_identifier(
        &self,
        book_id: i64,
        scheme: &str,
        value: &str,
    ) -> Result<bool> {
        let Some(value) = identifiers::normalise(scheme, value) else {
            return Ok(false);
        };
        let done = sqlx::query(
            "DELETE FROM item_identifiers WHERE book_id = ? AND scheme = ? AND value = ?",
        )
        .bind(book_id)
        .bind(scheme)
        .bind(value)
        .execute(self.pool())
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The books in the library, not in Recently deleted, that hold the identifier, ascending.
    pub async fn books_for_identifier(&self, scheme: &str, value: &str) -> Result<Vec<i64>> {
        let Some(value) = identifiers::normalise(scheme, value) else {
            return Ok(Vec::new());
        };
        Ok(sqlx::query_scalar(&format!(
            "SELECT i.book_id FROM item_identifiers i
              WHERE i.scheme = ? AND i.value = ? AND {}
              ORDER BY i.book_id",
            super::present_sql("i.book_id")
        ))
        .bind(scheme)
        .bind(value)
        .fetch_all(self.pool())
        .await?)
    }
}

impl Storage {
    /// In a library that does not sync, folds together ([`Storage::merge_books`]) the books in
    /// the library sharing a joining identifier with `book_id`, each into the one a fold keeps,
    /// except books carrying ISBNs of different books. What each fold did.
    pub(crate) async fn join_same_items_here(
        &self,
        book_id: i64,
        most: usize,
    ) -> Result<Vec<super::MergeReport>> {
        let mut conn = self.pool().acquire().await?;
        let groups = shared(&mut conn, Some(book_id), most).await?;
        drop(conn);
        let mut reports = Vec::new();
        for group in groups {
            let mut keep: Option<i64> = None;
            for other in group.books {
                // Released before each fold: an in-memory library has one connection.
                let mut conn = self.pool().acquire().await?;
                if !live_in(&mut conn, other).await? {
                    continue;
                }
                let Some(dst) = keep else {
                    keep = Some(other);
                    continue;
                };
                let (dst, src) = super::survivor(&mut conn, "books", dst, other).await?;
                if !live_in(&mut conn, dst).await? || isbns_differ(&mut conn, dst, src).await? {
                    continue;
                }
                drop(conn);
                let report = self.merge_books(src, dst).await?;
                keep = Some(report.remains);
                reports.push(report);
            }
        }
        Ok(reports)
    }
}

async fn live_in(conn: &mut SqliteConnection, id: i64) -> Result<bool> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT 1 FROM books WHERE id = ? AND removed_at IS NULL")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
            .is_some(),
    )
}

pub(super) async fn link_in(
    conn: &mut SqliteConnection,
    book_id: i64,
    scheme: &str,
    value: &str,
    source: Source,
) -> Result<Vec<(&'static str, String)>> {
    let Some(found) = identifiers::scheme(scheme) else {
        return Err(EngineError::InvalidInput(format!(
            "no identifier scheme is named {scheme:?}"
        )));
    };
    let Some(normal) = (found.normalise)(value) else {
        return Err(EngineError::InvalidInput(format!(
            "not an identifier of the scheme {scheme}"
        )));
    };
    let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM books WHERE id = ?")
        .bind(book_id)
        .fetch_optional(&mut *conn)
        .await?;
    if exists.is_none() {
        return Err(EngineError::NotFound(format!("book id {book_id}")));
    }
    let mut all = vec![(found.name, normal.clone())];
    all.extend(identifiers::implied(found.name, &normal));
    let now = now_unix();
    for (scheme, value) in &all {
        sqlx::query(
            "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (book_id, scheme, value) DO NOTHING",
        )
        .bind(book_id)
        .bind(scheme)
        .bind(value)
        .bind(source.as_str())
        .bind(now)
        .execute(&mut *conn)
        .await?;
    }
    Ok(all)
}

/// Joining identifiers held by more than one live book, at most `limit` of them, in order of
/// scheme and value. With `only`, just the identifiers that book holds.
pub(crate) async fn shared(
    conn: &mut SqliteConnection,
    only: Option<i64>,
    limit: usize,
) -> Result<Vec<Shared>> {
    let mine = if only.is_some() {
        "AND (i.scheme, i.value) IN (SELECT scheme, value FROM item_identifiers WHERE book_id = ?2)"
    } else {
        "AND ?2 IS NULL"
    };
    let rows: Vec<(String, String, String)> = sqlx::query_as(&format!(
        "SELECT scheme, value, json_group_array(book_id) FROM (
            SELECT i.scheme, i.value, i.book_id FROM item_identifiers i
              JOIN books b ON b.id = i.book_id
             WHERE b.removed_at IS NULL
               AND i.scheme IN (SELECT value FROM json_each(?1)) {mine}
             ORDER BY i.scheme, i.value, i.book_id)
          GROUP BY scheme, value HAVING count(*) > 1
          ORDER BY scheme, value LIMIT ?3"
    ))
    .bind(joining_json())
    .bind(only)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|(scheme, value, books)| {
            let mut books: Vec<i64> = serde_json::from_str(&books)?;
            books.sort_unstable();
            Ok(Shared {
                scheme,
                value,
                books,
            })
        })
        .collect()
}

/// Whether two books each carry an ISBN and the ISBNs name different books: an ISBN-10 and the
/// ISBN-13 of the same book are not different.
pub(crate) async fn isbns_differ(conn: &mut SqliteConnection, a: i64, b: i64) -> Result<bool> {
    let isbns = |id: i64| {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT isbn_10, isbn_13 FROM books WHERE id = ?",
        )
        .bind(id)
    };
    let (Some(a), Some(b)) = (
        isbns(a).fetch_optional(&mut *conn).await?,
        isbns(b).fetch_optional(&mut *conn).await?,
    ) else {
        return Ok(false);
    };
    let canonical = |(i10, i13): &(Option<String>, Option<String>)| {
        i13.clone()
            .or_else(|| i10.as_deref().and_then(crate::isbn10_to_13))
    };
    let differ_on =
        |x: &Option<String>, y: &Option<String>| matches!((x, y), (Some(x), Some(y)) if x != y);
    Ok(differ_on(&canonical(&a), &canonical(&b)) || differ_on(&a.0, &b.0) || differ_on(&a.1, &b.1))
}

/// A fold of `goes` into `stays` gives `stays` the identifiers `goes` had; one both hold stays
/// once.
pub(super) async fn repoint(conn: &mut SqliteConnection, goes: i64, stays: i64) -> Result<()> {
    sqlx::query("UPDATE OR IGNORE item_identifiers SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM item_identifiers WHERE book_id = ?")
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;

    async fn book(s: &Storage, title: &str, isbn_13: Option<&str>) -> i64 {
        s.upsert_book(
            &Book {
                title: Some(title.into()),
                isbn_13: isbn_13.map(Into::into),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn linking_normalises_is_idempotent_and_adds_what_it_implies() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch", None).await;
        for raw in [
            "https://doi.org/10.48550/arXiv.2401.00001",
            "doi:10.48550/ARXIV.2401.00001",
        ] {
            s.link_item_identifier(id, "doi", raw, Source::User)
                .await
                .unwrap();
        }
        let held: Vec<(String, String)> = s
            .item_identifiers(id)
            .await
            .unwrap()
            .into_iter()
            .map(|i| (i.scheme, i.value))
            .collect();
        assert_eq!(
            held,
            [
                ("arxiv".to_string(), "2401.00001".to_string()),
                ("doi".to_string(), "10.48550/arxiv.2401.00001".to_string())
            ]
        );
        assert!(
            s.unlink_item_identifier(id, "arxiv", "arXiv:2401.00001v2")
                .await
                .unwrap()
        );
        assert!(
            !s.unlink_item_identifier(id, "arxiv", "2401.00001")
                .await
                .unwrap()
        );
        assert_eq!(s.item_identifiers(id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_bad_identifier_or_scheme_or_book_is_refused() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch", None).await;
        for (scheme, value) in [("doi", "not a doi"), ("isbn", "9780141439549"), ("", "x")] {
            assert!(matches!(
                s.link_item_identifier(id, scheme, value, Source::User)
                    .await,
                Err(EngineError::InvalidInput(_))
            ));
        }
        assert!(matches!(
            s.link_item_identifier(id + 1, "doi", "10.5555/x", Source::User)
                .await,
            Err(EngineError::NotFound(_))
        ));
        assert!(s.item_identifiers(id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn books_for_an_identifier_leave_out_recently_deleted_ones() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let (a, b) = (book(&s, "One", None).await, book(&s, "Two", None).await);
        for id in [a, b] {
            s.link_item_identifier(id, "doi", "10.5555/Same", Source::User)
                .await
                .unwrap();
        }
        assert_eq!(
            s.books_for_identifier("doi", "doi:10.5555/same")
                .await
                .unwrap(),
            [a, b]
        );
        sqlx::query("UPDATE books SET removed_at = 1 WHERE id = ?")
            .bind(b)
            .execute(s.pool())
            .await
            .unwrap();
        assert_eq!(
            s.books_for_identifier("doi", "10.5555/same").await.unwrap(),
            [a]
        );
        assert!(
            s.books_for_identifier("doi", "nonsense")
                .await
                .unwrap()
                .is_empty()
        );
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(shared(&mut conn, None, 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn shared_identifiers_are_found_whole_or_for_one_book() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let (a, b, c) = (
            book(&s, "One", None).await,
            book(&s, "Two", None).await,
            book(&s, "Three", None).await,
        );
        for (id, doi) in [(a, "10.5555/x"), (b, "10.5555/x"), (c, "10.5555/y")] {
            s.link_item_identifier(id, "doi", doi, Source::User)
                .await
                .unwrap();
        }
        s.link_item_identifier(c, "arxiv", "2401.00001", Source::User)
            .await
            .unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        let found = shared(&mut conn, None, 10).await.unwrap();
        assert_eq!(
            found,
            [Shared {
                scheme: "doi".into(),
                value: "10.5555/x".into(),
                books: vec![a, b]
            }]
        );
        assert_eq!(shared(&mut conn, Some(a), 10).await.unwrap(), found);
        assert!(shared(&mut conn, Some(c), 10).await.unwrap().is_empty());
        assert!(shared(&mut conn, None, 0).await.unwrap().is_empty());
    }

    /// A library that does not sync folds the books together by `merge_books`, except books
    /// carrying ISBNs of different books.
    #[tokio::test]
    async fn here_books_sharing_an_identifier_are_folded_unless_their_isbns_differ() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let a = book(&s, "Middlemarch", Some("9780141439549")).await;
        let b = book(&s, "Middlemarch, a study", None).await;
        let c = book(&s, "Romola", Some("9780140434705")).await;
        for id in [a, b, c] {
            s.link_item_identifier(id, "doi", "10.5555/same", Source::User)
                .await
                .unwrap();
        }
        let folded = s.join_same_items_here(b, 64).await.unwrap();
        assert_eq!(folded.len(), 1, "{folded:?}");
        let remains = folded[0].remains;
        let mut left: Vec<i64> = sqlx::query_scalar("SELECT id FROM books")
            .fetch_all(s.pool())
            .await
            .unwrap();
        left.sort_unstable();
        let mut want = vec![remains, c];
        want.sort_unstable();
        assert_eq!(left, want);
        assert_eq!(
            s.get_book(remains)
                .await
                .unwrap()
                .unwrap()
                .isbn_13
                .as_deref(),
            Some("9780141439549")
        );
        assert!(s.join_same_items_here(c, 64).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn isbns_differ_only_when_both_name_different_books() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let none = book(&s, "None", None).await;
        let thirteen = book(&s, "Thirteen", Some("9780141439549")).await;
        let other = book(&s, "Other", Some("9780140434705")).await;
        let ten = s
            .upsert_book(
                &Book {
                    title: Some("Ten".into()),
                    isbn_10: Some("0141439548".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(!isbns_differ(&mut conn, none, thirteen).await.unwrap());
        assert!(!isbns_differ(&mut conn, thirteen, ten).await.unwrap());
        assert!(isbns_differ(&mut conn, thirteen, other).await.unwrap());
        assert!(isbns_differ(&mut conn, ten, other).await.unwrap());
    }
}
