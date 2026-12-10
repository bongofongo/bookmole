//! Identifiers of items other than their ISBNs (`item_identifiers`), each stored as its scheme
//! normalises it (`crate::identifiers`), and the ISBNs books share.

use sqlx::{Row, SqliteConnection};

use super::begin;
use super::{Source, Storage, now_unix};
use crate::error::{EngineError, Result};
use crate::identifiers;

/// The wait, in seconds, before a candidate a provider failed on is asked about again, after the
/// first failure; each further one doubles it.
pub const FIRST_RETRY_WAIT: i64 = 60 * 60;
/// The longest a candidate waits to be asked about again: an identifier every provider always fails
/// on is asked about once a month at most.
pub const LONGEST_RETRY_WAIT: i64 = 30 * 24 * 60 * 60;
/// A candidate whose wait is over at the time `now` names: a row from before waits were kept has
/// none, and one due further off than its wait from now was written under a clock since set back.
fn due(now: &str) -> String {
    format!(
        "(c.retry_due IS NULL OR c.retry_due <= {now}
          OR c.retry_due > {now} + coalesce(c.retry_wait, 0))"
    )
}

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

/// A joining identifier held by more than one live book: the books, ascending, with their
/// ISBNs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shared {
    pub scheme: String,
    pub value: String,
    pub books: Vec<i64>,
    /// `(isbn_10, isbn_13)` of each of `books`, in its order.
    pub isbns: Vec<Isbns>,
}

pub(crate) type Isbns = (Option<String>, Option<String>);

/// The scheme an ISBN that books hold in their own columns is listed under among shared
/// identifiers, its value the ISBN's [`isbn_key`]. No scheme of `item_identifiers` has this name.
pub(crate) const ISBN: &str = "isbn";

/// The key one ISBN has in either form however it is spelt: the first twelve digits of its
/// ISBN-13. `None` where `isbn` is no ISBN, a wrong check digit among them.
pub(crate) fn isbn_key(isbn: &str) -> Option<String> {
    let isbn = crate::normalize_isbn(&super::books::isbn_spelling(isbn))?;
    Some(match isbn.len() {
        10 => format!("978{}", &isbn[..9]),
        _ => isbn[..12].to_owned(),
    })
}

#[cfg(test)]
thread_local! {
    /// How many times this thread read the ISBNs of every book ([`shared_isbns`]).
    pub(crate) static ISBN_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The ISBNs ([`isbn_key`]) held by more than one live book, in either column however spelt
/// there and in either form, each as a [`Shared`] of scheme [`ISBN`], in order of key. Reads the
/// ISBNs of every book: once for a pass over the library, never for one book's.
pub(crate) async fn shared_isbns(conn: &mut SqliteConnection) -> Result<Vec<Shared>> {
    #[cfg(test)]
    ISBN_SCANS.with(|n| n.set(n.get() + 1));
    let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT id, isbn_10, isbn_13 FROM books
          WHERE (isbn_10 IS NOT NULL OR isbn_13 IS NOT NULL) AND removed_at IS NULL
          ORDER BY id",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut by_key: std::collections::BTreeMap<String, Shared> = Default::default();
    for (id, isbn_10, isbn_13) in rows {
        for k in keys_of(&isbn_10, &isbn_13) {
            let shared = by_key.entry(k.clone()).or_insert_with(|| Shared {
                scheme: ISBN.to_owned(),
                value: k,
                books: Vec::new(),
                isbns: Vec::new(),
            });
            shared.books.push(id);
            shared.isbns.push((isbn_10.clone(), isbn_13.clone()));
        }
    }
    Ok(by_key.into_values().filter(|s| s.books.len() > 1).collect())
}

/// The keys ([`isbn_key`]) of a book's ISBNs.
fn keys_of(
    isbn_10: &Option<String>,
    isbn_13: &Option<String>,
) -> std::collections::BTreeSet<String> {
    [isbn_10, isbn_13]
        .into_iter()
        .flatten()
        .filter_map(|i| isbn_key(i))
        .collect()
}

/// The live books holding the ISBN whose key is `key`, in either column however spelt there
/// and in either form, as a [`Shared`] of scheme [`ISBN`] however many there are. A lookup of
/// the key's two spellings, its ISBN-13 and, from `978`, its ISBN-10: no other spelling of a
/// valid ISBN has that key.
pub(crate) async fn isbn_key_holders(conn: &mut SqliteConnection, key: &str) -> Result<Shared> {
    let thirteen = (0..=9)
        .map(|d| format!("{key}{d}"))
        .find(|isbn| crate::normalize_isbn(isbn).is_some());
    let spellings: Vec<String> = thirteen
        .iter()
        .flat_map(|t| std::iter::once(t.clone()).chain(super::book_search::isbn13_to_10(t)))
        .collect();
    let mut shared = Shared {
        scheme: ISBN.to_owned(),
        value: key.to_owned(),
        books: Vec::new(),
        isbns: Vec::new(),
    };
    for (id, isbn_10, isbn_13) in
        super::books::books_spelling_isbn(&mut *conn, &spellings, true).await?
    {
        if keys_of(&isbn_10, &isbn_13).contains(key) {
            shared.books.push(id);
            shared.isbns.push((isbn_10, isbn_13));
        }
    }
    Ok(shared)
}

/// The ISBNs `book` holds that another live book holds too, as [`shared_isbns`] lists them: a
/// lookup of each of its own, never a read of every book's.
pub(crate) async fn isbns_shared_by(conn: &mut SqliteConnection, book: i64) -> Result<Vec<Shared>> {
    let held: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT isbn_10, isbn_13 FROM books WHERE id = ? AND removed_at IS NULL")
            .bind(book)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((isbn_10, isbn_13)) = held else {
        return Ok(Vec::new());
    };
    let mut shared = Vec::new();
    for key in keys_of(&isbn_10, &isbn_13) {
        let holders = isbn_key_holders(&mut *conn, &key).await?;
        if holders.books.len() > 1 {
            shared.push(holders);
        }
    }
    Ok(shared)
}

impl Shared {
    /// Whether two of the books carry ISBNs of different books: then none of them is joined.
    pub(crate) fn isbns_conflict(&self) -> bool {
        self.isbns
            .iter()
            .enumerate()
            .any(|(i, a)| self.isbns[i + 1..].iter().any(|b| isbns_differ(a, b)))
    }
}

/// The JSON array of the schemes whose identifiers join, bound where a query names them.
fn joining_json() -> String {
    serde_json::to_string(&identifiers::joining().collect::<Vec<_>>()).unwrap_or_default()
}

/// The sources that confirm an item has an identifier: the reader, and a provider's record of
/// the item itself. Any other source (a file's word, a relation another record names, a source
/// this build does not know) is weak: it never takes over a confirmed row, and only a relation
/// joins, where titles agree.
fn confirming() -> impl Iterator<Item = &'static str> {
    std::iter::once(Source::User)
        .chain(crate::providers::ProviderId::ALL.map(Source::from))
        .map(Source::as_str)
}

