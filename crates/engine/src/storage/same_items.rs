//! Two items holding the same identifier of a scheme that joins (a DOI, an arXiv id) are one item,
//! and so are two books holding one ISBN, in either form however spelt, whose titles agree.
//! Each such pair of books in the library is folded as a reader's fold is ([`fold_books`]), with
//! two differences: a value the user gave either book wins, and where sync refuses to declare
//! the two one record the fold is undone and nothing is deleted. It is tried again by a later
//! pass. In a library that syncs every device then holds one book with everything of both.
//!
//! Where two of the books sharing an identifier carry ISBNs of different books, none of them is
//! joined: they stay apart and are listed as possible duplicates.

use std::collections::BTreeSet;

use sqlx::SqliteConnection;

use super::begin;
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
/// Most groups one pass passes over, unjoined and untried: a group whose books carry
/// different ISBNs, or whose titles disagree. The next pass goes on after the last of them.
pub(crate) const MOST_PASSED_OVER: usize = 1024;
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
    /// Each book folded away and the book it was folded into, in the order made.
    pub folds: Vec<(i64, i64)>,
}

impl Joined {
    /// The book that remains of `id`: itself, or the book it was folded into.
    pub(crate) fn remaining(&self, id: i64) -> i64 {
        self.folds
            .iter()
            .fold(id, |at, &(goes, stays)| if goes == at { stays } else { at })
    }
}

/// A shared identifier, as `(scheme, value)`.
type Key = (String, String);

