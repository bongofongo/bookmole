//! Rows that may be one thing recorded twice and that nothing merges on its own: copies, readings,
//! and books without an ISBN. Read from the rows each time and never stored; the reader decides,
//! with `merge_copies`, `merge_readings` and `merge_books`.
//!
//! Every query groups with a window function over one sort, so the whole library costs a sort and
//! a set of book ids costs an index lookup for each.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{Row, SqliteConnection};

use super::Storage;
use crate::error::Result;

/// What [`Storage::possible_duplicates`] found. Each group holds two or more ids in ascending
/// order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PossibleDuplicates {
    /// Copies of one book of the same form and tenure.
    pub copies: Vec<CopyDuplicates>,
    pub readings: Vec<ReadingDuplicates>,
    pub books: Vec<BookDuplicates>,
}

impl PossibleDuplicates {
    pub fn is_empty(&self) -> bool {
        self.copies.is_empty() && self.readings.is_empty() && self.books.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyDuplicates {
    pub book_id: i64,
    pub copy_ids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingDuplicates {
    pub book_id: i64,
    pub reading_ids: Vec<i64>,
    pub alike: ReadingsAlike,
}

/// Why readings of one book may be one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadingsAlike {
    /// Finished on the same day (UTC).
    FinishedSameDay,
    /// Put down, begun on the same day (UTC) or both on a day not recorded; with them the open
    /// reading of the book if it began that day too.
    PutDownSameStart,
}

/// Books with neither ISBN that may be one book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookDuplicates {
    pub book_ids: Vec<i64>,
    /// Every way these books are alike, in order.
    pub alike: Vec<BooksAlike>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BooksAlike {
    /// The same filing title (case aside, as the library sorts) and filing author.
    TitleAndAuthor,
    OpenLibraryId,
    GoogleBooksId,
}

/// Of each table, the columns a change to which can make a row alike another, and the key of
/// each kind of group its rows fall in, `{r}` standing for the row: NULL where the row is in no
/// group of that kind. A row joins a group of a kind only by a change to that kind's key.
pub(super) const KEYS: [(&str, &[&str], &[&str]); 3] = [
    (
        "copies",
        &["book_id", "form", "tenure"],
        &["{r}book_id || '|' || COALESCE({r}form, '') || '|' || {r}tenure"],
    ),
    (
        "readings",
        &["book_id", "status", "started_at", "finished_at"],
        &[
            "CASE WHEN {r}status = 'finished' AND {r}finished_at IS NOT NULL
                  THEN {r}book_id || '|' || date({r}finished_at, 'unixepoch') END",
            "CASE WHEN {r}status = 'abandoned' OR {r}finished_at IS NULL
                  THEN {r}book_id || '|' || COALESCE(date({r}started_at, 'unixepoch'), '')
                       || '|' || {r}status END",
        ],
    ),
    (
        "books",
        &[
            "title",
            "sort_title",
            "sort_author",
            "isbn_10",
            "isbn_13",
            "openlibrary_key",
            "googlebooks_id",
        ],
        &[
            "CASE WHEN {r}isbn_10 IS NULL AND {r}isbn_13 IS NULL
                  THEN lower(COALESCE({r}sort_title, {r}title)) || '|'
                       || COALESCE({r}sort_author, '') END",
            "CASE WHEN {r}isbn_10 IS NULL AND {r}isbn_13 IS NULL
                  THEN NULLIF({r}openlibrary_key, '') END",
            "CASE WHEN {r}isbn_10 IS NULL AND {r}isbn_13 IS NULL
                  THEN NULLIF({r}googlebooks_id, '') END",
        ],
    ),
];

/// A row's keys before a sync first changed it, or `None` for a row the sync brought in.
pub(crate) type Before = Option<[Option<String>; 3]>;

/// Rows a sync brought in, or changed in a way that can make them alike another.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Arrived {
    rows: BTreeMap<(String, i64), Before>,
}

impl Arrived {
    /// The first record of a row is the one kept: it is the row as it stood before the sync.
    pub(crate) fn record(&mut self, table: &str, id: i64, before: Before) {
        self.rows.entry((table.to_owned(), id)).or_insert(before);
    }