/// Whether a row's source confirms the item has the identifier.
pub(crate) fn confirmed(source: &str) -> bool {
    confirming().any(|s| s == source)
}

/// Whether a row's source is a provider's record of the item itself.
pub(crate) fn by_provider_record(source: &str) -> bool {
    source != Source::User.as_str() && confirmed(source)
}

/// Whether a row of `source` may join items: a confirmed one, or a relation, where titles agree.
#[cfg(test)]
fn joins(source: &str) -> bool {
    confirmed(source) || source.ends_with(crate::providers::RELATION_SUFFIX)
}

/// SQL: [`confirmed`] for the source `col`.
pub(crate) fn confirmed_sql(col: &str) -> String {
    let list: Vec<String> = confirming().map(|s| format!("'{s}'")).collect();
    format!("{col} IN ({})", list.join(", "))
}

/// SQL: [`by_provider_record`] for the source `col`.
pub(crate) fn by_provider_record_sql(col: &str) -> String {
    format!(
        "({} AND {col} != '{}')",
        confirmed_sql(col),
        Source::User.as_str()
    )
}

/// SQL: [`identifiers::zotero_joins`] for the row of `item_identifiers` aliased `i` (or none
/// when `i` is empty).
pub(crate) fn zotero_joins_sql(i: &str) -> String {
    let i = if i.is_empty() {
        String::new()
    } else {
        format!("{i}.")
    };
    format!(
        "({i}scheme = 'zotero' AND {i}source = 'zotero'
          AND (substr({i}value, 1, 6) = 'users/' OR substr({i}value, 1, 7) = 'groups/'))"
    )
}

