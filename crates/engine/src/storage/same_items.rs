//! Two items holding the same identifier of a scheme that joins (a DOI, an arXiv id) are one item.
//! Each such pair of books in the library is folded as a reader's fold is ([`fold_books`]), with
//! two differences: a value the user gave either book wins, and where sync refuses to declare
//! the two one record the fold is undone and nothing is deleted. It is tried again by a later
//! pass. In a library that syncs every device then holds one book with everything of both.
//!
//! Where two of the books sharing an identifier carry ISBNs of different books, none of them is
//! joined: they stay apart and are listed as possible duplicates.

use std::collections::BTreeSet;

use sqlx::SqliteConnection;

use super::books::{Fold, fold_books};
use super::identifiers::{self, Shared};
use super::{MergeReport, Survivors};
use crate::error::Result;

/// Most pairs one pass joins.
pub(crate) const MOST_JOINS: usize = 64;
/// Most pairs one pass tries, joined or refused.
pub(crate) const MOST_TRIES: usize = 256;
/// Most pairs one pass tries in one group, so a group of many books that keep failing cannot
/// use up the pass; the books of such a group past this many are not reached.
pub(crate) const MOST_TRIES_PER_GROUP: usize = 16;
/// Shared identifiers read at once while a pass looks for pairs to join.
const PAGE: usize = 256;

/// What to do with a fold that fails for a reason other than sync refusing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnError {
    /// Return the error; the caller's transaction is to be rolled back.
    Stop,
    /// Undo that fold, say so in the log, and go on: a sync must not stop for it.
    Skip,
}

/// What one pass did.
#[derive(Debug, Default)]
pub(crate) struct Joined {
    /// Pairs made one.
    pub joined: usize,
    /// The books that remain of them.
    pub remains: BTreeSet<i64>,
    /// Cover files no book names any longer.
    pub orphaned_covers: Vec<String>,
}

/// A shared identifier, as `(scheme, value)`.
type Key = (String, String);

/// Joins, in the caller's transaction, each pair of books in the library sharing a joining
/// identifier; with `only`, just the identifiers that book holds. Groups that cannot be joined
/// are passed over without counting towards [`MOST_TRIES`], so they never hide one that can.
/// A whole-library pass starts after the identifier the last one stopped at and wraps round
/// once, so pairs tried and refused take their turn with the rest.
pub(crate) async fn join(
    conn: &mut SqliteConnection,
    only: Option<i64>,
    on_error: OnError,
) -> Result<Joined> {
    let mut pass = Pass {
        done: Joined::default(),
        tries: 0,
        survivors: None,
        on_error,
    };
    let start = match only {
        Some(_) => None,
        None => cursor(conn).await?,
    };
    let mut after = start.clone();
    let mut wrapped = start.is_none();
    let mut last_done: Option<Key> = None;
    let mut stopped_at: Option<Key> = None;
    'pages: loop {
        let from = after.as_ref().map(|(s, v)| (s.as_str(), v.as_str()));
        let page = identifiers::shared(&mut *conn, only, from, PAGE).await?;
        let more = page.len() == PAGE;
        after = page.last().map(|l| (l.scheme.clone(), l.value.clone()));
        for listed in page {
            let key = (listed.scheme.clone(), listed.value.clone());
            if wrapped && start.as_ref().is_some_and(|s| key > *s) {
                break 'pages;
            }
            if !pass.group(conn, &listed).await? {
                stopped_at = Some(key);
                break 'pages;
            }
            last_done = Some(key);
        }
        if !more {
            if wrapped {
                break;
            }
            wrapped = true;
            after = None;
        }
    }
    if only.is_none() {
        // Where it stopped, after the last group it finished, or the one it stopped in when it
        // finished none, so a pass always moves on.
        set_cursor(conn, stopped_at.map(|here| last_done.unwrap_or(here))).await?;
    }
    Ok(pass.done)
}