/// Joins, in the caller's transaction, each pair of books in the library sharing a joining
/// identifier; with `only`, just the identifiers that book holds. Groups that cannot be joined
/// are passed over without counting towards [`MOST_TRIES`], so they never hide one that can,
/// up to [`MOST_PASSED_OVER`] of them. A whole-library pass starts after the identifier the
/// last one stopped at and wraps round once, so pairs tried and refused take their turn with
/// the rest. The ISBNs of every book are read once for a whole-library pass and never for
/// `only`'s, whose own are looked up.
pub(crate) async fn join(
    conn: &mut SqliteConnection,
    only: Option<i64>,
    on_error: OnError,
) -> Result<Joined> {
    let mut pass = Pass {
        done: Joined::default(),
        tries: 0,
        passed: 0,
        survivors: None,
        on_error,
    };
    let isbns = match only {
        Some(book) => identifiers::isbns_shared_by(&mut *conn, book).await?,
        None => identifiers::shared_isbns(&mut *conn).await?,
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
        let page = identifiers::shared(&mut *conn, only, from, PAGE, &isbns).await?;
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
    /// Groups passed over ([`MOST_PASSED_OVER`]).
    passed: usize,
    survivors: Option<Survivors>,
    on_error: OnError,
}

impl Pass {
    /// Joins the books sharing `listed`'s identifier where they may be joined. False when the
    /// pass reached a cap before finishing the group.
    async fn group(&mut self, conn: &mut SqliteConnection, listed: &Shared) -> Result<bool> {
        if self.passed >= MOST_PASSED_OVER {
            return Ok(false);
        }
        // ISBNs are only ever added by a join, so a group in conflict stays in conflict.
        if listed.isbns_conflict() {
            self.passed += 1;
            return Ok(true);
        }
        // Read again: a join earlier in this pass may have moved or merged its books.
        let group = holders(conn, &listed.scheme, &listed.value).await?;
        if group.books.len() < 2
            || group.isbns_conflict()
            || super::books::user_values_differ(conn, &group.books).await?
            || zotero_libraries_differ(conn, &group.books).await?
        {
            self.passed += 1;
            return Ok(true);
        }
        if self.survivors.is_none() {
            self.survivors = Some(Survivors::of(&mut *conn).await?);
        }
        let Some(survivors) = &self.survivors else {
            return Ok(true);
        };
        let members = members(conn, survivors, &group).await?;
        let mut tried = 0;
        for item in plan(&members, reader_titles_agree) {
            for (keep, other) in item {
                if tried >= MOST_TRIES_PER_GROUP {
                    return Ok(true);
                }
                if self.done.joined >= MOST_JOINS || self.tries >= MOST_TRIES {
                    return Ok(false);
                }
                tried += 1;
                self.tries += 1;
                let Some(report) = join_pair(conn, keep, other, self.on_error).await? else {
                    // The item's later joins assumed this one; they wait for a later pass.
                    break;
                };
                self.done.joined += 1;
                self.done.remains.remove(&keep);
                self.done.remains.remove(&other);
                self.done.remains.insert(report.remains);
                let goes = if report.remains == keep { other } else { keep };
                self.done.folds.push((goes, report.remains));
                self.done.orphaned_covers.extend(report.orphaned_cover);
            }
        }
        if tried == 0 {
            self.passed += 1;
        }
        Ok(true)
    }
}

/// A live book holding a shared identifier, as the pass weighs it.
struct Member {
    id: i64,
    by_record: bool,
    title: Option<String>,
}

/// The live books holding `group`'s identifier by a source that joins, `group` as [`holders`]
/// read it, in the order survivors are chosen: the first of any two remains.
async fn members(
    conn: &mut SqliteConnection,
    survivors: &Survivors,
    group: &Shared,
) -> Result<Vec<Member>> {
    let (scheme, value) = (&group.scheme, &group.value);
    // Books sharing an ISBN are one item only where their titles agree, whoever gave it.
    let rows: Vec<(i64, bool, Option<String>)> = if scheme == identifiers::ISBN {
        sqlx::query_as(
            "SELECT id, 0, title FROM books WHERE id IN (SELECT value FROM json_each(?))
              ORDER BY id",
        )
        .bind(serde_json::to_string(&group.books)?)
        .fetch_all(&mut *conn)
        .await?
    } else {
        sqlx::query_as(&format!(
            "SELECT b.id, {}, b.title FROM item_identifiers i JOIN books b ON b.id = i.book_id
              WHERE i.scheme = ? AND i.value = ? AND b.removed_at IS NULL AND ({} OR {})
              ORDER BY b.id",
            identifiers::by_provider_record_sql("i.source"),
            identifiers::joins_sql("i.source"),
            identifiers::zotero_joins_sql("i")
        ))
        .bind(scheme)
        .bind(value)
        .fetch_all(&mut *conn)
        .await?
    };
    let mut ranked = Vec::with_capacity(rows.len());
    for (id, by_record, title) in rows {
        let rank = survivors.rank(conn, "books", id).await?;
        ranked.push((
            rank,
            Member {
                id,
                by_record,
                title,
            },
        ));
    }
    ranked.sort_by_key(|r| r.0);
    Ok(ranked.into_iter().map(|(_, m)| m).collect())
}

/// Whether two titles agree where one of the books holds the identifier by the reader's link or
/// a relation: compared whole, a subtitle counting, as an identifier a file does not declare is.
fn reader_titles_agree(a: &Member, b: &Member) -> bool {
    match (&a.title, &b.title) {
        (Some(x), Some(y)) => crate::identify::titles_agree_as(x, y, false),
        _ => false,
    }
}

/// The joins to make, as `(keep, other)`, decided from the members as they stand so that no
/// order of arrival changes the outcome. Books holding the identifier by providers' records of
/// them are one item whatever their titles (a retitled book is still the item). A book the
/// reader linked joins a member whose title agrees with its own, and with what that member is
/// joined to; but where that would make one item of two reader-linked books whose titles do not
/// agree, none of that item's reader-linked books joins. A join cannot be undone; what stays
/// apart is listed as possible duplicates, for the reader to merge.
///
/// Each item's joins come as `(keep, other)` in the order to make them: its records into the
/// first of them, then each other member into what the item is by then. The first of any two
/// in survivor order remains.
fn plan(members: &[Member], agree: impl Fn(&Member, &Member) -> bool) -> Vec<Vec<(i64, i64)>> {
    let n = members.len();
    let linked = |i: usize, j: usize, readers: bool| {
        let (a, b) = (&members[i], &members[j]);
        if a.by_record && b.by_record {
            return true;
        }
        readers && agree(a, b)
    };
    let components = |readers: bool| {
        let mut root: Vec<usize> = (0..n).collect();
        fn find(root: &mut [usize], i: usize) -> usize {
            let mut i = i;
            while root[i] != i {
                root[i] = root[root[i]];
                i = root[i];
            }
            i
        }
        for i in 0..n {
            for j in i + 1..n {
                if linked(i, j, readers) {
                    let (ri, rj) = (find(&mut root, i), find(&mut root, j));
                    if ri != rj {
                        root[ri.max(rj)] = ri.min(rj);
                    }
                }
            }
        }
        (0..n).map(|i| find(&mut root, i)).collect::<Vec<_>>()
    };
    let first = components(true);
    let held_apart: BTreeSet<usize> = (0..n)
        .filter(|&i| {
            (0..n).any(|j| {
                i != j
                    && first[i] == first[j]
                    && !members[i].by_record
                    && !members[j].by_record
                    && !agree(&members[i], &members[j])
            })
        })
        .map(|i| first[i])
        .collect();
    let mut root: Vec<usize> = (0..n).collect();
    let records = components(false);
    for i in 0..n {
        root[i] = if held_apart.contains(&first[i]) {
            if members[i].by_record { records[i] } else { i }
        } else {
            first[i]
        };
    }
    let mut items = Vec::new();
    for r in 0..n {
        let of_item: Vec<usize> = (0..n).filter(|&i| root[i] == r).collect();
        if of_item.len() < 2 {
            continue;
        }
        let (records, others): (Vec<usize>, Vec<usize>) =
            of_item.into_iter().partition(|&i| members[i].by_record);
        let mut joins = Vec::new();
        let mut now: Option<usize> = None;
        for i in records.into_iter().chain(others) {
            now = Some(match now {
                None => i,
                // Members come in survivor order: the earlier of the two remains.
                Some(at) if i < at => {
                    joins.push((members[i].id, members[at].id));
                    i
                }
                Some(at) => {
                    joins.push((members[at].id, members[i].id));
                    at
                }
            });
        }
        items.push(joins);
    }
    items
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
    if scheme == identifiers::ISBN {
        return identifiers::isbn_key_holders(&mut *conn, value).await;
    }
    let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(&format!(
        "SELECT b.id, b.isbn_10, b.isbn_13 FROM item_identifiers i
           JOIN books b ON b.id = i.book_id
          WHERE i.scheme = ? AND i.value = ? AND b.removed_at IS NULL AND ({} OR {})
          ORDER BY b.id",
        identifiers::joins_sql("i.source"),
        identifiers::zotero_joins_sql("i")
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

/// Whether `books` hold items of two zotero.org libraries, which no one book holds: what Zotero
/// names in one library is no item of another, whatever else they share.
async fn zotero_libraries_differ(conn: &mut SqliteConnection, books: &[i64]) -> Result<bool> {
    let libraries: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT substr(value, 1, instr(value, '/items/'))) FROM item_identifiers
          WHERE book_id IN (SELECT value FROM json_each(?1)) AND scheme = 'zotero'
            AND (substr(value, 1, 6) = 'users/' OR substr(value, 1, 7) = 'groups/')",
    )
    .bind(serde_json::to_string(books)?)
    .fetch_one(&mut *conn)
    .await?;
    Ok(libraries > 1)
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
        let mut tx = begin::write(self.pool()).await?;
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
    use crate::storage::{BookDuplicates, BooksAlike, NewHighlight, Source, Storage};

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

    #[tokio::test]
    async fn the_references_of_joined_items_name_the_one_that_remains() {
        use crate::refs::RefKind;
        for s in [
            Storage::connect("sqlite::memory:").await.unwrap(),
            synced().await,
        ] {
            let first = paper(&s, "Middlemarch", None, "10.5555/same").await;
            let second = paper(&s, "Middlemarch, again", None, "10.5555/same").await;
            let refs = [
                s.ensure_ref(RefKind::Item, first).await.unwrap(),
                s.ensure_ref(RefKind::Item, second).await.unwrap(),
            ];
            assert_eq!(pass(&s).await.joined, 1);
            for r in refs {
                assert_eq!(
                    s.resolve_ref(Some(RefKind::Item), r).await.unwrap(),
                    Some((RefKind::Item, first))
                );
            }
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

    /// A book the reader linked under another title keeps only itself apart: the books holding
    /// the identifier by providers' records join each other, in whatever order they arrived, and
    /// a second pass changes nothing.
    #[tokio::test]
    async fn a_reader_s_differently_titled_link_leaves_the_records_to_join() {
        let bank = "Bulstrode's Bank and Its Failure";
        let life = "Provincial Life in Middlemarch";
        let orders: [[(Source, &str); 3]; 3] = [
            [
                (Source::User, bank),
                (Source::Crossref, life),
                (Source::Arxiv, life),
            ],
            [
                (Source::Crossref, life),
                (Source::User, bank),
                (Source::Arxiv, life),
            ],
            [
                (Source::Crossref, life),
                (Source::Arxiv, life),
                (Source::User, bank),
            ],
        ];
        for order in orders {
            let s = synced().await;
            let mut reader_s = 0;
            for (source, title) in order {
                let book = Book {
                    title: Some(title.into()),
                    ..Default::default()
                };
                let id = s.upsert_book(&book, None).await.unwrap();
                s.link_item_identifier(id, "doi", "10.5555/flag", source)
                    .await
                    .unwrap();
                if source == Source::User {
                    reader_s = id;
                }
            }
            let case = format!("{order:?}");
            assert_eq!(pass(&s).await.joined, 1, "{case}");
            assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 2, "{case}");
            assert_eq!(pass(&s).await.joined, 0, "{case}: idempotent");
            assert!(s.get_book(reader_s).await.unwrap().is_some(), "{case}");
            let found = s.possible_duplicates().await.unwrap().books;
            assert!(
                found.iter().any(|g| g.book_ids.contains(&reader_s)
                    && g.book_ids.len() == 2
                    && g.alike.contains(&crate::BooksAlike::SameIdentifier)),
                "{case}: {found:?}"
            );
        }
    }

    /// A book the reader linked, once joined with a provider's record of the item, holds the
    /// identifier by that record, and joins a later record whatever its title.
    #[tokio::test]
    async fn a_reader_s_joined_link_holds_by_the_record_it_joined() {
        let life = "Provincial Life in Middlemarch";
        let bank = "Bulstrode's Bank and Its Failure";
        for order in [
            [
                (Source::User, life),
                (Source::Crossref, life),
                (Source::Arxiv, bank),
            ],
            [
                (Source::Crossref, life),
                (Source::User, life),
                (Source::Arxiv, bank),
            ],
        ] {
            let s = synced().await;
            let mut ids = Vec::new();
            for (source, title) in order.iter().take(2) {
                let book = Book {
                    title: Some((*title).into()),
                    ..Default::default()
                };
                let id = s.upsert_book(&book, None).await.unwrap();
                s.link_item_identifier(id, "doi", "10.5555/flag", *source)
                    .await
                    .unwrap();
                ids.push(id);
            }
            pass(&s).await;
            let (source, title) = order[2];
            let book = Book {
                title: Some(title.into()),
                ..Default::default()
            };
            let id = s.upsert_book(&book, None).await.unwrap();
            s.link_item_identifier(id, "doi", "10.5555/flag", source)
                .await
                .unwrap();
            pass(&s).await;
            assert_eq!(
                scalar(&s, "SELECT count(*) FROM books").await,
                1,
                "{order:?}"
            );
        }
    }

    const CHAIN: [&str; 3] = [
        "Middlemarch: A Study of Provincial Life",
        "Middlemarch: Bulstrode's Bank",
        "Middlemarch",
    ];

    /// Every order of three things, by index.
    const ORDERS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];

    /// Two reader-linked books whose titles differ never become one by way of a third whose title
    /// is like each, in whatever order the three were made; nor does a reader's link join a book
    /// whose title is its own without the subtitle.
    #[tokio::test]
    async fn reader_linked_books_under_disagreeing_titles_do_not_join_through_a_third() {
        for third in [Source::User, Source::Crossref] {
            for order in ORDERS {
                let s = synced().await;
                let mut ids = [0; 3];
                for i in order {
                    let source = if i == 2 { third } else { Source::User };
                    let book = Book {
                        title: Some(CHAIN[i].into()),
                        ..Default::default()
                    };
                    ids[i] = s.upsert_book(&book, None).await.unwrap();
                    s.link_item_identifier(ids[i], "doi", "10.5555/chain", source)
                        .await
                        .unwrap();
                }
                let case = format!("{third:?} {order:?}");
                pass(&s).await;
                pass(&s).await;
                assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 3, "{case}");
                let found = s.possible_duplicates().await.unwrap().books;
                assert!(
                    found
                        .iter()
                        .any(|g| ids.iter().all(|id| g.book_ids.contains(id))
                            && g.alike.contains(&crate::BooksAlike::SameIdentifier)),
                    "{case}: {found:?}"
                );
            }
        }
    }

    fn member(id: i64, by_record: bool) -> Member {
        Member {
            id,
            by_record,
            title: None,
        }
    }

    /// Where a reader-linked book is like a second and the second like a third, but the first is
    /// not like the third, the outcome is decided for the three together: none of the
    /// reader-linked books joins, and the records still join each other.
    #[test]
    fn a_chain_of_likeness_joins_no_reader_linked_book() {
        let like = |pairs: &'static [(i64, i64)]| {
            move |a: &Member, b: &Member| {
                pairs
                    .iter()
                    .any(|&(x, y)| (x, y) == (a.id, b.id) || (y, x) == (a.id, b.id))
            }
        };
        let readers = [member(1, false), member(2, false), member(3, false)];
        assert!(plan(&readers, like(&[(1, 3), (2, 3)])).is_empty());
        assert_eq!(
            plan(&readers, like(&[(1, 3), (2, 3), (1, 2)])),
            vec![vec![(1, 2), (1, 3)]]
        );

        let mixed = [
            member(1, false),
            member(2, true),
            member(3, false),
            member(4, true),
        ];
        assert_eq!(plan(&mixed, like(&[(1, 2), (3, 4)])), vec![vec![(2, 4)]]);
        assert_eq!(
            plan(&mixed, like(&[(1, 2), (3, 4), (1, 3)])),
            vec![vec![(2, 4), (1, 2), (1, 3)]],
            "the records first, then the reader's into what they made"
        );
        let apart = [member(1, false), member(2, true), member(3, false)];
        assert_eq!(plan(&apart, like(&[(1, 2)])), vec![vec![(1, 2)]]);
    }

    /// An item's records join first; where one of its joins fails, the rest of that item waits,
    /// so the reader's book never holds a record whose title is not its own while the record of
    /// its own title stays apart.
    #[tokio::test]
    async fn an_item_whose_record_join_fails_joins_nothing_more_this_pass() {
        for fail in [true, false] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let mut ids = Vec::new();
            for (title, source) in [
                ("Provincial Life in Middlemarch", Source::User),
                ("Provincial Life in Middlemarch", Source::Crossref),
                ("Bulstrode's Bank and Its Failure", Source::Arxiv),
            ] {
                let book = Book {
                    title: Some(title.into()),
                    ..Default::default()
                };
                let id = s.upsert_book(&book, None).await.unwrap();
                s.link_item_identifier(id, "doi", "10.5555/held", source)
                    .await
                    .unwrap();
                ids.push(id);
            }
            s.insert_highlight(ids[2], &passage("Marked in the bank."))
                .await
                .unwrap();
            if fail {
                sqlx::query(&format!(
                    "CREATE TEMP TRIGGER bookmole_fail BEFORE UPDATE OF book_id ON main.highlights
                     WHEN old.book_id = {} BEGIN SELECT RAISE(ABORT, 'injected'); END",
                    ids[2]
                ))
                .execute(s.pool())
                .await
                .unwrap();
            }
            let mut conn = s.pool().acquire().await.unwrap();
            let mut tx = conn.begin().await.unwrap();
            let joined = join(&mut tx, None, OnError::Skip).await.unwrap();
            tx.commit().await.unwrap();
            drop(conn);
            if fail {
                assert_eq!(
                    joined.joined, 0,
                    "the record join failed; the reader's waits"
                );
                assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 3);
                assert_eq!(s.list_highlights(ids[2]).await.unwrap().len(), 1);
            } else {
                assert_eq!(joined.joined, 2);
                assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 1);
            }
        }
    }

    /// Known gap: joins made in steps can make one item of two reader-linked books whose titles
    /// differ, which made at once stay apart. The two orders should agree.
    #[tokio::test]
    async fn known_joins_made_in_steps_can_join_reader_links_of_different_titles() {
        let life = "Provincial Life in Middlemarch";
        let bank = "Bulstrode's Bank and Its Failure";
        let add = |s: &Storage, title: &'static str, source: Source| {
            let s = s.clone();
            async move {
                let book = Book {
                    title: Some(title.into()),
                    ..Default::default()
                };
                let id = s.upsert_book(&book, None).await.unwrap();
                s.link_item_identifier(id, "doi", "10.5555/probe", source)
                    .await
                    .unwrap();
            }
        };
        let s = synced().await;
        add(&s, life, Source::Crossref).await;
        add(&s, life, Source::User).await;
        add(&s, bank, Source::User).await;
        add(&s, bank, Source::Arxiv).await;
        pass(&s).await;
        assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 3, "at once");

        let s = synced().await;
        add(&s, life, Source::Crossref).await;
        add(&s, life, Source::User).await;
        pass(&s).await;
        assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 1);
        add(&s, bank, Source::Arxiv).await;
        add(&s, bank, Source::User).await;
        pass(&s).await;
        pass(&s).await;
        assert_eq!(
            scalar(&s, "SELECT count(*) FROM books").await,
            1,
            "in steps"
        );
    }

    /// Known gap: once two records of different titles are one book, a reader's link agreeing only
    /// with the title that did not survive stays apart. It would join had it come first.
    #[tokio::test]
    async fn known_a_reader_s_link_to_the_folded_title_stays_apart() {
        let life = "Provincial Life in Middlemarch";
        let bank = "Bulstrode's Bank and Its Failure";
        let s = synced().await;
        for (source, title) in [(Source::Crossref, life), (Source::Arxiv, bank)] {
            let book = Book {
                title: Some(title.into()),
                ..Default::default()
            };
            let id = s.upsert_book(&book, None).await.unwrap();
            s.link_item_identifier(id, "doi", "10.5555/flag", source)
                .await
                .unwrap();
        }
        pass(&s).await;
        assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 1);
        let kept: String = sqlx::query_scalar("SELECT title FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        let folded = if kept == life { bank } else { life };
        let book = Book {
            title: Some(folded.into()),
            ..Default::default()
        };
        let id = s.upsert_book(&book, None).await.unwrap();
        s.link_item_identifier(id, "doi", "10.5555/flag", Source::User)
            .await
            .unwrap();
        pass(&s).await;
        assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 2);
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
        unjoinable_pairs(&s, unjoinable, true).await;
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

    /// `pairs` pairs of books sharing a DOI that are never joined, the DOIs ordered by `n`: with
    /// `isbns`, a provider's DOI on books whose ISBNs differ; else the reader's on books whose
    /// titles disagree.
    async fn unjoinable_pairs(s: &Storage, pairs: usize, isbns: bool) {
        let (prefix, isbn, source) = if isbns {
            ("a", "?1", "crossref")
        } else {
            ("t", "NULL", "user")
        };
        let mut tx = s.pool().begin().await.unwrap();
        for n in 0..pairs {
            for side in ["a", "b"] {
                let id: i64 = sqlx::query_scalar(&format!(
                    "INSERT INTO books (title, isbn_13, created_at, last_modified)
                     VALUES (?1, {isbn}, 0, 0) RETURNING id"
                ))
                .bind(format!("{side}{n:05}"))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
                     VALUES (?, 'doi', ?, ?, 0)",
                )
                .bind(id)
                .bind(format!("10.5555/{prefix}{n:05}"))
                .bind(source)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
        }
        tx.commit().await.unwrap();
    }

    /// A pass passes over at most [`MOST_PASSED_OVER`] groups that can never be joined, whether
    /// their books carry different ISBNs or their titles disagree, and the next pass goes on
    /// after the last of them, to the group that can.
    #[tokio::test]
    async fn a_pass_passes_over_so_many_groups_and_the_next_goes_on_after_them() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let half = MOST_PASSED_OVER / 2 + 5;
        unjoinable_pairs(&s, half, true).await;
        unjoinable_pairs(&s, half, false).await;
        let keep = paper(&s, "Middlemarch", None, "10.5555/z").await;
        paper(&s, "Middlemarch, again", None, "10.5555/z").await;
        assert_eq!(pass(&s).await.joined, 0);
        let joined = pass(&s).await;
        assert_eq!(joined.joined, 1);
        assert!(joined.remains.contains(&keep));
    }

    /// A pass over a library of many books with ISBNs reads every book's ISBNs once, however many
    /// groups it passes over and pages it reads; linking books one at a time reads them never,
    /// each book's own ISBNs looked up.
    #[tokio::test]
    async fn every_books_isbns_are_read_once_a_pass_and_never_for_a_link() {
        let s = synced().await;
        let isbn = |n: usize| {
            let twelve = format!("978{n:09}");
            let sum: u32 = twelve
                .chars()
                .enumerate()
                .map(|(i, c)| c.to_digit(10).unwrap() * if i % 2 == 0 { 1 } else { 3 })
                .sum();
            format!("{twelve}{}", (10 - sum % 10) % 10)
        };
        // 5,000 books with ISBNs. The first 100 are 50 pairs holding one ISBN, a form each,
        // whose titles disagree; the next 600 are 300 pairs sharing a DOI whose ISBNs differ:
        // more groups than a page, none of which can be joined.
        let mut ids = Vec::new();
        let mut tx = s.pool().begin().await.unwrap();
        for n in 0..5000 {
            let (title, isbn_10, isbn_13) = if n < 100 {
                let thirteen = isbn(n / 2);
                if n % 2 == 0 {
                    (format!("Middlemarch {n}"), None, Some(thirteen))
                } else {
                    let ten = super::super::book_search::isbn13_to_10(&thirteen);
                    (format!("Romola {n}"), ten, None)
                }
            } else {
                (format!("Felix Holt {n}"), None, Some(isbn(n)))
            };
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO books (title, isbn_10, isbn_13, created_at, last_modified)
                 VALUES (?, ?, ?, 0, 0) RETURNING id",
            )
            .bind(title)
            .bind(isbn_10)
            .bind(isbn_13)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            ids.push(id);
        }
        for (n, &id) in ids[100..700].iter().enumerate() {
            sqlx::query(
                "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
                 VALUES (?, 'doi', ?, 'crossref', 0)",
            )
            .bind(id)
            .bind(format!("10.5555/pair.{:03}", n / 2))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let scans = || identifiers::ISBN_SCANS.with(std::cell::Cell::get);

        let mut conn = s.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let shared = identifiers::shared(&mut tx, None, None, usize::MAX, &[])
            .await
            .unwrap()
            .len()
            + identifiers::shared_isbns(&mut tx).await.unwrap().len();
        assert_eq!(shared, 350, "more groups than a page");
        assert!(shared > PAGE);
        let before_pass = scans();
        let joined = join(&mut tx, None, OnError::Stop).await.unwrap();
        tx.commit().await.unwrap();
        drop(conn);
        assert_eq!(joined.joined, 0);
        assert_eq!(
            scans() - before_pass,
            1,
            "one read of every book's ISBNs for a pass"
        );

        let before_links = scans();
        for (n, &id) in ids[..500].iter().enumerate() {
            let linked = s
                .link_and_join(id, "doi", &format!("10.5555/bulk.{n:03}"), Source::Crossref)
                .await
                .unwrap();
            assert_eq!(linked.joined, 0);
        }
        assert_eq!(scans(), before_links, "no link reads every book's ISBNs");
        assert_eq!(scalar(&s, "SELECT count(*) FROM books").await, 5000);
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

    /// Two books holding one ISBN, one in each form however spelt, are one where their titles
    /// agree, whoever gave the ISBNs; where they do not, both stay and are listed as possible
    /// duplicates. A wrong check digit is no ISBN: it lists nothing.
    #[tokio::test]
    async fn books_holding_one_isbn_in_two_forms_are_one_where_their_titles_agree() {
        for source in [None, Some(Source::User)] {
            for (title, isbn_10, joins, listed) in [
                ("Middlemarch", "0141439548", true, false),
                ("Middlemarch", "ISBN: 0-14-143954-8", true, false),
                ("Romola", "0141439548", false, true),
                ("Middlemarch", "0141439549", false, false),
            ] {
                for s in [
                    Storage::connect("sqlite::memory:").await.unwrap(),
                    synced().await,
                ] {
                    let first = s
                        .upsert_book(
                            &Book {
                                title: Some("Middlemarch".into()),
                                isbn_13: Some("9780141439549".into()),
                                ..Default::default()
                            },
                            None,
                        )
                        .await
                        .unwrap();
                    let other = s
                        .upsert_book(
                            &Book {
                                title: Some(title.into()),
                                ..Default::default()
                            },
                            None,
                        )
                        .await
                        .unwrap();
                    s.enrich_book(
                        other,
                        &Book {
                            isbn_10: Some(isbn_10.into()),
                            ..Default::default()
                        },
                        source,
                    )
                    .await
                    .unwrap();
                    let case = format!("{title} {isbn_10} {source:?}");
                    let found = s.possible_duplicates().await.unwrap().books;
                    let shared = vec![BookDuplicates {
                        book_ids: vec![first, other],
                        alike: vec![BooksAlike::SameIdentifier],
                    }];
                    let before = if joins || listed {
                        shared.clone()
                    } else {
                        vec![]
                    };
                    assert_eq!(found, before, "{case}");
                    let joined = pass(&s).await;
                    assert_eq!(joined.joined, usize::from(joins), "{case}");
                    let books = scalar(&s, "SELECT count(*) FROM books").await;
                    assert_eq!(books, if joins { 1 } else { 2 }, "{case}");
                    let found = s.possible_duplicates().await.unwrap().books;
                    assert_eq!(found, if listed { shared } else { vec![] }, "{case}");
                    if let Some(&remains) = joined.remains.first() {
                        let book = s.get_book(remains).await.unwrap().unwrap();
                        assert_eq!(
                            (book.isbn_10.as_deref(), book.isbn_13.as_deref()),
                            (Some(isbn_10), Some("9780141439549")),
                            "{case}"
                        );
                    }
                }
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
        assert_eq!(book.shown_kind(), Some("book"));
        assert_eq!(book.kind.as_deref(), Some("paper"), "the providers' kept");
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