/// SQL: [`joins`] for the source `col`.
pub(crate) fn joins_sql(col: &str) -> String {
    format!(
        "({} OR {col} LIKE '%{}')",
        confirmed_sql(col),
        crate::providers::RELATION_SUFFIX
    )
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
        let mut tx = begin::write(self.pool()).await?;
        let linked = link_in(&mut tx, book_id, scheme, value, source).await?;
        tx.commit().await?;
        Ok(linked)
    }

    /// [`Storage::item_identifiers`] of each of `ids`, read together.
    pub(crate) async fn item_identifiers_of(
        &self,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, Vec<ItemIdentifier>>> {
        let mut out: std::collections::HashMap<i64, Vec<ItemIdentifier>> =
            std::collections::HashMap::new();
        for chunk in ids.chunks(super::IDS_PER_QUERY) {
            let rows = sqlx::query(
                "SELECT book_id, scheme, value, source, created_at FROM item_identifiers
                  WHERE book_id IN (SELECT value FROM json_each(?))
                  ORDER BY book_id, scheme, value",
            )
            .bind(serde_json::to_string(chunk)?)
            .fetch_all(self.pool())
            .await?;
            for r in &rows {
                out.entry(r.try_get("book_id")?)
                    .or_default()
                    .push(ItemIdentifier {
                        scheme: r.try_get("scheme")?,
                        value: r.try_get("value")?,
                        source: r.try_get("source")?,
                        created_at: r.try_get("created_at")?,
                    });
            }
        }
        Ok(out)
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

    /// The books in the library holding the identifier as their own, by a provider's record of
    /// them or the reader's word: not only because a provider's relation names it or a file
    /// declares it. Ascending.
    pub async fn books_holding_own(&self, scheme: &str, value: &str) -> Result<Vec<i64>> {
        let Some(value) = identifiers::normalise(scheme, value) else {
            return Ok(Vec::new());
        };
        Ok(sqlx::query_scalar(&format!(
            "SELECT i.book_id FROM item_identifiers i
              WHERE i.scheme = ? AND i.value = ? AND {} AND {}
              ORDER BY i.book_id",
            confirmed_sql("i.source"),
            super::present_sql("i.book_id")
        ))
        .bind(scheme)
        .bind(value)
        .fetch_all(self.pool())
        .await?)
    }

    /// The books in the library holding the identifier, ascending, each with its row's source
    /// and its title.
    pub(crate) async fn identifier_holders(
        &self,
        scheme: &str,
        value: &str,
    ) -> Result<Vec<(i64, String, Option<String>)>> {
        let Some(value) = identifiers::normalise(scheme, value) else {
            return Ok(Vec::new());
        };
        Ok(sqlx::query_as(&format!(
            "SELECT i.book_id, i.source, b.title FROM item_identifiers i
               JOIN books b ON b.id = i.book_id
              WHERE i.scheme = ? AND i.value = ? AND {}
              ORDER BY i.book_id",
            super::present_sql("i.book_id")
        ))
        .bind(scheme)
        .bind(value)
        .fetch_all(self.pool())
        .await?)
    }

    /// The DOIs and arXiv ids book `book_id` holds, by any row (a relation's names another form of
    /// the work), or waits to ask about, each with those it implies
    /// ([`crate::identify::work_identifiers`]).
    pub(crate) async fn work_identifiers(
        &self,
        book_id: i64,
    ) -> Result<std::collections::BTreeSet<(String, String)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT scheme, value FROM item_identifiers WHERE book_id = ?1
             UNION
             SELECT scheme, value FROM item_candidates WHERE book_id = ?1",
        )
        .bind(book_id)
        .fetch_all(self.pool())
        .await?;
        Ok(crate::identify::work_identifiers(
            rows.iter().map(|(s, v)| (s.as_str(), v.as_str())),
        ))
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

/// An identifier a file names, not yet answered about by a provider (`item_candidates`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemCandidate {
    pub scheme: String,
    pub value: String,
    /// Where in the file it was read.
    pub found_in: String,
}

/// A book's candidates still to ask about, and the titles its file states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingItem {
    pub book_id: i64,
    pub candidates: Vec<ItemCandidate>,
    pub titles: Vec<String>,
}

impl Storage {
    /// Keeps identifiers a file names to ask about later, with the titles the file states. One
    /// already kept for the book is left as it is.
    pub async fn keep_item_candidates(
        &self,
        book_id: i64,
        candidates: &[ItemCandidate],
        titles: &[String],
    ) -> Result<()> {
        let titles = serde_json::to_string(titles)?;
        let mut tx = begin::write(self.pool()).await?;
        for c in candidates {
            sqlx::query(
                "INSERT INTO item_candidates (book_id, scheme, value, found_in, titles)
                 VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT (book_id, scheme, value) DO NOTHING",
            )
            .bind(book_id)
            .bind(&c.scheme)
            .bind(&c.value)
            .bind(&c.found_in)
            .bind(&titles)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// At most `limit` books in the library with candidates to ask about now, those asked about
    /// least recently first, each with only the candidates whose wait is over
    /// ([`Storage::tried_item_candidate`]).
    pub async fn pending_items(&self, limit: usize) -> Result<Vec<PendingItem>> {
        let now = now_unix();
        let books: Vec<i64> = sqlx::query_scalar(&format!(
            "SELECT c.book_id FROM item_candidates c
              WHERE {} AND {}
              GROUP BY c.book_id
              ORDER BY max(coalesce(c.tried_at, 0)), c.book_id
              LIMIT ?2",
            super::present_sql("c.book_id"),
            due("?1")
        ))
        .bind(now)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool())
        .await?;
        let mut out = Vec::with_capacity(books.len());
        for book_id in books {
            out.extend(self.pending_of(book_id, Some(now)).await?);
        }
        Ok(out)
    }

    /// The candidates kept for one book, those asked about least recently first.
    pub async fn item_candidates(&self, book_id: i64) -> Result<Vec<ItemCandidate>> {
        Ok(self
            .pending_of(book_id, None)
            .await?
            .map(|p| p.candidates)
            .unwrap_or_default())
    }

    /// A book's candidates, or with `due`, only those whose wait is over at that time.
    async fn pending_of(&self, book_id: i64, due: Option<i64>) -> Result<Option<PendingItem>> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(&format!(
            "SELECT c.scheme, c.value, c.found_in, c.titles FROM item_candidates c
              WHERE c.book_id = ?1 AND (?2 IS NULL OR {})
              ORDER BY coalesce(c.tried_at, 0), c.rowid",
            self::due("?2")
        ))
        .bind(book_id)
        .bind(due)
        .fetch_all(self.pool())
        .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let titles = serde_json::from_str(&rows[0].3).unwrap_or_default();
        Ok(Some(PendingItem {
            book_id,
            candidates: rows
                .into_iter()
                .map(|(scheme, value, found_in, _)| ItemCandidate {
                    scheme,
                    value,
                    found_in,
                })
                .collect(),
            titles,
        }))
    }