    pub(crate) fn extend(&mut self, other: Arrived) {
        for ((table, id), before) in other.rows {
            self.record(&table, id, before);
        }
    }

    fn of(&self, table: &str) -> impl Iterator<Item = (i64, &Before)> {
        self.rows
            .iter()
            .filter(move |((t, _), _)| t == table)
            .map(|((_, id), before)| (*id, before))
    }
}

/// Each query below reads the rows of every book, or with [`AMONG`] in place of `{among}` only of
/// the books a JSON array `?1` names, each found by its index.
const EVERY: &str = "1";
const AMONG: &str = "book_id IN (SELECT value FROM json_each(?1))";

const COPIES: &str = "
    SELECT id, book_id, form, tenure FROM (
        SELECT id, book_id, form, tenure,
               count(*) OVER (PARTITION BY book_id, form, tenure) AS n
          FROM copies
         WHERE {among})
     WHERE n > 1
     ORDER BY book_id, form, tenure, id";

const FINISHED_SAME_DAY: &str = "
    SELECT id, book_id, day FROM (
        SELECT id, book_id, date(finished_at, 'unixepoch') AS day,
               count(*) OVER (PARTITION BY book_id, date(finished_at, 'unixepoch')) AS n
          FROM readings
         WHERE {among} AND status = 'finished' AND finished_at IS NOT NULL)
     WHERE n > 1
     ORDER BY book_id, day, id";

/// Put down is `abandoned`: still open, or closed by a reread, a merge of books or giving way to
/// another device's open reading.
const PUT_DOWN_SAME_START: &str = "
    SELECT id, book_id, day FROM (
        SELECT id, book_id, date(started_at, 'unixepoch') AS day,
               count(*) OVER w AS n,
               sum(status = 'abandoned') OVER w AS put_down
          FROM readings
         WHERE {among} AND (status = 'abandoned' OR finished_at IS NULL)
        WINDOW w AS (PARTITION BY book_id, date(started_at, 'unixepoch')))
     WHERE n > 1 AND put_down > 0
     ORDER BY book_id, day, id";

fn among(sql: &str, books: Option<&str>) -> String {
    sql.replace("{among}", if books.is_some() { AMONG } else { EVERY })
}

/// The whole library's books without an ISBN, as `(id, title key, author key, openlibrary,
/// googlebooks)`.
const BARE_BOOKS: &str = "
    SELECT id, COALESCE(sort_title, title) AS title, sort_author AS author,
           NULLIF(openlibrary_key, '') AS openlibrary, NULLIF(googlebooks_id, '') AS googlebooks
      FROM books
     WHERE isbn_10 IS NULL AND isbn_13 IS NULL";

/// Of the books without an ISBN, those alike in one way to any of the books `?1` names. Each arm
/// is a lookup on an index.
const BARE_BOOKS_NEAR: &str = "
    WITH named AS (
        SELECT COALESCE(sort_title, title) AS title, sort_author AS author,
               NULLIF(openlibrary_key, '') AS openlibrary, NULLIF(googlebooks_id, '') AS googlebooks
          FROM books
         WHERE id IN (SELECT value FROM json_each(?1))
           AND isbn_10 IS NULL AND isbn_13 IS NULL),
    near AS (
        SELECT b.id FROM named n
          JOIN books b ON COALESCE(b.sort_title, b.title) = n.title COLLATE NOCASE
        UNION
        SELECT b.id FROM named n JOIN books b ON b.openlibrary_key = n.openlibrary
        UNION
        SELECT b.id FROM named n JOIN books b ON b.googlebooks_id = n.googlebooks)
    SELECT id, COALESCE(sort_title, title) AS title, sort_author AS author,
           NULLIF(openlibrary_key, '') AS openlibrary, NULLIF(googlebooks_id, '') AS googlebooks
      FROM books
     WHERE id IN (SELECT id FROM near) AND isbn_10 IS NULL AND isbn_13 IS NULL";

/// Splits rows already ordered by key into runs of one key, keeping the runs of two or more.
fn runs<K: PartialEq>(rows: Vec<(i64, K)>) -> Vec<(K, Vec<i64>)> {
    let mut out: Vec<(K, Vec<i64>)> = Vec::new();
    for (id, key) in rows {
        match out.last_mut() {
            Some((k, ids)) if *k == key => ids.push(id),
            _ => out.push((key, vec![id])),
        }
    }
    out.retain(|(_, ids)| ids.len() > 1);
    out
}

/// Groups books by each way they can be alike; a set of books alike in several ways is one group
/// naming each.
fn book_groups(rows: Vec<BareBook>) -> Vec<BookDuplicates> {
    let mut groups: BTreeMap<Vec<i64>, Vec<BooksAlike>> = BTreeMap::new();
    let mut by = |alike: BooksAlike, key: &dyn Fn(&BareBook) -> Option<String>| {
        let mut keyed: Vec<(i64, String)> = rows
            .iter()
            .filter_map(|b| key(b).map(|k| (b.id, k)))
            .collect();
        keyed.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
        for (_, ids) in runs(keyed) {
            groups.entry(ids).or_default().push(alike);
        }
    };
    // SQLite's NOCASE folds ASCII only, and so does this.
    by(BooksAlike::TitleAndAuthor, &|b| {
        Some(format!(
            "{}\u{1f}{}",
            b.title.to_ascii_lowercase(),
            b.author.as_deref().unwrap_or("\u{1e}")
        ))
    });
    by(BooksAlike::OpenLibraryId, &|b| b.openlibrary.clone());
    by(BooksAlike::GoogleBooksId, &|b| b.googlebooks.clone());
    groups
        .into_iter()
        .map(|(book_ids, alike)| BookDuplicates { book_ids, alike })
        .collect()
}

struct BareBook {
    id: i64,
    title: String,
    author: Option<String>,
    openlibrary: Option<String>,
    googlebooks: Option<String>,
}

/// The possible duplicates of the whole library, or only those among `books` (a JSON array of
/// ids) and the books without an ISBN alike to them.
async fn find(conn: &mut SqliteConnection, books: Option<&str>) -> Result<PossibleDuplicates> {
    let mut out = PossibleDuplicates::default();

    let rows = sqlx::query(&among(COPIES, books))
        .bind(books)
        .fetch_all(&mut *conn)
        .await?;
    let mut keyed = Vec::with_capacity(rows.len());
    for r in &rows {
        let key: (i64, Option<String>, String) = (
            r.try_get("book_id")?,
            r.try_get("form")?,
            r.try_get("tenure")?,
        );
        keyed.push((r.try_get::<i64, _>("id")?, key));
    }
    out.copies = runs(keyed)
        .into_iter()
        .map(|((book_id, _, _), copy_ids)| CopyDuplicates { book_id, copy_ids })
        .collect();

    for (sql, alike) in [
        (FINISHED_SAME_DAY, ReadingsAlike::FinishedSameDay),
        (PUT_DOWN_SAME_START, ReadingsAlike::PutDownSameStart),
    ] {
        let rows: Vec<(i64, i64, Option<String>)> = sqlx::query_as(&among(sql, books))
            .bind(books)
            .fetch_all(&mut *conn)
            .await?;
        let keyed = rows
            .into_iter()
            .map(|(id, book_id, day)| (id, (book_id, day)))
            .collect();
        out.readings
            .extend(
                runs(keyed)
                    .into_iter()
                    .map(|((book_id, _), reading_ids)| ReadingDuplicates {
                        book_id,
                        reading_ids,
                        alike,
                    }),
            );
    }
    out.readings
        .sort_by_key(|g| (g.book_id, g.alike, g.reading_ids[0]));

    let rows = match books {
        None => sqlx::query(BARE_BOOKS).fetch_all(&mut *conn).await?,
        Some(books) => {
            sqlx::query(BARE_BOOKS_NEAR)
                .bind(books)
                .fetch_all(&mut *conn)
                .await?
        }
    };
    let mut bare = Vec::with_capacity(rows.len());
    for r in &rows {
        bare.push(BareBook {
            id: r.try_get("id")?,
            title: r.try_get("title")?,
            author: r.try_get("author")?,
            openlibrary: r.try_get("openlibrary")?,
            googlebooks: r.try_get("googlebooks")?,
        });
    }
    out.books = book_groups(bare);
    Ok(out)
}

/// Whether any row in `arrived` is now in a group of possible duplicates it was not in before:
/// it is new, or it changed the key of that kind of group. A row that stays in the group it was
/// in does not count, whatever else changed. Reads only the books those rows belong to, and the
/// books without an ISBN alike to them.
pub(crate) async fn any_arrived(conn: &mut SqliteConnection, arrived: &Arrived) -> Result<bool> {
    // Of each table, by kind of key: the rows that may have joined a group of that kind.
    let mut joined: BTreeMap<(&'static str, usize), BTreeSet<i64>> = BTreeMap::new();
    let mut books = BTreeSet::new();
    for (table, _, keys) in KEYS {
        let ids: Vec<i64> = arrived.of(table).map(|(id, _)| id).collect();
        if ids.is_empty() {
            continue;
        }
        let book = if table == "books" { "id" } else { "book_id" };
        let now = keys
            .iter()
            .map(|k| k.replace("{r}", ""))
            .collect::<Vec<_>>()
            .join(", ");
        let rows = sqlx::query(&format!(
            "SELECT id, {book} AS book, {now} FROM {table}
              WHERE id IN (SELECT value FROM json_each(?))"
        ))
        .bind(serde_json::to_string(&ids)?)
        .fetch_all(&mut *conn)
        .await?;
        let before: BTreeMap<i64, &Before> = arrived.of(table).collect();
        for r in &rows {
            let id: i64 = r.try_get(0)?;
            for kind in 0..keys.len() {
                let key: Option<String> = r.try_get(2 + kind)?;
                let was = before[&id].as_ref().map(|b| &b[kind]);
                if key.is_some() && was.is_none_or(|was| *was != key) {
                    joined.entry((table, kind)).or_default().insert(id);
                    books.insert(r.try_get::<i64, _>(1)?);
                }
            }
        }
    }
    if joined.is_empty() {
        return Ok(false);
    }
    let found = find(conn, Some(&serde_json::to_string(&books)?)).await?;
    let none = BTreeSet::new();
    let joined_by = |table: &'static str, kind: usize| joined.get(&(table, kind)).unwrap_or(&none);
    let any = |ids: &[i64], rows: &BTreeSet<i64>| ids.iter().any(|id| rows.contains(id));
    Ok(found
        .copies
        .iter()
        .any(|g| any(&g.copy_ids, joined_by("copies", 0)))
        || found.readings.iter().any(|g| {
            let kind = match g.alike {
                ReadingsAlike::FinishedSameDay => 0,
                ReadingsAlike::PutDownSameStart => 1,
            };
            any(&g.reading_ids, joined_by("readings", kind))
        })
        || found.books.iter().any(|g| {
            g.alike.iter().any(|alike| {
                let kind = match alike {
                    BooksAlike::TitleAndAuthor => 0,
                    BooksAlike::OpenLibraryId => 1,
                    BooksAlike::GoogleBooksId => 2,
                };
                any(&g.book_ids, joined_by("books", kind))
            })
        }))
}

impl Storage {
    /// Rows that may be one thing recorded twice and that nothing merges on its own.
    pub async fn possible_duplicates(&self) -> Result<PossibleDuplicates> {
        let mut conn = self.pool().acquire().await?;
        find(&mut conn, None).await
    }

    /// Whether any of `arrived` is now a possible duplicate.
    pub(crate) async fn duplicates_arrived(&self, arrived: &Arrived) -> Result<bool> {
        let mut conn = self.pool().acquire().await?;
        any_arrived(&mut conn, arrived).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;
    use crate::copies::{CopyForm, LearnedFrom, NewCopy, Tenure};

    const DAY: i64 = 86_400;
    /// 2024-10-04, midnight UTC.
    const OCT_4: i64 = 20_000 * DAY;

    async fn fresh() -> Storage {
        Storage::open("sqlite::memory:").await.unwrap()
    }

    fn eliot(title: &str) -> Book {
        Book {
            title: Some(title.into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        }
    }

    async fn copy(s: &Storage, book: i64, form: CopyForm, tenure: Tenure) -> i64 {
        s.create_copy(&NewCopy::new(book, Some(form), tenure, LearnedFrom::User))
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn copies_of_one_book_alike_in_form_and_tenure_are_listed() {
        let s = fresh().await;
        let book = s.upsert_book(&eliot("Romola"), None).await.unwrap();
        let other = s.upsert_book(&eliot("Middlemarch"), None).await.unwrap();
        let a = copy(&s, book, CopyForm::Print, Tenure::Own).await;
        copy(&s, book, CopyForm::File, Tenure::Own).await;
        copy(&s, book, CopyForm::Print, Tenure::Borrowed).await;
        let b = copy(&s, book, CopyForm::Print, Tenure::Own).await;
        copy(&s, other, CopyForm::Print, Tenure::Own).await;
        let found = s.possible_duplicates().await.unwrap();
        assert_eq!(
            found.copies,
            [CopyDuplicates {
                book_id: book,
                copy_ids: vec![a, b]
            }]
        );
        assert!(found.readings.is_empty() && found.books.is_empty());
    }

    #[tokio::test]
    async fn readings_finished_on_one_day_or_put_down_from_one_start_are_listed() {
        let s = fresh().await;
        let book = s.upsert_book(&eliot("Romola"), None).await.unwrap();
        let morning = s
            .record_reading(book, None, Some(OCT_4 + 3_600), "finished", "manual")
            .await
            .unwrap();
        let evening = s
            .record_reading(
                book,
                Some(OCT_4 - DAY),
                Some(OCT_4 + 23 * 3_600),
                "finished",
                "manual",
            )
            .await
            .unwrap();
        s.record_reading(book, None, Some(OCT_4 + DAY), "finished", "manual")
            .await
            .unwrap();
        let closed = s
            .record_reading(
                book,
                Some(OCT_4),
                Some(OCT_4 + 5 * DAY),
                "abandoned",
                "manual",
            )
            .await
            .unwrap();
        let open = s
            .record_reading(book, Some(OCT_4 + 3_600), None, "abandoned", "manual")
            .await
            .unwrap();
        let found = s.possible_duplicates().await.unwrap();
        assert_eq!(
            found.readings,
            [
                ReadingDuplicates {
                    book_id: book,
                    reading_ids: vec![morning, evening],
                    alike: ReadingsAlike::FinishedSameDay,
                },
                ReadingDuplicates {
                    book_id: book,
                    reading_ids: vec![closed, open],
                    alike: ReadingsAlike::PutDownSameStart,
                },
            ]
        );
    }

    #[tokio::test]
    async fn books_without_an_isbn_alike_in_title_or_a_provider_id_are_listed() {
        let s = fresh().await;
        let save = |book: Book| {
            let s = s.clone();
            async move { s.upsert_book(&book, None).await.unwrap() }
        };
        let felix = save(eliot("Felix Holt")).await;
        let felix_again = save(Book {
            title: Some("felix holt".into()),
            openlibrary_key: Some("/works/OL1W".into()),
            ..eliot("")
        })
        .await;
        let by_key = save(Book {
            openlibrary_key: Some("/works/OL1W".into()),
            ..eliot("Felix Holt, the Radical")
        })
        .await;
        let gb = save(Book {
            googlebooks_id: Some("gb-adam".into()),
            ..eliot("Adam Bede")
        })
        .await;
        let gb_again = save(Book {
            googlebooks_id: Some("gb-adam".into()),
            ..eliot("Adam Bede")
        })
        .await;
        save(Book {
            isbn_13: Some("9780140434354".into()),
            ..eliot("Felix Holt")
        })
        .await;
        save(Book {
            authors: vec!["Thomas Hardy".into()],
            ..eliot("Felix Holt")
        })
        .await;
        for blank in [Some(String::new()), Some(String::new())] {
            save(Book {
                openlibrary_key: blank,
                ..eliot("Daniel Deronda")
            })
            .await;
        }
        let found = s.possible_duplicates().await.unwrap();
        let deronda: Vec<i64> =
            sqlx::query_scalar("SELECT id FROM books WHERE title = 'Daniel Deronda' ORDER BY id")
                .fetch_all(s.pool())
                .await
                .unwrap();
        assert_eq!(
            found.books,
            [
                BookDuplicates {
                    book_ids: vec![felix, felix_again],
                    alike: vec![BooksAlike::TitleAndAuthor],
                },
                BookDuplicates {
                    book_ids: vec![felix_again, by_key],
                    alike: vec![BooksAlike::OpenLibraryId],
                },
                BookDuplicates {
                    book_ids: vec![gb, gb_again],
                    alike: vec![BooksAlike::TitleAndAuthor, BooksAlike::GoogleBooksId],
                },
                BookDuplicates {
                    book_ids: deronda,
                    alike: vec![BooksAlike::TitleAndAuthor],
                },
            ]
        );
    }

    /// Asked about a few rows, the answer is the whole library's answer for them.
    #[tokio::test]
    async fn a_scoped_question_agrees_with_the_whole_library() {
        let s = fresh().await;
        let felix = s.upsert_book(&eliot("Felix Holt"), None).await.unwrap();
        let again = s.upsert_book(&eliot("FELIX HOLT"), None).await.unwrap();
        let alone = s.upsert_book(&eliot("Romola"), None).await.unwrap();
        let c = copy(&s, alone, CopyForm::Print, Tenure::Own).await;
        let mut conn = s.pool().acquire().await.unwrap();
        let ask = |books: &[i64], copies: &[i64]| {
            let mut arrived = Arrived::default();
            for &id in books {
                arrived.record("books", id, None);
            }
            for &id in copies {
                arrived.record("copies", id, None);
            }
            arrived
        };
        assert!(any_arrived(&mut conn, &ask(&[again], &[])).await.unwrap());
        assert!(any_arrived(&mut conn, &ask(&[felix], &[])).await.unwrap());
        assert!(!any_arrived(&mut conn, &ask(&[alone], &[c])).await.unwrap());
        drop(conn);
        let d = copy(&s, alone, CopyForm::Print, Tenure::Own).await;
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(any_arrived(&mut conn, &ask(&[], &[d])).await.unwrap());
        assert!(!any_arrived(&mut conn, &Arrived::default()).await.unwrap());
    }

    async fn plan(conn: &mut SqliteConnection, sql: &str) -> String {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut query = sqlx::query_as(&explain);
        if sql.contains("?1") {
            query = query.bind("[1, 2]");
        }
        let rows: Vec<(i64, i64, i64, String)> = query.fetch_all(&mut *conn).await.unwrap();
        rows.into_iter().map(|r| r.3).collect::<Vec<_>>().join("\n")
    }

    /// Asked about a few books, every query looks them up by an index rather than reading a
    /// table through.
    #[tokio::test]
    async fn a_scoped_question_reads_by_index() {
        let s = fresh().await;
        let mut conn = s.pool().acquire().await.unwrap();
        for sql in [COPIES, FINISHED_SAME_DAY, PUT_DOWN_SAME_START] {
            let plan = plan(&mut conn, &among(sql, Some("[]"))).await;
            assert!(
                !plan.contains("SCAN copies") && !plan.contains("SCAN readings"),
                "{plan}"
            );
        }
        let plan = plan(&mut conn, BARE_BOOKS_NEAR).await;
        for index in [
            "idx_books_sort_title",
            "idx_books_openlibrary_key",
            "idx_books_googlebooks_id",
        ] {
            assert!(plan.contains(index), "{plan}");
        }
        assert!(!plan.contains("SCAN b"), "{plan}");
    }

    /// Times the notice over a large library: `cargo nextest run -p bookmole --run-ignored only
    /// -E 'test(the_notice_over_a_large_library)' --no-capture`.
    #[tokio::test]
    #[ignore = "a measurement, not a check"]
    async fn the_notice_over_a_large_library() {
        let s = fresh().await;
        for sql in [
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10000)
             INSERT INTO books (title, sort_title, sort_author, authors, openlibrary_key,
                                googlebooks_id, created_at, last_modified)
             SELECT 'Book ' || (i % 7000), 'Book ' || (i % 7000), 'eliot', '[\"George Eliot\"]',
                    CASE WHEN i % 3 = 0 THEN '/works/OL' || (i % 9000) || 'W' END,
                    CASE WHEN i % 5 = 0 THEN 'gb' || (i % 9500) END, i, i FROM n",
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
             INSERT INTO readings (book_id, started_at, finished_at, status, created_at,
                                   last_modified)
             SELECT 1 + i % 10000, 1700000000 + (i % 13) * 86400,
                    1700000000 + (i % 17) * 86400, 'finished', i, i FROM n",
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 12000)
             INSERT INTO copies (book_id, form, tenure, learned_from, created_at, updated_at)
             SELECT 1 + i % 10000, CASE WHEN i % 2 = 0 THEN 'print' ELSE 'file' END, 'own',
                    'user', i, i FROM n",
            "ANALYZE",
        ] {
            sqlx::query(sql).execute(s.pool()).await.unwrap();
        }
        // The least of several runs: the machine may be busy with other work.
        async fn least<T>(mut f: impl AsyncFnMut() -> T) -> (std::time::Duration, T) {
            let mut best = None;
            let mut out = None;
            for _ in 0..5 {
                let started = std::time::Instant::now();
                let value = f().await;
                let took = started.elapsed();
                if best.is_none_or(|b| took < b) {
                    best = Some(took);
                }
                out = Some(value);
            }
            (best.unwrap(), out.unwrap())
        }
        let mut conn = s.pool().acquire().await.unwrap();
        let (whole, found) = least(async || find(&mut conn, None).await.unwrap()).await;
        let mut few = Arrived::default();
        for (table, ids) in [
            ("books", &[3, 4_500, 9_999][..]),
            ("copies", &[2, 3]),
            ("readings", &[7, 8]),
        ] {
            for &id in ids {
                few.record(table, id, None);
            }
        }
        let (scoped, any) = least(async || any_arrived(&mut conn, &few).await.unwrap()).await;
        eprintln!(
            "whole library: {whole:?} ({} copy, {} reading, {} book groups); a few rows: \
             {scoped:?} ({any})",
            found.copies.len(),
            found.readings.len(),
            found.books.len()
        );
        let ids = Some("[3, 4500, 9999]");
        for (name, sql) in [
            ("copies", COPIES),
            ("finished", FINISHED_SAME_DAY),
            ("put down", PUT_DOWN_SAME_START),
        ] {
            for books in [None, ids] {
                let sql = among(sql, books);
                let (took, _) = least(async || {
                    sqlx::query(&sql)
                        .bind(books)
                        .fetch_all(&mut *conn)
                        .await
                        .unwrap()
                })
                .await;
                eprintln!(
                    "{name} {}: {took:?}",
                    if books.is_some() { "scoped" } else { "whole" }
                );
            }
        }
        let (took, _) =
            least(async || sqlx::query(BARE_BOOKS).fetch_all(&mut *conn).await.unwrap()).await;
        eprintln!("books whole: {took:?}");
        let (took, _) = least(async || {
            sqlx::query(BARE_BOOKS_NEAR)
                .bind(ids)
                .fetch_all(&mut *conn)
                .await
                .unwrap()
        })
        .await;
        eprintln!("books scoped: {took:?}");
        for sql in [COPIES, FINISHED_SAME_DAY, PUT_DOWN_SAME_START] {
            for books in [None, Some("[]")] {
                eprintln!("{}\n", plan(&mut conn, &among(sql, books)).await);
            }
        }
        for sql in [BARE_BOOKS, BARE_BOOKS_NEAR] {
            eprintln!("{}\n", plan(&mut conn, sql).await);
        }
    }
}