/// One pass's progress.
struct Pass {
    done: Joined,
    tries: usize,
    survivors: Option<Survivors>,
    on_error: OnError,
}

impl Pass {
    /// Joins the books sharing `listed`'s identifier where they may be joined. False when the
    /// pass reached a cap before finishing the group.
    async fn group(&mut self, conn: &mut SqliteConnection, listed: &Shared) -> Result<bool> {
        // ISBNs are only ever added by a join, so a group in conflict stays in conflict.
        if listed.isbns_conflict() {
            return Ok(true);
        }
        // Read again: a join earlier in this pass may have moved or merged its books.
        let group = holders(conn, &listed.scheme, &listed.value).await?;
        if group.books.len() < 2
            || group.isbns_conflict()
            || titles_differ_unconfirmed(conn, &group).await?
            || super::books::user_values_differ(conn, &group.books).await?
        {
            return Ok(true);
        }
        if self.survivors.is_none() {
            self.survivors = Some(Survivors::of(&mut *conn).await?);
        }
        let Some(survivors) = &self.survivors else {
            return Ok(true);
        };
        let mut ranked = Vec::with_capacity(group.books.len());
        for &id in &group.books {
            ranked.push((survivors.rank(conn, "books", id).await?, id));
        }
        ranked.sort();
        let mut keep = ranked[0].1;
        for &(_, other) in ranked[1..].iter().take(MOST_TRIES_PER_GROUP) {
            if self.done.joined >= MOST_JOINS || self.tries >= MOST_TRIES {
                return Ok(false);
            }
            self.tries += 1;
            if let Some(report) = join_pair(conn, keep, other, self.on_error).await? {
                self.done.joined += 1;
                self.done.remains.remove(&keep);
                self.done.remains.remove(&other);
                self.done.remains.insert(report.remains);
                self.done.orphaned_covers.extend(report.orphaned_cover);
                keep = report.remains;
            }
        }
        Ok(true)
    }
}

/// Whether two of the books' titles disagree where it matters: a join cannot be undone, so only
/// two books holding the identifier by providers' records of them join whatever their titles (a
/// retitled book is still the item). A reader's link or a relation joins only books whose titles
/// agree; the others stay apart and are listed as possible duplicates, for the reader to merge.
async fn titles_differ_unconfirmed(conn: &mut SqliteConnection, group: &Shared) -> Result<bool> {
    let rows: Vec<(String, String)> = sqlx::query_as(&format!(
        "SELECT i.source, b.title FROM item_identifiers i JOIN books b ON b.id = i.book_id
          WHERE i.scheme = ? AND i.value = ? AND b.removed_at IS NULL AND {}
          ORDER BY b.id",
        identifiers::joins_sql("i.source")
    ))
    .bind(&group.scheme)
    .bind(&group.value)
    .fetch_all(&mut *conn)
    .await?;
    let by_record = |source: &str| identifiers::by_provider_record(source);
    Ok(rows.iter().enumerate().any(|(i, (sa, a))| {
        rows[i + 1..].iter().any(|(sb, b)| {
            !(by_record(sa) && by_record(sb)) && !crate::identify::titles_agree(a, b)
        })
    }))
}

/// Where the last whole-library pass stopped.
async fn cursor(conn: &mut SqliteConnection) -> Result<Option<Key>> {
    Ok(
        sqlx::query_as("SELECT scheme, value FROM item_join_cursor WHERE id = 1")
            .fetch_optional(&mut *conn)
            .await?,
    )
}