    /// Records that a candidate went unanswered now. Where `failed`, a provider was asked about it
    /// and failed, and the wait before it is asked again doubles, from [`FIRST_RETRY_WAIT`] to
    /// [`LONGEST_RETRY_WAIT`], and runs from now; otherwise none was asked (none's turn was free,
    /// or each that could answer had asked to be left alone or was switched off), and the wait and
    /// its end stay as they were, so a candidate already due stays due. Either way it goes behind
    /// the candidates asked about less recently.
    pub async fn tried_item_candidate(
        &self,
        book_id: i64,
        scheme: &str,
        value: &str,
        failed: bool,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE item_candidates
                SET tried_at = ?1,
                    retry_wait = CASE WHEN ?2 THEN min(max(2 * coalesce(retry_wait, 0), ?3), ?4)
                                      ELSE retry_wait END,
                    retry_due = CASE WHEN ?2 THEN ?1 + min(max(2 * coalesce(retry_wait, 0), ?3), ?4)
                                     ELSE retry_due END
              WHERE book_id = ?5 AND scheme = ?6 AND value = ?7",
        )
        .bind(now_unix())
        .bind(failed)
        .bind(FIRST_RETRY_WAIT)
        .bind(LONGEST_RETRY_WAIT)
        .bind(book_id)
        .bind(scheme)
        .bind(value)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Moves every candidate's last try, and the end of its wait, `secs` into the past, as if that
    /// long had gone by.
    #[cfg(any(test, feature = "internals"))]
    #[doc(hidden)]
    pub async fn age_item_candidates(&self, secs: i64) -> Result<()> {
        sqlx::query(
            "UPDATE item_candidates SET tried_at = tried_at - ?1, retry_due = retry_due - ?1
              WHERE tried_at IS NOT NULL",
        )
        .bind(secs)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// The wait, in seconds, before a candidate is asked about again: `None` where none is set.
    #[cfg(any(test, feature = "internals"))]
    #[doc(hidden)]
    pub async fn item_candidate_wait(
        &self,
        book_id: i64,
        scheme: &str,
        value: &str,
    ) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT retry_wait FROM item_candidates WHERE book_id = ? AND scheme = ? AND value = ?",
        )
        .bind(book_id)
        .bind(scheme)
        .bind(value)
        .fetch_optional(self.pool())
        .await?
        .flatten())
    }

    /// At most `limit` books in the library that no provider or file has given a kind, that
    /// have an EPUB file ([`crate::files::EPUB_FORMATS`]) on this device: in the file store, or
    /// at a path last seen present.
    pub async fn epub_books_without_kind(&self, limit: usize) -> Result<Vec<i64>> {
        let epub = crate::files::EPUB_FORMATS;
        let formats = epub.iter().map(|f| format!("'{f}'")).collect::<Vec<_>>();
        let paths = epub
            .iter()
            .map(|f| format!("lower(p.ref) LIKE '%.{f}'"))
            .collect::<Vec<_>>();
        Ok(sqlx::query_scalar(&format!(
            "SELECT b.id FROM books b
              WHERE b.kind IS NULL AND b.removed_at IS NULL
                AND (EXISTS (SELECT 1 FROM book_files f
                              WHERE f.book_id = b.id AND f.format IN ({}))
                     OR EXISTS (SELECT 1 FROM copies c JOIN copy_places p ON p.copy_id = c.id
                                 WHERE c.book_id = b.id AND p.kind = 'path'
                                   AND p.missing_since IS NULL
                                   AND ({})))
              ORDER BY b.id LIMIT ?",
            formats.join(", "),
            paths.join(" OR ")
        ))
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(self.pool())
        .await?)
    }

    /// Forgets a candidate a provider answered about.
    pub async fn drop_item_candidate(&self, book_id: i64, scheme: &str, value: &str) -> Result<()> {
        sqlx::query("DELETE FROM item_candidates WHERE book_id = ? AND scheme = ? AND value = ?")
            .bind(book_id)
            .bind(scheme)
            .bind(value)
            .execute(self.pool())
            .await?;
        Ok(())
    }
}

/// A fold of `goes` into `stays` gives `stays` the candidates `goes` had.
pub(super) async fn repoint_candidates(
    conn: &mut SqliteConnection,
    goes: i64,
    stays: i64,
) -> Result<()> {
    sqlx::query("UPDATE OR IGNORE item_candidates SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM item_candidates WHERE book_id = ?")
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub(crate) async fn link_in(
    conn: &mut SqliteConnection,
    book_id: i64,
    scheme: &str,
    value: &str,
    source: Source,
) -> Result<Vec<(&'static str, String)>> {
    link_in_as(conn, book_id, scheme, value, source.as_str()).await
}

/// [`link_in`] with the source as written: a provider's relation source
/// ([`crate::providers::relation_source`]) included. An identifier a book holds only by a
/// relation or a file's word takes the source of any later link that is [`confirmed`], which is
/// how the reader or a provider's record of the item confirms it.
pub(crate) async fn link_in_as(
    conn: &mut SqliteConnection,
    book_id: i64,
    scheme: &str,
    value: &str,
    source: &str,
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
        sqlx::query(&format!(
            "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (book_id, scheme, value) DO UPDATE SET source = excluded.source
              WHERE NOT {} AND {}",
            confirmed_sql("item_identifiers.source"),
            confirmed_sql("excluded.source")
        ))
        .bind(book_id)
        .bind(scheme)
        .bind(value)
        .bind(source)
        .bind(now)
        .execute(&mut *conn)
        .await?;
    }
    Ok(all)
}