async fn set_cursor(conn: &mut SqliteConnection, at: Option<Key>) -> Result<()> {
    match at {
        Some((scheme, value)) => {
            sqlx::query(
                "INSERT INTO item_join_cursor (id, scheme, value) VALUES (1, ?, ?)
                 ON CONFLICT (id) DO UPDATE SET scheme = excluded.scheme, value = excluded.value",
            )
            .bind(scheme)
            .bind(value)
            .execute(&mut *conn)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM item_join_cursor")
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

/// The live books holding one identifier by a source that joins, as they stand now.
async fn holders(conn: &mut SqliteConnection, scheme: &str, value: &str) -> Result<Shared> {
    let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(&format!(
        "SELECT b.id, b.isbn_10, b.isbn_13 FROM item_identifiers i
           JOIN books b ON b.id = i.book_id
          WHERE i.scheme = ? AND i.value = ? AND b.removed_at IS NULL AND {}
          ORDER BY b.id",
        identifiers::joins_sql("i.source")
    ))
    .bind(scheme)
    .bind(value)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Shared {
        scheme: scheme.to_owned(),
        value: value.to_owned(),
        books: rows.iter().map(|r| r.0).collect(),
        isbns: rows.into_iter().map(|(_, a, b)| (a, b)).collect(),
    })
}

/// Folds `other` into `keep` inside a savepoint, undone where sync refuses (`None`), and where
/// the fold fails and `on_error` says to go on.
async fn join_pair(
    conn: &mut SqliteConnection,
    keep: i64,
    other: i64,
    on_error: OnError,
) -> Result<Option<MergeReport>> {
    sqlx::query("SAVEPOINT bookmole_same_item")
        .execute(&mut *conn)
        .await?;
    let folded = fold_books(&mut *conn, other, keep, Fold::Join).await;
    if let Ok(Some(report)) = folded {
        sqlx::query("RELEASE bookmole_same_item")
            .execute(&mut *conn)
            .await?;
        return Ok(Some(report));
    }
    // A failure of the kernel's can have ended the transaction, and the savepoint with it.
    let undone = undo(conn).await;
    match folded {
        Ok(_) => {
            undone?;
            tracing::debug!(keep, other, "not made one; left as two");
            Ok(None)
        }
        Err(e) if on_error == OnError::Skip && undone.is_ok() => {
            tracing::warn!(
                keep,
                other,
                class = ?crate::ErrorClass::from(&e),
                "two books sharing an identifier were not made one"
            );
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

async fn undo(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query("ROLLBACK TO bookmole_same_item")
        .execute(&mut *conn)
        .await?;
    sqlx::query("RELEASE bookmole_same_item")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

impl super::Storage {
    /// Gives book `book_id` an identifier and joins it with the books sharing one, in one
    /// transaction: either both happen or neither does.
    pub(crate) async fn link_and_join(
        &self,
        book_id: i64,
        scheme: &str,
        value: &str,
        source: super::Source,
    ) -> Result<Joined> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        identifiers::link_in(&mut tx, book_id, scheme, value, source).await?;
        let joined = join(&mut tx, Some(book_id), OnError::Stop).await?;
        tx.commit().await?;
        Ok(joined)
    }
}

#[cfg(test)]
mod tests {
    use sqlx::Connection;

    use super::*;
    use crate::book::Book;
    use crate::storage::{NewHighlight, Source, Storage};

    async fn synced() -> Storage {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        crate::sync::replica()
            .unwrap()
            .install(&mut s.pool().acquire().await.unwrap())
            .await
            .unwrap();
        s
    }

    async fn paper(s: &Storage, title: &str, isbn_13: Option<&str>, doi: &str) -> i64 {
        let id = s
            .upsert_book(
                &Book {
                    title: Some(title.into()),
                    isbn_13: isbn_13.map(Into::into),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        s.link_item_identifier(id, "doi", doi, Source::Crossref)
            .await
            .unwrap();
        s.insert_highlight(id, &passage(&format!("Marked in {title}.")))
            .await
            .unwrap();
        id
    }

    fn passage(text: &str) -> NewHighlight {
        NewHighlight {
            text: text.into(),
            chapter: None,
            page: None,
            pos0: None,
            pos1: None,
            ko_datetime: None,
            ko_datetime_updated: None,
            color: None,
            note: None,
            source: "manual".into(),
        }
    }

    async fn pass(s: &Storage) -> Joined {
        let mut conn = s.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let joined = join(&mut tx, None, OnError::Stop).await.unwrap();
        tx.commit().await.unwrap();
        joined
    }

    async fn scalar(s: &Storage, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(s.pool()).await.unwrap()
    }

    #[tokio::test]
    async fn books_sharing_a_doi_are_made_one_once_whether_the_library_syncs_or_not() {
        for s in [
            Storage::connect("sqlite::memory:").await.unwrap(),
            synced().await,
        ] {
            let first = paper(&s, "Middlemarch", None, "10.5555/same").await;
            paper(
                &s,
                "Middlemarch, again",
                Some("9780141439549"),
                "10.5555/same",
            )
            .await;
            let joined = pass(&s).await;
            assert_eq!(joined.joined, 1);
            assert_eq!(joined.remains.iter().copied().collect::<Vec<_>>(), [first]);
            assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 1);
            assert_eq!(scalar(&s, "SELECT count(*) FROM highlights").await, 2);
            assert_eq!(scalar(&s, "SELECT count(*) FROM item_identifiers").await, 1);
            let book = s.get_book(first).await.unwrap().unwrap();
            assert_eq!(book.isbn_13.as_deref(), Some("9780141439549"));
            assert_eq!(pass(&s).await.joined, 0, "nothing left to join");
        }
    }

    /// Where any two of the books sharing an identifier carry ISBNs of different books, none of
    /// them is joined, not even the one without an ISBN.
    #[tokio::test]
    async fn a_group_with_two_isbns_of_different_books_is_left_whole() {
        let s = synced().await;
        paper(&s, "Middlemarch", Some("9780141439549"), "10.5555/same").await;
        paper(&s, "Middlemarch, a study", None, "10.5555/same").await;
        paper(&s, "Romola", Some("9780140434705"), "10.5555/same").await;
        assert_eq!(pass(&s).await.joined, 0);
        assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 3);
        let found = s.possible_duplicates().await.unwrap();
        assert_eq!(found.books.len(), 1, "{found:?}");
        assert_eq!(found.books[0].book_ids.len(), 3);
    }

    /// An identifier only a file declares joins nothing; once providers' records of both books
    /// confirm it, they are one.
    #[tokio::test]
    async fn an_identifier_only_files_declare_joins_nothing_until_confirmed() {
        let s = synced().await;
        let mut books = Vec::new();
        for (source, title) in [
            (Source::Pdf, "Middlemarch"),
            (Source::Epub, "Middlemarch, again"),
        ] {
            let book = Book {
                title: Some(title.into()),
                ..Default::default()
            };
            let id = s.upsert_book(&book, None).await.unwrap();
            s.link_item_identifier(id, "doi", "10.5555/template", source)
                .await
                .unwrap();
            books.push(id);
        }
        assert_eq!(pass(&s).await.joined, 0);
        let found = s.possible_duplicates().await.unwrap();
        assert!(found.books.iter().any(|g| g.book_ids == books), "{found:?}");
        s.link_item_identifier(books[0], "doi", "10.5555/template", Source::Arxiv)
            .await
            .unwrap();
        assert_eq!(
            pass(&s).await.joined,
            0,
            "the other holds it on a file's word"
        );
        s.link_item_identifier(books[1], "doi", "10.5555/template", Source::Crossref)
            .await
            .unwrap();
        assert_eq!(pass(&s).await.joined, 1);
    }

    /// A reader's link joins a book a provider's record gave the identifier, or another the reader
    /// linked, only where their titles agree; two books from providers' records join whatever
    /// their titles. The whole-library pass, which runs after a sync, holds to the same, in
    /// either order the rows arrived.
    #[tokio::test]
    async fn a_reader_s_link_joins_only_where_the_titles_agree() {
        let bank = "Bulstrode's Bank and Its Failure";
        let life = "Provincial Life in Middlemarch";
        for (first, second, title, joined) in [
            (Source::User, Source::Crossref, bank, 0),
            (Source::Crossref, Source::User, bank, 0),
            (Source::User, Source::User, bank, 0),
            (Source::User, Source::Crossref, life, 1),
            (Source::Crossref, Source::Crossref, bank, 1),
        ] {
            let s = synced().await;
            let mut books = Vec::new();
            for (source, title) in [(first, life), (second, title)] {
                let book = Book {
                    title: Some(title.into()),
                    ..Default::default()
                };
                let id = s.upsert_book(&book, None).await.unwrap();
                s.link_item_identifier(id, "doi", "10.5555/flag", source)
                    .await
                    .unwrap();
                books.push(id);
            }
            let case = format!("{first:?} then {second:?} under {title}");
            assert_eq!(pass(&s).await.joined, joined, "{case}");
            if joined == 0 {
                let found = s.possible_duplicates().await.unwrap();
                assert!(found.books.iter().any(|g| g.book_ids == books), "{case}");
                let at_link = s
                    .link_and_join(books[1], "doi", "10.5555/flag", second)
                    .await
                    .unwrap();
                assert_eq!(at_link.joined, 0, "{case}, at the link");
            }
        }
    }

    /// A fold sync refuses is undone whole, the moves before it included, and nothing deleted.
    #[tokio::test]
    async fn a_refused_join_changes_nothing() {
        let s = synced().await;
        let a = paper(&s, "Middlemarch", Some("9780141439549"), "10.5555/same").await;
        let b = paper(&s, "Romola", Some("9780140434705"), "10.5555/same").await;
        let mut conn = s.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        assert!(
            join_pair(&mut tx, a, b, OnError::Stop)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
        drop(conn);
        for id in [a, b] {
            assert!(s.get_book(id).await.unwrap().is_some());
            assert_eq!(s.list_highlights(id).await.unwrap().len(), 1);
            assert_eq!(s.item_identifiers(id).await.unwrap().len(), 1);
        }
    }

    /// More groups that can never be joined than a pass looks at in one page, or tries, do not
    /// keep a pass from the one group after them that can.
    #[tokio::test]
    async fn groups_that_cannot_be_joined_never_hide_one_that_can() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let unjoinable = PAGE.max(MOST_TRIES) + 40;
        let mut tx = s.pool().begin().await.unwrap();
        for n in 0..unjoinable {
            for side in ["a", "b"] {
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO books (title, isbn_13, created_at, last_modified)
                     VALUES (?1, ?1, 0, 0) RETURNING id",
                )
                .bind(format!("{side}{n:05}"))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
                     VALUES (?, 'doi', ?, 'crossref', 0)",
                )
                .bind(id)
                .bind(format!("10.5555/a{n:05}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            }
        }
        tx.commit().await.unwrap();
        let keep = paper(&s, "Middlemarch", None, "10.5555/z").await;
        paper(&s, "Middlemarch, again", None, "10.5555/z").await;
        let joined = pass(&s).await;
        assert_eq!(joined.joined, 1);
        assert!(joined.remains.contains(&keep));
        assert_eq!(
            scalar(&s, "SELECT count(*) FROM books").await,
            i64::try_from(2 * unjoinable + 1).unwrap()
        );
    }

    /// A fold that fails for another reason than a refusal stops a link, which then leaves
    /// nothing, and is passed over by a sync's pass, which goes on.
    #[tokio::test]
    async fn a_failing_fold_leaves_a_link_undone_and_a_sync_going_on() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let a = paper(&s, "Middlemarch", None, "10.5555/same").await;
        let b = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch, again".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        s.insert_highlight(b, &passage("Marked again."))
            .await
            .unwrap();
        sqlx::query(
            "CREATE TEMP TRIGGER bookmole_fail BEFORE UPDATE OF book_id ON main.highlights
             BEGIN SELECT RAISE(ABORT, 'injected'); END",
        )
        .execute(s.pool())
        .await
        .unwrap();
        assert!(
            s.link_and_join(b, "doi", "10.5555/same", Source::Crossref)
                .await
                .is_err()
        );
        assert!(s.item_identifiers(b).await.unwrap().is_empty(), "no link");

        s.link_item_identifier(b, "doi", "10.5555/same", Source::Crossref)
            .await
            .unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let joined = join(&mut tx, None, OnError::Skip).await.unwrap();
        assert_eq!(joined.joined, 0);
        tx.commit().await.unwrap();
        drop(conn);
        for id in [a, b] {
            assert_eq!(s.list_highlights(id).await.unwrap().len(), 1);
            assert_eq!(s.item_identifiers(id).await.unwrap().len(), 1);
        }
    }

    /// Books the reader gave different values of one field are not joined, and are listed; equal
    /// values the reader gave both are no obstacle.
    #[tokio::test]
    async fn books_the_reader_told_apart_are_not_joined() {
        for (theirs, joins) in [("Middlemarch", true), ("Middlemarch, a study", false)] {
            let s = synced().await;
            let a = paper(&s, "One", None, "10.5555/x").await;
            let b = paper(&s, "Two", None, "10.5555/x").await;
            for (id, title) in [(a, "Middlemarch"), (b, theirs)] {
                s.enrich_book(
                    id,
                    &Book {
                        title: Some(title.into()),
                        ..Default::default()
                    },
                    Some(Source::User),
                )
                .await
                .unwrap();
            }
            assert_eq!(pass(&s).await.joined, usize::from(joins), "{theirs}");
            let listed = s.possible_duplicates().await.unwrap().books;
            assert_eq!(listed.is_empty(), joins, "{theirs}: {listed:?}");
        }
    }

    /// An ISBN-10 the reader gave one book and the ISBN-13 of the same book they gave the other
    /// are one value, and no obstacle.
    #[tokio::test]
    async fn an_isbn_10_and_its_isbn_13_the_reader_gave_are_one_value() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let a = paper(&s, "One", None, "10.5555/x").await;
        let b = paper(&s, "Two", None, "10.5555/x").await;
        for (id, isbn_10, isbn_13) in [
            (a, Some("0141439548"), None),
            (b, None, Some("9780141439549")),
        ] {
            s.enrich_book(
                id,
                &Book {
                    isbn_10: isbn_10.map(Into::into),
                    isbn_13: isbn_13.map(Into::into),
                    ..Default::default()
                },
                Some(Source::User),
            )
            .await
            .unwrap();
        }
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(
            !crate::storage::books::user_values_differ(&mut conn, &[a, b])
                .await
                .unwrap()
        );
        drop(conn);
        assert_eq!(pass(&s).await.joined, 1);
        let book = s.get_book(a).await.unwrap().unwrap();
        assert_eq!(
            (book.isbn_10.as_deref(), book.isbn_13.as_deref()),
            (Some("0141439548"), Some("9780141439549"))
        );
    }

    /// ISBNs are held against each other as the engine reads them: written in any form, two that
    /// name one book are no obstacle, and two that name different books, or one that is not an
    /// ISBN at all, keep the books apart, whoever gave them.
    #[tokio::test]
    async fn isbns_written_in_any_form_join_only_books_they_name_alike() {
        for source in [Some(Source::User), None] {
            for (isbn_10, isbn_13, joins) in [
                ("0-14-143954-8", "978-0-14-043470-5", false),
                ("0141439549", "9780141439549", false),
                ("0141439548", "9780141439549", true),
                ("0-14-143954-8", "978-0-14-143954-9", true),
                ("0141439548", "9780140434705", false),
            ] {
                let s = Storage::connect("sqlite::memory:").await.unwrap();
                let a = paper(&s, "One", None, "10.5555/x").await;
                let b = paper(&s, "Two", None, "10.5555/x").await;
                for (id, ten, thirteen) in [(a, Some(isbn_10), None), (b, None, Some(isbn_13))] {
                    s.enrich_book(
                        id,
                        &Book {
                            isbn_10: ten.map(Into::into),
                            isbn_13: thirteen.map(Into::into),
                            ..Default::default()
                        },
                        source,
                    )
                    .await
                    .unwrap();
                }
                assert_eq!(
                    pass(&s).await.joined,
                    usize::from(joins),
                    "{isbn_10} {isbn_13} {source:?}"
                );
                let listed = s.possible_duplicates().await.unwrap().books;
                assert_eq!(listed.is_empty(), joins, "{isbn_10} {isbn_13}: {listed:?}");
            }
        }
    }

    /// One group with more books that keep failing than a pass tries in a group does not keep
    /// the pass from the group after it.
    #[tokio::test]
    async fn an_oversized_failing_group_does_not_use_up_a_pass() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut tx = s.pool().begin().await.unwrap();
        for n in 0..MOST_TRIES + 5 {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO books (title, created_at, last_modified)
                 VALUES (?, 0, 0) RETURNING id",
            )
            .bind(format!("big{n:05}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
                 VALUES (?, 'doi', '10.5555/big', 'crossref', 0)",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO highlights (book_id, text, identity_hash, created_at)
                 VALUES (?, 'refused', ?, 0)",
            )
            .bind(id)
            .bind(format!("big{n}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        paper(&s, "Middlemarch", None, "10.5555/z").await;
        paper(&s, "Middlemarch, again", None, "10.5555/z").await;
        sqlx::query(
            "CREATE TEMP TRIGGER bookmole_fail BEFORE UPDATE OF book_id ON main.highlights
             WHEN old.text = 'refused'
             BEGIN SELECT RAISE(ABORT, 'injected'); END",
        )
        .execute(s.pool())
        .await
        .unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let joined = join(&mut tx, None, OnError::Skip).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(joined.joined, 1);
    }

    /// A series and its index are one value: the reader's index on one book and their series on
    /// the other differ as a pair.
    #[tokio::test]
    async fn a_pair_of_fields_the_reader_gave_differs_as_one() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let a = paper(&s, "One", None, "10.5555/x").await;
        let b = paper(&s, "Two", None, "10.5555/x").await;
        let series = |name: &str, index: f64| Book {
            series: Some(name.into()),
            series_index: Some(index),
            ..Default::default()
        };
        s.enrich_book(a, &series("Scenes", 1.0), Some(Source::User))
            .await
            .unwrap();
        s.enrich_book(b, &series("Scenes", 2.0), Some(Source::User))
            .await
            .unwrap();
        assert_eq!(pass(&s).await.joined, 0);
    }

    /// Pairs a pass tries and cannot join use up its tries, and the next pass starts after where
    /// it stopped, so a group behind more of them than a pass tries is still reached.
    #[tokio::test]
    async fn pairs_that_keep_failing_take_their_turn_with_the_rest() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let failing = MOST_TRIES + 10;
        let mut tx = s.pool().begin().await.unwrap();
        for n in 0..failing {
            for side in ["a", "b"] {
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO books (title, created_at, last_modified)
                     VALUES (?, 0, 0) RETURNING id",
                )
                .bind(format!("{side}{n:05}"))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
                     VALUES (?, 'doi', ?, 'crossref', 0)",
                )
                .bind(id)
                .bind(format!("10.5555/a{n:05}"))
                .execute(&mut *tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO highlights (book_id, text, identity_hash, created_at)
                     VALUES (?, 'refused', ?, 0)",
                )
                .bind(id)
                .bind(format!("{side}{n}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            }
        }
        tx.commit().await.unwrap();
        paper(&s, "Middlemarch", None, "10.5555/z").await;
        paper(&s, "Middlemarch, again", None, "10.5555/z").await;
        sqlx::query(
            "CREATE TEMP TRIGGER bookmole_fail BEFORE UPDATE OF book_id ON main.highlights
             WHEN old.text = 'refused'
             BEGIN SELECT RAISE(ABORT, 'injected'); END",
        )
        .execute(s.pool())
        .await
        .unwrap();
        let skip = async || {
            let mut conn = s.pool().acquire().await.unwrap();
            let mut tx = conn.begin().await.unwrap();
            let joined = join(&mut tx, None, OnError::Skip).await.unwrap();
            tx.commit().await.unwrap();
            joined.joined
        };
        assert_eq!(
            skip().await,
            0,
            "the tries run out before the group that can join"
        );
        assert_eq!(skip().await, 1, "the next pass goes on from there");
        assert_eq!(skip().await, 0);
        assert_eq!(skip().await, 0, "and wraps round");
    }

    /// One pass joins a chain: one book shares a DOI with a second, which shares an arXiv id
    /// with a third.
    #[tokio::test]
    async fn a_chain_of_shared_identifiers_is_one_book() {
        let s = synced().await;
        let x = paper(&s, "Middlemarch", None, "10.5555/x").await;
        let y = paper(&s, "Middlemarch, preprint", None, "10.5555/x").await;
        let z = paper(&s, "Middlemarch, notes", None, "10.5555/z").await;
        for id in [y, z] {
            s.link_item_identifier(id, "arxiv", "2401.00001", Source::Crossref)
                .await
                .unwrap();
        }
        assert_eq!(pass(&s).await.joined, 2);
        assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 1);
        let remains = scalar(&s, "SELECT id FROM books").await;
        assert!([x, y, z].contains(&remains));
        assert_eq!(s.list_highlights(remains).await.unwrap().len(), 3);
        let held: Vec<String> = s
            .item_identifiers(remains)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.value)
            .collect();
        assert_eq!(held, ["2401.00001", "10.5555/x", "10.5555/z"]);
    }

    /// A value the user gave the book that does not remain wins over a provider's on the book
    /// that does, and keeps its `user` claim; and the other way round.
    #[tokio::test]
    async fn a_join_keeps_what_the_user_gave_either_book() {
        let s = synced().await;
        let older = paper(&s, "Middlemarch", None, "10.5555/x").await;
        let newer = paper(&s, "Middlemarch, preprint", None, "10.5555/x").await;
        s.enrich_book(
            older,
            &Book {
                title: Some("A Study of Provincial Life".into()),
                kind: Some("paper".into()),
                page_count: Some(12),
                ..Default::default()
            },
            Some(Source::OpenLibrary),
        )
        .await
        .unwrap();
        s.enrich_book(
            newer,
            &Book {
                title: Some("Middlemarch".into()),
                kind: Some("book".into()),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();
        s.enrich_book(
            newer,
            &Book {
                page_count: Some(900),
                ..Default::default()
            },
            Some(Source::GoogleBooks),
        )
        .await
        .unwrap();
        assert_eq!(pass(&s).await.joined, 1);
        let book = s.get_book(older).await.unwrap().unwrap();
        assert_eq!(book.title.as_deref(), Some("Middlemarch"));
        assert_eq!(book.kind.as_deref(), Some("book"));
        assert_eq!(
            book.page_count,
            Some(12),
            "neither the user's: the kept book's"
        );
        let sources: Vec<(String, String)> = s
            .field_provenance(older)
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.field, f.source))
            .filter(|(f, _)| ["title", "kind", "page_count"].contains(&f.as_str()))
            .collect();
        assert_eq!(
            sources,
            [
                ("kind".to_string(), "user".to_string()),
                ("page_count".to_string(), "openlibrary".to_string()),
                ("title".to_string(), "user".to_string()),
            ]
        );
    }
}