/// Joining identifiers held by more than one live book by a source that joins, and of `isbns`
/// (as [`shared_isbns`] lists them, read once for the pass), at most `limit` of them, in order
/// of scheme and value, starting after `after`. With `only`, just the identifiers that book
/// holds; `isbns` are then that book's ([`isbns_shared_by`]).
pub(crate) async fn shared(
    conn: &mut SqliteConnection,
    only: Option<i64>,
    after: Option<(&str, &str)>,
    limit: usize,
    isbns: &[Shared],
) -> Result<Vec<Shared>> {
    let mine = if only.is_some() {
        "AND (i.scheme, i.value) IN (SELECT scheme, value FROM item_identifiers WHERE book_id = ?2)"
    } else {
        "AND ?2 IS NULL"
    };
    let joins = joins_sql("i.source");
    let zotero = zotero_joins_sql("i");
    let rows: Vec<(String, String, String)> = sqlx::query_as(&format!(
        "SELECT scheme, value, json_group_array(json_array(book_id, isbn_10, isbn_13)) FROM (
            SELECT i.scheme, i.value, i.book_id, b.isbn_10, b.isbn_13 FROM item_identifiers i
              JOIN books b ON b.id = i.book_id
             WHERE b.removed_at IS NULL
               AND (({joins} AND i.scheme IN (SELECT value FROM json_each(?1))) OR {zotero})
               {mine}
               AND (?3 IS NULL OR (i.scheme, i.value) > (?3, ?4))
             ORDER BY i.scheme, i.value, i.book_id)
          GROUP BY scheme, value HAVING count(*) > 1
          ORDER BY scheme, value LIMIT ?5"
    ))
    .bind(joining_json())
    .bind(only)
    .bind(after.map(|a| a.0))
    .bind(after.map(|a| a.1))
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(&mut *conn)
    .await?;
    let mut page = rows
        .into_iter()
        .map(|(scheme, value, members)| {
            let mut members: Vec<(i64, Option<String>, Option<String>)> =
                serde_json::from_str(&members)?;
            members.sort_by_key(|m| m.0);
            Ok(Shared {
                scheme,
                value,
                books: members.iter().map(|m| m.0).collect(),
                isbns: members
                    .into_iter()
                    .map(|(_, i10, i13)| (i10, i13))
                    .collect(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    page.extend(
        isbns
            .iter()
            .filter(|s| after.is_none_or(|(a, v)| (s.scheme.as_str(), s.value.as_str()) > (a, v)))
            .take(limit)
            .cloned(),
    );
    page.sort_by(|a, b| (&a.scheme, &a.value).cmp(&(&b.scheme, &b.value)));
    page.truncate(limit);
    Ok(page)
}

/// Whether two books each carry an ISBN and the ISBNs name different books. Each ISBN of one is
/// held against each of the other: two are one book when both normalise ([`crate::normalize_isbn`])
/// to one ISBN-13, the ISBN-10 of a book and its ISBN-13 included, or are written alike; any other
/// two, one that does not normalise among them, are different books.
pub(crate) fn isbns_differ(a: &Isbns, b: &Isbns) -> bool {
    let as_13 = |isbn: &str| {
        crate::normalize_isbn(isbn).and_then(|n| match n.len() {
            10 => crate::isbn10_to_13(&n),
            _ => Some(n),
        })
    };
    let same = |x: &str, y: &str| x == y || as_13(x).is_some_and(|x13| Some(x13) == as_13(y));
    let held = |(i10, i13): &Isbns| {
        [i10.clone(), i13.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
    };
    let (of_a, of_b) = (held(a), held(b));
    of_a.iter().any(|x| of_b.iter().any(|y| !same(x, y)))
}

/// A fold of `goes` into `stays` gives `stays` the identifiers `goes` had; one both hold stays
/// once.
pub(super) async fn repoint(conn: &mut SqliteConnection, goes: i64, stays: i64) -> Result<()> {
    // One both hold keeps the stronger word for it: a relation's or a file's gives way to a
    // confirmed one, and the reader's to a provider's record, which joins whatever the titles.
    sqlx::query(&format!(
        "UPDATE item_identifiers AS s
            SET source = (SELECT g.source FROM item_identifiers g
                           WHERE g.book_id = ?2 AND g.scheme = s.scheme AND g.value = s.value)
          WHERE s.book_id = ?1
            AND EXISTS (SELECT 1 FROM item_identifiers g
                         WHERE g.book_id = ?2 AND g.scheme = s.scheme AND g.value = s.value
                           AND ((NOT {} AND {}) OR (NOT {} AND {})))",
        confirmed_sql("s.source"),
        confirmed_sql("g.source"),
        by_provider_record_sql("s.source"),
        by_provider_record_sql("g.source"),
    ))
    .bind(stays)
    .bind(goes)
    .execute(&mut *conn)
    .await?;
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

    /// A book with an EPUB whose kind the reader cleared before the reader's layer, when the
    /// clearing emptied the kind itself, is given the file's kind once, behind the clearing,
    /// and selected no more: it never keeps another book from its turn.
    #[tokio::test]
    async fn a_kind_cleared_before_the_readers_layer_is_filled_once_behind_the_clearing() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let cleared = book(&s, "Middlemarch", None).await;
        let other = book(&s, "Romola", None).await;
        for (id, sha) in [(cleared, "a"), (other, "b")] {
            s.add_book_file(&crate::storage::BookFile {
                sha256: sha.repeat(64),
                book_id: id,
                format: "epub".into(),
                original_name: None,
                size: 1,
                added_at: 0,
            })
            .await
            .unwrap();
        }
        for sql in [
            "INSERT INTO field_provenance (book_id, field, source, fetched_at)
             VALUES (?1, 'kind', 'user', 100)",
            "INSERT INTO item_reader_values (book_id, field, value, set_at)
             VALUES (?1, 'kind', '', 100000)",
        ] {
            sqlx::query(sql)
                .bind(cleared)
                .execute(s.pool())
                .await
                .unwrap();
        }
        let epub = Book {
            kind: Some("book".into()),
            ..Default::default()
        };
        let mut turns = Vec::new();
        for _ in 0..3 {
            let due = s.epub_books_without_kind(1).await.unwrap();
            for &id in &due {
                s.fill_book(id, &epub, Some(Source::Epub)).await.unwrap();
            }
            turns.push(due);
        }
        assert_eq!(turns, [vec![cleared], vec![other], vec![]]);
        let got = s.get_book(cleared).await.unwrap().unwrap();
        assert_eq!(
            (got.shown_kind(), got.kind.as_deref()),
            (None, Some("book"))
        );
        assert_eq!(
            s.field_source(cleared, "kind").await.unwrap().as_deref(),
            Some("user")
        );
    }

    /// A book whose kind the reader gave before the reader's layer, the kind given back: its
    /// file's kind is filled in, and a book merged with it brings a provider's kind, whichever
    /// book stays.
    #[tokio::test]
    async fn a_kind_given_before_the_readers_layer_and_given_back_takes_the_providers() {
        for into_legacy in [true, false] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let legacy = book(&s, "Middlemarch", None).await;
            let filed = book(&s, "Romola", None).await;
            let provided = s
                .upsert_book(
                    &Book {
                        title: Some("Middlemarch".into()),
                        kind: Some("article-journal".into()),
                        ..Default::default()
                    },
                    Some(Source::Crossref),
                )
                .await
                .unwrap();
            // As the reader's layer found them: the reader's kind in `books.kind` under a
            // `user` claim, and the say back-filled from it.
            for id in [legacy, filed] {
                for sql in [
                    "UPDATE books SET kind = 'essay' WHERE id = ?1",
                    "INSERT INTO field_provenance (book_id, field, source, fetched_at)
                     VALUES (?1, 'kind', 'user', 100)",
                    "INSERT INTO item_reader_values (book_id, field, value, set_at)
                     VALUES (?1, 'kind', 'essay', 100000)",
                ] {
                    sqlx::query(sql).bind(id).execute(s.pool()).await.unwrap();
                }
            }
            s.add_book_file(&crate::storage::BookFile {
                sha256: "a".repeat(64),
                book_id: filed,
                format: "epub".into(),
                original_name: None,
                size: 1,
                added_at: 0,
            })
            .await
            .unwrap();
            for id in [legacy, filed] {
                assert_eq!(
                    s.get_book(id).await.unwrap().unwrap().shown_kind(),
                    Some("essay")
                );
                assert!(s.reset_item_kind(id).await.unwrap());
                assert_eq!(s.get_book(id).await.unwrap().unwrap().shown_kind(), None);
            }

            assert_eq!(s.epub_books_without_kind(10).await.unwrap(), [filed]);
            let epub = Book {
                kind: Some("book".into()),
                ..Default::default()
            };
            s.fill_book(filed, &epub, Some(Source::Epub)).await.unwrap();
            assert_eq!(
                s.get_book(filed).await.unwrap().unwrap().shown_kind(),
                Some("book")
            );

            let (src, dst) = if into_legacy {
                (provided, legacy)
            } else {
                (legacy, provided)
            };
            let remains = s.merge_books(src, dst).await.unwrap().remains;
            let got = s.get_book(remains).await.unwrap().unwrap();
            assert_eq!(
                (got.shown_kind(), got.reader_kind.as_deref()),
                (Some("article-journal"), None),
                "merged into the legacy book: {into_legacy}"
            );
            assert_eq!(
                s.field_source(remains, "kind").await.unwrap().as_deref(),
                Some("crossref"),
                "merged into the legacy book: {into_legacy}"
            );
        }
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

    /// A value as stored is found, and taken back, by that value: normalising it again keeps it.
    #[tokio::test]
    async fn a_stored_value_finds_its_book() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch", None).await;
        s.link_item_identifier(id, "doi", "10.5555/a%2541", Source::User)
            .await
            .unwrap();
        let stored = s.item_identifiers(id).await.unwrap().remove(0).value;
        assert_eq!(s.books_for_identifier("doi", &stored).await.unwrap(), [id]);
        s.link_item_identifier(id, "doi", &stored, Source::User)
            .await
            .unwrap();
        assert_eq!(s.item_identifiers(id).await.unwrap().len(), 1);
        assert!(s.unlink_item_identifier(id, "doi", &stored).await.unwrap());
    }

    #[tokio::test]
    async fn which_zotero_items_join_is_said_once_in_rust_and_sql() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let sql = format!(
            "SELECT {} FROM (SELECT 'zotero' AS scheme, ? AS source, ? AS value)",
            zotero_joins_sql("")
        );
        for (source, value) in [
            ("zotero", "users/475425/items/ABCD2345"),
            ("zotero", "groups/12345/items/ABCD2345"),
            ("zotero", "library/items/ABCD2345"),
            ("user", "users/475425/items/ABCD2345"),
            ("zotero", "users"),
        ] {
            let joins: bool = sqlx::query_scalar(&sql)
                .bind(source)
                .bind(value)
                .fetch_one(s.pool())
                .await
                .unwrap();
            assert_eq!(
                joins,
                crate::identifiers::zotero_joins(source, value),
                "{source} {value}"
            );
        }
    }

    #[tokio::test]
    async fn which_sources_confirm_and_join_is_said_once_in_rust_and_sql() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let sql = format!(
            "SELECT {}, {}, {} FROM (SELECT ? AS src)",
            confirmed_sql("src"),
            joins_sql("src"),
            by_provider_record_sql("src")
        );
        for (source, confirms, joining) in [
            ("user", true, true),
            ("crossref", true, true),
            ("arxiv", true, true),
            ("openlibrary", true, true),
            ("googlebooks", true, true),
            ("pdf", false, false),
            ("epub", false, false),
            ("calibre", false, false),
            ("koreader", false, false),
            ("goodreads", false, false),
            ("a-source-from-a-newer-build", false, false),
            ("crossref-relation", false, true),
        ] {
            let (c, j, r): (bool, bool, bool) = sqlx::query_as(&sql)
                .bind(source)
                .fetch_one(s.pool())
                .await
                .unwrap();
            assert_eq!(
                (confirmed(source), joins(source)),
                (confirms, joining),
                "{source}"
            );
            assert_eq!((c, j), (confirms, joining), "{source} in SQL");
            let record = confirms && source != "user";
            assert_eq!(
                (by_provider_record(source), r),
                (record, record),
                "{source}"
            );
        }
    }

    /// More candidates than one call asks about take their turns: those never asked come first.
    #[tokio::test]
    async fn candidates_asked_least_recently_come_first() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch", None).await;
        let kept: Vec<ItemCandidate> = (1..=5)
            .map(|n| ItemCandidate {
                scheme: "doi".into(),
                value: format!("10.5555/own.{n}"),
                found_in: "xmp".into(),
            })
            .collect();
        s.keep_item_candidates(id, &kept, &["Middlemarch".into()])
            .await
            .unwrap();
        for c in &kept[..4] {
            s.tried_item_candidate(id, &c.scheme, &c.value, false)
                .await
                .unwrap();
        }
        let pending = s.pending_items(16).await.unwrap();
        assert_eq!(pending[0].candidates[0].value, "10.5555/own.5");
        assert_eq!(pending[0].candidates.len(), 5);
    }

    /// A candidate a provider failed on waits out its hour; another of the same book, which no
    /// provider was asked about, is asked about meanwhile.
    #[tokio::test]
    async fn a_candidate_waits_after_a_failure_and_its_neighbour_does_not() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch", None).await;
        let kept: Vec<ItemCandidate> = (1..=2)
            .map(|n| ItemCandidate {
                scheme: "doi".into(),
                value: format!("10.5555/own.{n}"),
                found_in: "xmp".into(),
            })
            .collect();
        s.keep_item_candidates(id, &kept, &["Middlemarch".into()])
            .await
            .unwrap();
        s.tried_item_candidate(id, "doi", "10.5555/own.1", true)
            .await
            .unwrap();
        s.tried_item_candidate(id, "doi", "10.5555/own.2", false)
            .await
            .unwrap();
        let due = |s: &Storage| {
            let s = s.clone();
            async move {
                s.pending_items(16)
                    .await
                    .unwrap()
                    .into_iter()
                    .flat_map(|p| p.candidates)
                    .map(|c| c.value)
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(due(&s).await, ["10.5555/own.2"]);
        assert_eq!(s.item_candidates(id).await.unwrap().len(), 2, "both kept");
        assert_eq!(
            s.item_candidate_wait(id, "doi", "10.5555/own.2")
                .await
                .unwrap(),
            None
        );

        s.age_item_candidates(FIRST_RETRY_WAIT - 60).await.unwrap();
        assert_eq!(due(&s).await, ["10.5555/own.2"]);
        s.age_item_candidates(60).await.unwrap();
        assert_eq!(due(&s).await.len(), 2);

        s.tried_item_candidate(id, "doi", "10.5555/own.1", true)
            .await
            .unwrap();
        assert_eq!(
            s.item_candidate_wait(id, "doi", "10.5555/own.1")
                .await
                .unwrap(),
            Some(2 * FIRST_RETRY_WAIT)
        );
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
        assert!(
            shared(&mut conn, None, None, 10, &[])
                .await
                .unwrap()
                .is_empty()
        );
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
        let found = shared(&mut conn, None, None, 10, &[]).await.unwrap();
        assert_eq!(
            found,
            [Shared {
                scheme: "doi".into(),
                value: "10.5555/x".into(),
                books: vec![a, b],
                isbns: vec![(None, None), (None, None)],
            }]
        );
        assert_eq!(
            shared(&mut conn, Some(a), None, 10, &[]).await.unwrap(),
            found
        );
        assert!(
            shared(&mut conn, None, Some(("doi", "10.5555/x")), 10, &[])
                .await
                .unwrap()
                .is_empty(),
            "a page starts after the cursor"
        );
        assert!(
            shared(&mut conn, Some(c), None, 10, &[])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            shared(&mut conn, None, None, 0, &[])
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn isbns_differ_only_when_both_name_different_books() {
        let isbns = |i10: Option<&str>, i13: Option<&str>| -> Isbns {
            (i10.map(Into::into), i13.map(Into::into))
        };
        let none = isbns(None, None);
        let thirteen = isbns(None, Some("9780141439549"));
        let ten = isbns(Some("0141439548"), None);
        let other = isbns(None, Some("9780140434705"));
        let hyphenated = isbns(Some("0-14-143954-8"), None);
        let other_hyphenated = isbns(None, Some("978-0-14-043470-5"));
        let bad_check = isbns(Some("0141439549"), None);
        assert!(isbns_differ(&hyphenated, &other_hyphenated));
        assert!(
            isbns_differ(&bad_check, &thirteen),
            "an ISBN that does not normalise"
        );
        assert!(!isbns_differ(&hyphenated, &thirteen));
        assert!(!isbns_differ(
            &hyphenated,
            &isbns(None, Some("978-0-14-143954-9"))
        ));
        assert!(!isbns_differ(&bad_check, &bad_check), "written alike");
        assert!(!isbns_differ(&none, &thirteen));
        assert!(!isbns_differ(&thirteen, &ten));
        assert!(isbns_differ(&thirteen, &other));
        assert!(isbns_differ(&ten, &other));
        let group = |isbns: Vec<Isbns>| Shared {
            scheme: "doi".into(),
            value: "10.5555/x".into(),
            books: (1..=isbns.len() as i64).collect(),
            isbns,
        };
        assert!(!group(vec![none.clone(), thirteen.clone(), ten.clone()]).isbns_conflict());
        assert!(group(vec![thirteen, none, other]).isbns_conflict());
    }
}
