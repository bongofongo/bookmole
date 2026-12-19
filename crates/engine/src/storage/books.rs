use std::collections::{BTreeSet, HashMap};

use fongo_sync_client::protocol::LibraryId;
use fongo_sync_sqlite::Touched;
use fongo_sync_sqlite::core::Gid;
use sqlx::query::Query;
use sqlx::sqlite::{Sqlite, SqliteArguments, SqliteRow};
use sqlx::{Row, SqliteConnection};
use time::OffsetDateTime;

use super::begin;
use super::copies;
use super::duplicates::DuplicateKind;
use super::field_provenance::{self, Source};
use super::highlights::move_highlight_dependents;
use super::query::{Bind, BookFilter, BookQuery, BookSummary, LibraryScope};
use super::reader_values;
use super::{Storage, now_unix};
use crate::book::{Book, series_index_text};
use crate::copies::NewCopy;
use crate::error::{EngineError, Result};

/// `limit` selects along the sort key in every arm; every arm is an indexed `ORDER BY` except
/// `Progress`,
/// which cannot be indexed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookSort {
    LastModified,
    Title,
    Progress,
    /// By the first author's last name, authorless last; ordered by the write-time `sort_author` key.
    Author,
    /// Newest first, undated last.
    Year,
}

/// What `merge_books` moved from the book it removed to the one that remains; the dropped counts
/// tell a clean merge from one that lost duplicates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// False when `src` was already gone; every other field but `remains` is then zero, so a
    /// repeat merge is a no-op.
    pub src_existed: bool,
    /// The book that remains, holding `dst`'s details: `dst` or `src`, whichever
    /// [`super::survivor`] picks.
    pub remains: i64,
    pub highlights_moved: usize,
    /// Highlights that collided on identity with one on the remaining book; dropped after their
    /// dependents were repointed.
    pub highlights_dropped: usize,
    pub notes_moved: usize,
    /// When both had one open, the older is closed as `abandoned`, not deleted.
    pub readings_moved: usize,
    pub flashcards_moved: usize,
    /// A word both books captured cannot move (`UNIQUE(book_id, word)`).
    pub flashcards_dropped: usize,
    pub device_links_moved: usize,
    /// No `dropped` twin: `book_files` is keyed on the sha256, so a collision cannot occur.
    pub files_moved: usize,
    /// `src`'s cover file when `dst` had its own; now unreferenced, so the caller deletes it.
    pub orphaned_cover: Option<String>,
}

/// The `books` columns plus the reading-state projections of the current reading and the cover
/// metrics.
/// Every column is qualified because `readings` has its own `id`, `created_at` and `last_modified`.
/// What a cover write does to the references of covers sync carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoverRef<'a> {
    Keep,
    /// The reader asked for the URL's cover: both references go, as every device downloads it
    /// again.
    Provider,
    /// The reader chose these bytes; the kernel's reference to them.
    Reader(&'a [u8]),
    /// The bytes were taken from the book's own file or from calibre.
    File(&'a [u8]),
}

/// A book's reader's and file's covers sync carries.
type CoverPair = (Option<Vec<u8>>, Option<Vec<u8>>);

/// For each reference of a cover sync carries, `dst`'s wins and `src`'s fills a gap, as
/// `cover_path` merges.
async fn merged_covers(conn: &mut SqliteConnection, dst: i64, src: i64) -> Result<CoverPair> {
    let mut of = async |id: i64| -> Result<CoverPair> {
        Ok(
            sqlx::query_as("SELECT reader_cover, file_cover FROM books WHERE id = ?")
                .bind(id)
                .fetch_one(&mut *conn)
                .await?,
        )
    };
    let (kept, other) = (of(dst).await?, of(src).await?);
    Ok((kept.0.or(other.0), kept.1.or(other.1)))
}

async fn write_covers(conn: &mut SqliteConnection, id: i64, covers: &CoverPair) -> Result<()> {
    sqlx::query(
        "UPDATE books SET reader_cover = ?1, file_cover = ?2
          WHERE id = ?3 AND (reader_cover IS NOT ?1 OR file_cover IS NOT ?2)",
    )
    .bind(&covers.0)
    .bind(&covers.1)
    .bind(id)
    .execute(conn)
    .await?;
    Ok(())
}

/// The reference of the cover sync carries that a book shows: the reader's, else the file's.
pub(crate) const SHOWN_COVER: &str = "COALESCE(reader_cover, file_cover)";

/// A book that shows a cover sync carries, as this device stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyncedCover {
    pub book_id: i64,
    pub reference: Vec<u8>,
    pub cover_path: Option<String>,
}

pub(super) const BOOK_COLUMNS: &str = "books.id, books.title, books.sort_title, books.authors, \
     books.translators, books.publisher, books.publish_year, books.first_published, books.language, books.isbn_10, \
     books.isbn_13, books.openlibrary_key, books.googlebooks_id, books.cover_url, \
     books.cover_path, books.page_count, books.description, books.first_sentence, \
     books.subjects, books.series, books.series_index, \
     CASE WHEN EXISTS (SELECT 1 FROM field_provenance p \
         WHERE p.book_id = books.id AND p.field = 'kind' AND p.source = 'user') \
         THEN NULL ELSE books.kind END AS kind, \
     (SELECT r.value FROM item_reader_values r \
       WHERE r.book_id = books.id AND r.field = 'kind') AS reader_kind, \
     books.cover_width, books.cover_height, books.cover_accent, books.cover_thumb_path, \
     cur.current_page AS current_page, \
     CASE WHEN cur.status = 'finished' THEN 1 ELSE 0 END AS finished, \
     cur.status AS reading_status, cur.ko_percent AS ko_percent, \
     cur.started_at AS date_started, cur.finished_at AS date_finished, \
     books.created_at, books.last_modified";

/// Joins the current reading (the open one, else the most recent): one definition of "current" for
/// every column.
/// A macro because `concat!` cannot take a `const`, and both drivers (`books`, `readings`) need
/// identical text.
macro_rules! book_current_join {
    () => {
        "LEFT JOIN readings cur ON cur.id = (
         SELECT r.id FROM readings r WHERE r.book_id = books.id
          ORDER BY (r.finished_at IS NULL) DESC,
                   COALESCE(r.started_at, r.created_at) DESC, r.id DESC
          LIMIT 1)"
    };
}
pub(super) use book_current_join;

pub(super) const BOOK_FROM: &str = concat!("FROM books ", book_current_join!());

/// `ORDER BY` for one sort key, ending in `books.id` so every arm is a total order and paging is
/// stable.
/// Each leading term must match its index's expression and collation exactly, or SQLite skips the
/// index.
fn order_by(sort: BookSort) -> &'static str {
    match sort {
        BookSort::LastModified => "books.last_modified DESC, books.id DESC",
        // `COALESCE`: `sort_title` is NULL for a row not yet back-filled, so fall back to the raw title.
        // Must match `idx_books_sort_title`'s expression, `COLLATE NOCASE` included.
        BookSort::Title => {
            "COALESCE(books.sort_title, books.title) COLLATE NOCASE ASC, books.id ASC"
        }
        // A computed ratio across a LEFT JOIN: no index is possible, hence offset paging.
        BookSort::Progress => {
            "CAST(cur.current_page AS REAL) / NULLIF(books.page_count, 0) DESC NULLS LAST, \
             books.id ASC"
        }
        // Undated last, so the NULL placement sits outside the descending reversal.
        BookSort::Year => "books.publish_year DESC NULLS LAST, books.id DESC",
        // Plain BINARY comparison: `sort_author` is a packed key whose `memcmp` order is
        // `names::sort_key`'s, so
        // `COLLATE NOCASE` would break it. Rows not yet back-filled (NULL) sort first.
        BookSort::Author => "books.sort_author ASC, books.id ASC",
    }
}

/// Applies a `Predicate`'s values in the order its clause names them; shared with `readings`.
pub(super) fn bind_all<'q>(
    mut q: Query<'q, Sqlite, SqliteArguments<'q>>,
    binds: &[Bind],
) -> Query<'q, Sqlite, SqliteArguments<'q>> {
    for b in binds {
        q = match b {
            Bind::Text(s) => q.bind(s.clone()),
            Bind::Int(i) => q.bind(*i),
        };
    }
    q
}

pub(super) fn row_to_book(row: &SqliteRow) -> Result<Book> {
    let authors: String = row.try_get("authors")?;
    let translators: String = row.try_get("translators")?;
    let subjects: String = row.try_get("subjects")?;
    let created: i64 = row.try_get("created_at")?;
    let modified: i64 = row.try_get("last_modified")?;
    Ok(Book {
        id: row.try_get("id")?,
        title: row.try_get("title")?,
        sort_title: row.try_get("sort_title")?,
        authors: serde_json::from_str(&authors).unwrap_or_default(),
        translators: serde_json::from_str(&translators).unwrap_or_default(),
        publisher: row.try_get("publisher")?,
        publish_year: row.try_get("publish_year")?,
        first_published: row.try_get("first_published")?,
        language: row.try_get("language")?,
        isbn_10: row.try_get("isbn_10")?,
        isbn_13: row.try_get("isbn_13")?,
        openlibrary_key: row.try_get("openlibrary_key")?,
        googlebooks_id: row.try_get("googlebooks_id")?,
        cover_url: row.try_get("cover_url")?,
        cover_path: row.try_get("cover_path")?,
        page_count: row.try_get("page_count")?,
        description: row.try_get("description")?,
        first_sentence: row.try_get("first_sentence")?,
        subjects: serde_json::from_str(&subjects).unwrap_or_default(),
        series: row.try_get("series")?,
        series_index: row.try_get("series_index")?,
        kind: row.try_get("kind")?,
        reader_kind: row.try_get("reader_kind")?,
        cover_width: row.try_get("cover_width")?,
        cover_height: row.try_get("cover_height")?,
        cover_accent: row.try_get("cover_accent")?,
        cover_thumb_path: row.try_get("cover_thumb_path")?,
        current_page: row.try_get("current_page")?,
        finished: row.try_get::<i64, _>("finished")? != 0,
        reading_status: row.try_get("reading_status")?,
        ko_percent: row.try_get("ko_percent")?,
        date_started: row.try_get("date_started")?,
        date_finished: row.try_get("date_finished")?,
        created_at: OffsetDateTime::from_unix_timestamp(created).ok(),
        last_modified: OffsetDateTime::from_unix_timestamp(modified).ok(),
    })
}

/// How one column merges when a partial record arrives. `title` and the JSON list columns are NOT
/// NULL with
/// an empty sentinel, so `COALESCE` would let an empty value overwrite a real one.
#[derive(Clone, Copy)]
enum Merge {
    NonEmptyText,
    NonEmptyList,
    Coalesce,
}

type Take = fn(&mut Book, &Book);

/// How the federated search merges a column between providers, in memory; `Merge` is the SQL side
/// against a
/// stored row. Every variant but `Local` carries its own `Take`.
#[derive(Clone, Copy)]
enum Federated {
    /// Ours, never a provider's (a derived key, a local path): nothing to merge or attribute.
    Local,
    /// The first provider to speak owns it; a later one fills only a gap.
    Fill(Take),
    /// This source outranks a value already merged in: OpenLibrary for editions, Google Books for
    /// prose.
    Prefer(Source, Take),
    /// Moves with `Rule::pair` and is never taken alone, or a row would say *Dune #2* about another
    /// series.
    WithPair(Take),
}

/// One column's entry in `MERGE_RULES`. `says` must agree with the SQL's own definition of empty,
/// or
/// provenance stamps drift from what is written.
struct Rule {
    col: &'static str,
    merge: Merge,
    says: fn(&Book) -> bool,
    /// Printable text of what the record says; `Some` exactly when `says` is true.
    show: fn(&Book) -> Option<String>,
    /// The column this one only means anything beside (`series`/`series_index`); owning either half
    /// holds both.
    pair: Option<&'static str>,
    federated: Federated,
}

/// The provider no-clobber merge, defined once: `upsert_book`, `enrich_book`, `merge_books` and the
/// provenance stamp all generate from it so they cannot disagree about a column.
/// Records are partial, so a missing value means unknown, unlike a device sidecar's complete state.
/// `sort_title`, `sort_author` and the cover metrics are deliberately absent: each has one writer.
const MERGE_RULES: [Rule; 20] = [
    Rule {
        col: "title",
        merge: Merge::NonEmptyText,
        says: |b| b.title.as_deref().is_some_and(|t| !t.is_empty()),
        show: |b| b.title.clone().filter(|t| !t.is_empty()),
        pair: None,
        federated: Federated::Fill(|d, s| d.title = s.title.clone()),
    },
    Rule {
        col: "authors",
        merge: Merge::NonEmptyList,
        says: |b| !b.authors.is_empty(),
        show: |b| (!b.authors.is_empty()).then(|| b.authors.join(", ")),
        pair: None,
        federated: Federated::Fill(|d, s| d.authors = s.authors.clone()),
    },
    Rule {
        col: "translators",
        merge: Merge::NonEmptyList,
        says: |b| !b.translators.is_empty(),
        show: |b| (!b.translators.is_empty()).then(|| b.translators.join(", ")),
        pair: None,
        federated: Federated::Fill(|d, s| d.translators = s.translators.clone()),
    },
    Rule {
        col: "publisher",
        merge: Merge::Coalesce,
        says: |b| b.publisher.is_some(),
        show: |b| b.publisher.clone(),
        pair: None,
        federated: Federated::Fill(|d, s| d.publisher = s.publisher.clone()),
    },
    Rule {
        col: "publish_year",
        merge: Merge::Coalesce,
        says: |b| b.publish_year.is_some(),
        show: |b| b.publish_year.map(|y| y.to_string()),
        pair: None,
        federated: Federated::Fill(|d, s| d.publish_year = s.publish_year),
    },
    Rule {
        col: "first_published",
        merge: Merge::Coalesce,
        says: |b| b.first_published.is_some(),
        show: |b| b.first_published.map(|y| y.to_string()),
        pair: None,
        // Prefer, not Fill: only OpenLibrary reports the work-level year, and a second source must not
        // displace it.
        federated: Federated::Prefer(Source::OpenLibrary, |d, s| {
            d.first_published = s.first_published
        }),
    },
    Rule {
        col: "language",
        merge: Merge::Coalesce,
        says: |b| b.language.is_some(),
        show: |b| b.language.clone(),
        pair: None,
        federated: Federated::Prefer(Source::GoogleBooks, |d, s| d.language = s.language.clone()),
    },
    Rule {
        col: "isbn_10",
        merge: Merge::Coalesce,
        says: |b| b.isbn_10.is_some(),
        show: |b| b.isbn_10.clone(),
        // Paired with `isbn_13` like `series`: owning one holds both, or two editions' ISBNs mix in one
        // row.
        pair: Some("isbn_13"),
        // Editions are OpenLibrary's; Google's volumes often carry another printing's ISBN.
        federated: Federated::Prefer(Source::OpenLibrary, |d, s| d.isbn_10 = s.isbn_10.clone()),
    },
    Rule {
        col: "isbn_13",
        merge: Merge::Coalesce,
        says: |b| b.isbn_13.is_some(),
        show: |b| b.isbn_13.clone(),
        pair: Some("isbn_10"),
        federated: Federated::Prefer(Source::OpenLibrary, |d, s| d.isbn_13 = s.isbn_13.clone()),
    },
    Rule {
        col: "openlibrary_key",
        merge: Merge::Coalesce,
        says: |b| b.openlibrary_key.is_some(),
        show: |b| b.openlibrary_key.clone(),
        pair: None,
        federated: Federated::Fill(|d, s| d.openlibrary_key = s.openlibrary_key.clone()),
    },
    Rule {
        col: "googlebooks_id",
        merge: Merge::Coalesce,
        says: |b| b.googlebooks_id.is_some(),
        show: |b| b.googlebooks_id.clone(),
        pair: None,
        federated: Federated::Fill(|d, s| d.googlebooks_id = s.googlebooks_id.clone()),
    },
    Rule {
        col: "cover_url",
        merge: Merge::Coalesce,
        says: |b| b.cover_url.is_some(),
        show: |b| b.cover_url.clone(),
        pair: None,
        federated: Federated::Fill(|d, s| d.cover_url = s.cover_url.clone()),
    },
    Rule {
        col: "cover_path",
        merge: Merge::Coalesce,
        says: |b| b.cover_path.is_some(),
        show: |b| b.cover_path.clone(),
        pair: None,
        // Local: written by `download_cover` after any merge, never supplied by a provider.
        federated: Federated::Local,
    },
    Rule {
        col: "page_count",
        merge: Merge::Coalesce,
        says: |b| b.page_count.is_some(),
        show: |b| b.page_count.map(|n| n.to_string()),
        pair: None,
        federated: Federated::Prefer(Source::OpenLibrary, |d, s| d.page_count = s.page_count),
    },
    Rule {
        col: "description",
        merge: Merge::Coalesce,
        says: |b| b.description.is_some(),
        show: |b| b.description.clone(),
        pair: None,
        federated: Federated::Prefer(Source::GoogleBooks, |d, s| {
            d.description = s.description.clone()
        }),
    },
    Rule {
        col: "first_sentence",
        merge: Merge::Coalesce,
        says: |b| b.first_sentence.is_some(),
        show: |b| b.first_sentence.clone(),
        pair: None,
        federated: Federated::Fill(|d, s| d.first_sentence = s.first_sentence.clone()),
    },
    Rule {
        // A non-empty list replaces the stored set whole; `[]` means "record is silent", not "no subjects".
        // Not a union: source vocabularies differ and provenance holds one source per field.
        col: "subjects",
        merge: Merge::NonEmptyList,
        says: |b| !b.subjects.is_empty(),
        show: |b| (!b.subjects.is_empty()).then(|| b.subjects.join(", ")),
        pair: None,
        federated: Federated::Fill(|d, s| d.subjects = s.subjects.clone()),
    },
    Rule {
        col: "series",
        merge: Merge::Coalesce,
        says: |b| b.series.is_some(),
        show: |b| b.series.clone(),
        pair: Some("series_index"),
        federated: Federated::Fill(|d, s| d.series = s.series.clone()),
    },
    Rule {
        // Fractional: novellas are 0.5.
        col: "series_index",
        merge: Merge::Coalesce,
        says: |b| b.series_index.is_some(),
        show: |b| b.series_index.map(|n| format!("#{}", series_index_text(n))),
        pair: Some("series"),
        // Assigned unconditionally so a stale index clears, even when the provider has none; only a present
        // value is claimed.
        federated: Federated::WithPair(|d, s| d.series_index = s.series_index),
    },
    Rule {
        // Normalised as bound: text that normalises to nothing says nothing.
        col: "kind",
        merge: Merge::Coalesce,
        says: |b| b.kind.as_deref().and_then(crate::kinds::stored).is_some(),
        show: |b| b.kind.as_deref().and_then(crate::kinds::stored),
        pair: None,
        federated: Federated::Fill(|d, s| d.kind = s.kind.clone()),
    },
];

pub(crate) fn merge_columns() -> impl Iterator<Item = &'static str> {
    MERGE_RULES.iter().map(|r| r.col)
}

/// The columns a provider can supply, so a provider claim may name them; `Local` ones are ours.
pub(crate) fn provider_columns() -> impl Iterator<Item = &'static str> {
    MERGE_RULES
        .iter()
        .filter(|r| !matches!(r.federated, Federated::Local))
        .map(|r| r.col)
}

/// `None` both for an unknown column and for a record silent about it.
pub(crate) fn field_value(book: &Book, col: &str) -> Option<String> {
    MERGE_RULES
        .iter()
        .find(|r| r.col == col)
        .and_then(|r| (r.show)(book))
}

/// Merges one provider's record into a partial one and returns the columns it supplied; writes
/// nothing.
pub(crate) fn merge_provider_record(
    dst: &mut Book,
    src: &Book,
    provider: Source,
) -> Vec<&'static str> {
    let mut claimed: Vec<&'static str> = Vec::new();
    for rule in MERGE_RULES.iter() {
        let (take, outranks) = match rule.federated {
            Federated::Local | Federated::WithPair(_) => continue,
            Federated::Fill(take) => (take, false),
            Federated::Prefer(wins, take) => (take, wins == provider),
        };
        if !(rule.says)(src) || (!outranks && (rule.says)(dst)) {
            continue;
        }
        take(dst, src);
        claimed.push(rule.col);

        // Assigned unconditionally (clears a stale index from another series), claimed only where a value
        // exists.
        if let Some(pair) = MERGE_RULES.iter().find(|r| Some(r.col) == rule.pair)
            && let Federated::WithPair(take_pair) = pair.federated
        {
            take_pair(dst, src);
            if (pair.says)(src) {
                claimed.push(pair.col);
            }
        }
    }
    claimed
}

pub(crate) fn field_pair(col: &str) -> Option<&'static str> {
    MERGE_RULES
        .iter()
        .find(|r| r.col == col)
        .and_then(|r| r.pair)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Winner {
    /// `upsert_book`, `enrich_book`: stored values survive only where the record is silent.
    Incoming,
    /// `merge_books`: `dst` is the kept row and `src` only fills its gaps.
    Stored,
}

/// SET clause for `MERGE_RULES`; `src` gives each column's incoming expression, and the caller
/// appends
/// `last_modified`. `guard` stops user-owned fields being overwritten; `merge_books` holds back
/// nothing.
fn merge_set(winner: Winner, guard: Guard, src: impl Fn(usize, &str) -> String) -> String {
    let mut cover_value: Option<String> = None;
    let mut sets: Vec<String> = MERGE_RULES
        .iter()
        .enumerate()
        .map(|(i, rule)| {
            let col = rule.col;
            let new = src(i, col);
            if col == reader_values::KIND {
                return format!("kind = {}", kind_merged(winner, guard, &new));
            }
            let guard_user = guard.user;
            let stored = format!("books.{col}");
            let (a, b) = match winner {
                Winner::Incoming => (&new, &stored),
                Winner::Stored => (&stored, &new),
            };
            let merged = match rule.merge {
                Merge::NonEmptyText => format!("CASE WHEN {a} != '' THEN {a} ELSE {b} END"),
                Merge::NonEmptyList => format!("CASE WHEN {a} != '[]' THEN {a} ELSE {b} END"),
                Merge::Coalesce => format!("COALESCE({a}, {b})"),
            };
            let value = if guard_user {
                // A paired column is guarded by either half's claim, or one half could be filled from another
                // book's record.
                let owned = match rule.pair {
                    Some(other) => format!(
                        "({} OR {})",
                        field_provenance::user_owns("books.id", col),
                        field_provenance::user_owns("books.id", other)
                    ),
                    None => field_provenance::user_owns("books.id", col),
                };
                format!("CASE WHEN {owned} THEN {stored} ELSE {merged} END")
            } else {
                merged
            };
            if col == "cover_path" {
                cover_value = Some(value.clone());
            }
            format!("{col} = {value}")
        })
        .collect();
    if let Some(cover) = cover_value {
        sets.push(invalidate_cover_metrics(&cover));
    }
    sets.join(",\n            ")
}

/// What a merge write holds back: the columns the user owns (`user`), and the providers' kind
/// where the reader has a say on it and no provider claims the kind the write carries
/// (`readers_kind`), as with a book sent back as it is shown.
#[derive(Debug, Clone, Copy)]
pub(super) struct Guard {
    user: bool,
    readers_kind: bool,
}

impl Guard {
    const NONE: Guard = Guard {
        user: false,
        readers_kind: false,
    };

    /// The guard of a write whose fields `claims` attributes.
    fn of(claims: &[(&'static str, Source)]) -> Guard {
        Guard {
            user: guards_all(claims),
            readers_kind: !claims
                .iter()
                .any(|&(f, s)| f == reader_values::KIND && s != Source::User),
        }
    }

    /// The guard of a write whose every field `source` gives.
    fn by(source: Option<Source>) -> Guard {
        Guard {
            user: guards_user(source),
            readers_kind: !source.is_some_and(|s| s != Source::User),
        }
    }
}

/// The providers' kind after a merge of `new` into it. A `books.kind` the reader owned before
/// the reader's layer counts as none, and stays where nothing replaces it.
fn kind_merged(winner: Winner, guard: Guard, new: &str) -> String {
    let stored = reader_values::providers_kind_sql("books");
    let merged = match winner {
        Winner::Incoming => format!("COALESCE({new}, {stored}, books.kind)"),
        Winner::Stored => format!("COALESCE({stored}, {new}, books.kind)"),
    };
    if guard.readers_kind {
        format!(
            "CASE WHEN EXISTS (SELECT 1 FROM item_reader_values r
                                WHERE r.book_id = books.id AND r.field = '{}'
                                  AND r.value IS NOT NULL)
                  THEN books.kind ELSE {merged} END",
            reader_values::KIND
        )
    } else {
        merged
    }
}

/// The kind a write the user claims it of says, which is the reader's say and no provider's:
/// `book` without it, and the kind to write to the reader's layer.
fn split_readers_kind<'b>(
    book: &'b Book,
    claims: &[(&'static str, Source)],
) -> (std::borrow::Cow<'b, Book>, Option<String>) {
    let readers = claims
        .iter()
        .any(|&(f, s)| f == reader_values::KIND && s == Source::User);
    match book.kind.as_deref().and_then(crate::kinds::stored) {
        Some(kind) if readers => {
            let mut rest = book.clone();
            rest.kind = None;
            (std::borrow::Cow::Owned(rest), Some(kind))
        }
        _ => (std::borrow::Cow::Borrowed(book), None),
    }
}

/// Cover columns measured from `cover_path`; stale whenever it moves, so any statement that moves
/// it resets them.
const COVER_METRICS: [&str; 4] = [
    "cover_width",
    "cover_height",
    "cover_accent",
    "cover_thumb_path",
];

/// Any write that moves `cover_path` clears the measurements of the old file, generated from the
/// same
/// expression that stores the path. `MERGE_RULES` gives it writers besides `set_cover`.
fn invalidate_cover_metrics(cover_value: &str) -> String {
    COVER_METRICS
        .iter()
        .map(|col| format!("{col} = CASE WHEN ({cover_value}) IS books.cover_path THEN books.{col} ELSE NULL END"))
        .collect::<Vec<_>>()
        .join(",\n            ")
}

/// Recomputes `sort_title`/`sort_author` from the stored row, never the incoming record, which may
/// be partial. Every write that can change a title or author list calls it last in its own
/// transaction. A user-owned `sort_title` is kept, and `last_modified` is not touched.
pub(super) async fn refresh_sort_keys(
    conn: &mut sqlx::SqliteConnection,
    book_id: i64,
) -> Result<()> {
    let Some(row) = sqlx::query("SELECT title, authors FROM books WHERE id = ?")
        .bind(book_id)
        .fetch_optional(&mut *conn)
        .await?
    else {
        // Not an error: `merge_books` may have deleted `src` in the same transaction.
        return Ok(());
    };
    let title: String = row.try_get("title")?;
    let authors: String = row.try_get("authors")?;
    let authors: Vec<String> = serde_json::from_str(&authors).unwrap_or_default();

    let author_key = crate::sort::author_key(&authors);
    if field_provenance::user_owns_now(&mut *conn, book_id, "sort_title").await? {
        sqlx::query("UPDATE books SET sort_author = ?1 WHERE id = ?2")
            .bind(author_key)
            .bind(book_id)
            .execute(&mut *conn)
            .await?;
        return Ok(());
    }
    sqlx::query("UPDATE books SET sort_title = ?1, sort_author = ?2 WHERE id = ?3")
        .bind(crate::sort::sort_title(&title))
        .bind(author_key)
        .bind(book_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Everyone except the user is guarded; an unattributed write (`None`) is guarded too.
fn guards_user(source: Option<Source>) -> bool {
    source != Some(Source::User)
}

/// A write is guarded unless every field it claims is the user's own.
fn guards_all(claims: &[(&'static str, Source)]) -> bool {
    claims.iter().all(|(_, s)| guards_user(Some(*s)))
}

/// Stamps each claimed field the record actually says, per source, inside the write's transaction.
async fn stamp_claims(
    conn: &mut sqlx::SqliteConnection,
    book_id: i64,
    book: &Book,
    claims: &[(&'static str, Source)],
    guard_user: bool,
) -> Result<()> {
    let said = fields_said(book);
    for source in Source::ALL {
        let fields: Vec<&'static str> = claims
            .iter()
            .filter(|(field, s)| *s == source && said.contains(field))
            .map(|(field, _)| *field)
            .collect();
        let fields = claimable(&mut *conn, book_id, &fields, guard_user).await?;
        if !fields.is_empty() {
            field_provenance::stamp(&mut *conn, book_id, &fields, source).await?;
        }
    }
    Ok(())
}

/// Columns the record has something to say about; exactly those get a `field_provenance` row.
pub(crate) fn fields_said(book: &Book) -> Vec<&'static str> {
    MERGE_RULES
        .iter()
        .filter(|r| (r.says)(book))
        .map(|r| r.col)
        .collect()
}

/// Fields a guarded write may claim: a paired column held by the other half's user claim is
/// excluded,
/// since the stamp's own check would not refuse it.
async fn claimable(
    conn: &mut sqlx::SqliteConnection,
    book_id: i64,
    fields: &[&'static str],
    guard_user: bool,
) -> Result<Vec<&'static str>> {
    if !guard_user {
        return Ok(fields.to_vec());
    }
    let mut out = Vec::with_capacity(fields.len());
    for field in fields {
        let held = match MERGE_RULES
            .iter()
            .find(|r| r.col == *field)
            .and_then(|r| r.pair)
        {
            Some(other) => field_provenance::user_owns_now(conn, book_id, other).await?,
            None => false,
        };
        if !held {
            out.push(*field);
        }
    }
    Ok(out)
}

/// Columns `stored` is silent about and `incoming` is not: all a `Winner::Stored` merge takes, so
/// all
/// whose attribution may travel.
fn gap_fields(stored: &Book, incoming: &Book) -> Vec<&'static str> {
    MERGE_RULES
        .iter()
        .filter(|r| !(r.says)(stored) && (r.says)(incoming))
        .map(|r| r.col)
        .collect()
}

/// Positional params after the `MERGE_RULES` columns: `last_modified`, then the row id; derived
/// from the table length.
fn tail_params() -> (String, String) {
    let n = MERGE_RULES.len();
    (format!("?{}", n + 1), format!("?{}", n + 2))
}

/// Binds the `MERGE_RULES` columns in order; must stay in step with `merge_set`.
fn bind_merge_columns<'q>(
    q: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    book: &Book,
) -> Result<sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>> {
    Ok(q.bind(book.title.clone().unwrap_or_default())
        .bind(serde_json::to_string(&book.authors)?)
        .bind(serde_json::to_string(&book.translators)?)
        .bind(book.publisher.clone())
        .bind(book.publish_year)
        .bind(book.first_published)
        .bind(book.language.clone())
        .bind(book.isbn_10.clone())
        .bind(book.isbn_13.clone())
        .bind(book.openlibrary_key.clone())
        .bind(book.googlebooks_id.clone())
        .bind(book.cover_url.clone())
        .bind(book.cover_path.clone())
        .bind(book.page_count)
        .bind(book.description.clone())
        .bind(book.first_sentence.clone())
        .bind(serde_json::to_string(&book.subjects)?)
        .bind(book.series.clone())
        .bind(book.series_index)
        .bind(book.kind.as_deref().and_then(crate::kinds::stored)))
}

impl Storage {
    /// Insert-or-merge keyed on isbn_10, else isbn_13, else plain insert; returns the row id. A
    /// book merged into that is in Recently deleted is restored.
    /// Ignores `Book`'s progress fields: reading state is written only by `update_progress`.
    /// `source` stamps provenance on every field the record supplies; `None` stamps nothing.
    pub async fn upsert_book(&self, book: &Book, source: Option<Source>) -> Result<i64> {
        self.upsert_book_added(book, source, None).await
    }

    /// `upsert_book` for an importer that knows when the book was added there: a book it inserts
    /// is made with `added` as its `created_at`, so nothing ever reads it with another date, and a
    /// book it finds by an ISBN keeps its own.
    pub async fn upsert_book_added(
        &self,
        book: &Book,
        source: Option<Source>,
        added: Option<i64>,
    ) -> Result<i64> {
        let claims: Vec<(&'static str, Source)> = match source {
            Some(source) => fields_said(book).into_iter().map(|f| (f, source)).collect(),
            None => Vec::new(),
        };
        let mut tx = begin::write(self.pool()).await?;
        let id = upsert_book_in(&mut tx, book, &claims, added).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// `upsert_book` where fields came from different sources, each named; a field with no claim
    /// gets no provenance row.
    pub async fn upsert_book_attributed(
        &self,
        book: &Book,
        claims: &[(&'static str, Source)],
    ) -> Result<i64> {
        // One transaction: a row whose values landed but whose provenance did not can never be repaired.
        let mut tx = begin::write(self.pool()).await?;
        let id = upsert_book_in(&mut tx, book, claims, None).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// `upsert_book_attributed` for a record that may be a stored book sent back: when none of its
    /// ISBNs finds a stored book and its `id` names one, the record is merged into that book as
    /// [`Storage::enrich_book_attributed`] merges it, where the insert would add the book a
    /// second time. A book in Recently deleted found by its id alone stays there.
    ///
    /// A record of an id a book here has lost (`book_ids_gone`) finds the book holding the id only
    /// if made when that book was and not when one that went was, and a book that went only in
    /// the row that holds it now that sync has joined it to another; any other is a new book. A
    /// record whose `created_at` two such books had is a new book.
    pub async fn save_book_attributed(
        &self,
        book: &Book,
        claims: &[(&'static str, Source)],
    ) -> Result<i64> {
        let mut tx = begin::write(self.pool()).await?;
        let id = save_in(&mut tx, book, claims).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// [`Storage::save_book_attributed`] of a book the reader sends as it is shown, whose kind is
    /// the reader's and never the providers': where it is not the kind the book shows, it is the
    /// reader's say, as a kind the reader sets is; where it is, nothing is written of it. A copy
    /// of the book held since the reader gave its kind back elsewhere never gives the providers
    /// the kind it showed then.
    pub async fn save_book_shown(&self, book: &Book) -> Result<i64> {
        let kind = book.kind.as_deref().and_then(crate::kinds::stored);
        let rest = Book {
            kind: None,
            ..book.clone()
        };
        let mut tx = begin::write(self.pool()).await?;
        let id = save_in(&mut tx, &rest, &[]).await?;
        if let Some(kind) = kind
            && shown_kind_in(&mut tx, id).await?.as_deref() != Some(kind.as_str())
        {
            reader_values::say(&mut tx, id, reader_values::KIND, Some(&kind)).await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// `upsert_book` that also records `first_copy(id)` when no stored book shared one of `book`'s
    /// ISBNs, in one transaction: a created book whose copy failed would stay out of the library,
    /// and a retry would find the book and add nothing.
    pub async fn upsert_book_with_first_copy(
        &self,
        book: &Book,
        claims: &[(&'static str, Source)],
        first_copy: impl FnOnce(i64) -> NewCopy,
    ) -> Result<i64> {
        let mut tx = begin::write(self.pool()).await?;
        let mut existed = false;
        for isbn in [&book.isbn_13, &book.isbn_10].into_iter().flatten() {
            existed |= isbn_holder_in(&mut tx, isbn, None).await?.is_some();
        }
        let id = upsert_book_in(&mut tx, book, claims, None).await?;
        if !existed {
            copies::insert_copy(&mut tx, &first_copy(id)).await?;
        }
        tx.commit().await?;
        Ok(id)
    }
}

/// [`Storage::save_book_attributed`] inside the caller's transaction.
async fn save_in(
    conn: &mut SqliteConnection,
    book: &Book,
    claims: &[(&'static str, Source)],
) -> Result<i64> {
    let mut by_isbn = false;
    for isbn in [&book.isbn_13, &book.isbn_10].into_iter().flatten() {
        by_isbn |= sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM books WHERE isbn_10 = ?1 OR isbn_13 = ?1)",
        )
        .bind(isbn)
        .fetch_one(&mut *conn)
        .await?;
    }
    let stored = match book.id {
        Some(id) if !by_isbn => {
            saved_by_id(
                &mut *conn,
                id,
                book.created_at.map(OffsetDateTime::unix_timestamp),
            )
            .await?
        }
        _ => None,
    };
    let id = match stored {
        Some(id) => {
            enrich_in(&mut *conn, id, book, claims).await?;
            id
        }
        None => upsert_book_in(&mut *conn, book, claims, None).await?,
    };
    Ok(id)
}

/// [`Storage::enrich_book_attributed`] inside the caller's transaction.
pub(super) async fn enrich_in(
    conn: &mut sqlx::SqliteConnection,
    book_id: i64,
    book: &Book,
    claims: &[(&'static str, Source)],
) -> Result<()> {
    let (book, readers_kind) = split_readers_kind(book, claims);
    let guard = Guard::of(claims);
    let (modified, id) = tail_params();
    let sql = format!(
        "UPDATE books SET {}, last_modified = {modified} WHERE id = {id}",
        merge_set(Winner::Incoming, guard, |i, _| format!("?{}", i + 1))
    );
    bind_merge_columns(sqlx::query(&sql), &book)?
        .bind(now_unix())
        .bind(book_id)
        .execute(&mut *conn)
        .await?;
    stamp_claims(&mut *conn, book_id, &book, claims, guard.user).await?;
    if let Some(kind) = readers_kind {
        reader_values::say(&mut *conn, book_id, reader_values::KIND, Some(&kind)).await?;
    }
    refresh_sort_keys(&mut *conn, book_id).await?;
    Ok(())
}

/// The stored book a record sent back with `id`, made at `made`, is of. An id no book here has
/// lost names the book holding it, whatever the record's date. Once one has (`book_ids_gone`),
/// the record is of each book that held the id with that `created_at`, then or before a fold
/// re-dated it: the book holding it now, or one that went, which names the row that holds it
/// now that sync has joined it to another and no row where it went otherwise. A record of
/// books that name different rows names none: two books given the same `created_at`, as books
/// made in one second are, and books a Goodreads import dated by the day they were added.
async fn saved_by_id(
    conn: &mut SqliteConnection,
    id: i64,
    made: Option<i64>,
) -> Result<Option<i64>> {
    let here: Option<i64> = sqlx::query_scalar("SELECT created_at FROM books WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    let past: Vec<Past> = sqlx::query_as(
        "SELECT rowid, created_at, gid, redated FROM book_ids_gone WHERE id = ? ORDER BY rowid",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    if past.iter().all(|&(.., redated)| redated) {
        return Ok(here.map(|_| id));
    }
    let Some(made) = made else {
        return Ok(None);
    };
    // Each book made then, by the going that ended it; `None` for the book holding the id now.
    let mut books: BTreeSet<Option<usize>> = past
        .iter()
        .enumerate()
        .filter(|(_, (_, at, ..))| *at == made)
        .map(|(i, _)| {
            past[i..]
                .iter()
                .position(|&(.., redated)| !redated)
                .map(|n| i + n)
        })
        .collect();
    if here == Some(made) {
        books.insert(None);
    }
    let mut rows = BTreeSet::new();
    for book in books {
        rows.insert(match book {
            None => here.map(|_| id),
            Some(going) => holding(conn, &past[going]).await?,
        });
    }
    Ok(match rows.into_iter().collect::<Vec<_>>()[..] {
        [Some(row)] => Some(row),
        _ => None,
    })
}

/// A row of `book_ids_gone`: its rowid, `created_at`, `gid` and `redated`.
type Past = (i64, i64, Option<Vec<u8>>, bool);

/// The row that holds now the book whose going is `going`, where sync joined it to another:
/// `None` where it went otherwise, or the sync kernel cannot say.
async fn holding(conn: &mut SqliteConnection, going: &Past) -> Result<Option<i64>> {
    let (went, _, gid, _) = going;
    let Some(gid) = gid.as_deref().and_then(Gid::from_slice) else {
        return Ok(None);
    };
    if !crate::sync::installed(&mut *conn).await? {
        return Ok(None);
    }
    let Ok(replica) = crate::sync::replica() else {
        return Ok(None);
    };
    let key = match replica.key_for_gid(&mut *conn, "books", gid).await {
        Ok(key) => key,
        Err(error) => {
            tracing::debug!(%error, "the sync kernel cannot say which row holds a book");
            return Ok(None);
        }
    };
    let Some(row) = key.and_then(|k| super::synced::ids(&k).first().copied()) else {
        return Ok(None);
    };
    // The kernel names a row until its next collect, so the row's id may have gone and been
    // taken since.
    Ok(sqlx::query_scalar(
        "SELECT id FROM books WHERE id = ?1 AND NOT EXISTS (
             SELECT 1 FROM book_ids_gone WHERE id = ?1 AND NOT redated AND rowid > ?2)",
    )
    .bind(row)
    .bind(went)
    .fetch_optional(&mut *conn)
    .await?)
}

/// What [`isbn_spelling`] drops from an ISBN wherever it stands in it.
const ISBN_SPACING: [char; 6] = ['-', ' ', '\t', '\n', '\x0c', '\r'];

/// SQL: the ISBN in `col` as it compares, its spelling dropped, as [`isbn_spelling`] gives it. A
/// reader's ISBN is kept as typed, so a lookup that compared it as written would miss it and
/// make a second book of it.
pub(crate) fn isbn_spelling_sql(col: &str) -> String {
    // Past the last colon: `rtrim` by every other character of the value leaves what ends there.
    let mut spelt = format!("substr({col}, length(rtrim({col}, replace({col}, ':', ''))) + 1)");
    for c in ISBN_SPACING {
        spelt = format!("replace({spelt}, char({}), '')", u32::from(c));
    }
    format!("upper({spelt})")
}

/// `isbn` as it compares, its spelling dropped: what follows its last colon (`ISBN:`,
/// `urn:isbn:`), as [`crate::normalize_isbn`] reads it, with no hyphens or spaces, and `x` as
/// `X`. [`isbn_spelling_sql`] reads a column alike.
pub(crate) fn isbn_spelling(isbn: &str) -> String {
    isbn.rsplit(':')
        .next()
        .unwrap_or(isbn)
        .chars()
        .filter(|c| !ISBN_SPACING.contains(c))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// `isbn`'s spelling ([`isbn_spelling`]) and the spelling of its other form, an ISBN-10's
/// ISBN-13 or a `978` ISBN-13's ISBN-10; the spelling twice where it has none.
fn isbn_forms(isbn: &str) -> [String; 2] {
    let spelt = isbn_spelling(isbn);
    let other = match spelt.len() {
        10 => crate::isbn10_to_13(&spelt),
        13 => super::book_search::isbn13_to_10(&spelt),
        _ => None,
    };
    let other = other.unwrap_or_else(|| spelt.clone());
    [spelt, other]
}

/// Whether `a` and `b` are one ISBN, however each is spelt and in either form.
pub(crate) fn same_isbn(a: &str, b: &str) -> bool {
    let (a, b) = (isbn_forms(a), isbn_forms(b));
    a.iter().any(|x| b.contains(x))
}

/// The book other than `except` holding `isbn` in either column however it is spelt there: one
/// spelt as given first, else the oldest.
pub(super) async fn isbn_holder_in(
    conn: &mut SqliteConnection,
    isbn: &str,
    except: Option<i64>,
) -> Result<Option<i64>> {
    let exact: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM books WHERE (isbn_10 = ?1 OR isbn_13 = ?1) AND id IS NOT ?2
          ORDER BY id LIMIT 1",
    )
    .bind(isbn)
    .bind(except)
    .fetch_optional(&mut *conn)
    .await?;
    if exact.is_some() {
        return Ok(exact);
    }
    let holders = books_spelling_isbn(&mut *conn, &isbn_forms(isbn), false).await?;
    Ok(holders
        .into_iter()
        .map(|h| h.0)
        .find(|&id| Some(id) != except))
}

/// A book holding an ISBN, as `(id, isbn_10, isbn_13)`.
pub(super) type Holder = (i64, Option<String>, Option<String>);

/// SQL: `(id, isbn_10, isbn_13)` of each book holding, in either column, an ISBN spelt
/// ([`isbn_spelling_sql`]) as one of the JSON array `?1`, ascending by id; with `live`, only
/// books in the library. Each column is read through its index of spellings (migration 0056),
/// whose expression is the one [`isbn_spelling_sql`] writes: a lookup, not a pass over `books`.
pub(super) fn spelt_holders_sql(live: bool) -> String {
    let live = if live { " AND removed_at IS NULL" } else { "" };
    let arm = |col: &str| {
        format!(
            "SELECT id, isbn_10, isbn_13 FROM books
              WHERE {col} IS NOT NULL{live}
                AND {} IN (SELECT value FROM json_each(?1))",
            isbn_spelling_sql(col)
        )
    };
    format!("{} UNION {} ORDER BY id", arm("isbn_10"), arm("isbn_13"))
}

/// The books holding, in either column, an ISBN spelt as one of `spellings`
/// ([`spelt_holders_sql`]).
pub(super) async fn books_spelling_isbn(
    conn: &mut SqliteConnection,
    spellings: &[String],
    live: bool,
) -> Result<Vec<Holder>> {
    Ok(sqlx::query_as(&spelt_holders_sql(live))
        .bind(serde_json::to_string(spellings)?)
        .fetch_all(&mut *conn)
        .await?)
}

/// Every book holding one of `isbns` in either column, however spelt there and in either form,
/// in the library or not.
async fn isbn_holders_in(conn: &mut SqliteConnection, isbns: &[String]) -> Result<Vec<Holder>> {
    let spellings: Vec<String> = isbns.iter().flat_map(|i| isbn_forms(i)).collect();
    books_spelling_isbn(conn, &spellings, false).await
}

/// `book` made ready for the upsert's conflict on one ISBN column to find the book holding one of
/// its ISBNs, however spelt and in either form: that ISBN spelt as the holder spells it in the
/// column, given in the holder's form where `book` lacks it. Where two books hold it, one in
/// each form, the book holding the ISBN-13 is the one written, and `book` loses the form the
/// other holds, so no two books come to hold one. Returns the column to conflict on, `None` where
/// no book holds one.
async fn as_held(conn: &mut SqliteConnection, book: &Book) -> Result<(Book, Option<&'static str>)> {
    let mut book = book.clone();
    let given: Vec<String> = [book.isbn_10.clone(), book.isbn_13.clone()]
        .into_iter()
        .flatten()
        .collect();
    if given.is_empty() {
        return Ok((book, None));
    }
    let holders = isbn_holders_in(&mut *conn, &given).await?;
    let held = |h: &Holder| [h.1.clone(), h.2.clone()].into_iter().flatten();
    let form = |isbn: &str| isbn_spelling(isbn).len();
    let holds_13 =
        |h: &Holder| held(h).any(|v| form(&v) == 13 && given.iter().any(|g| same_isbn(g, &v)));
    let spelt_as_given = |h: &Holder| held(h).any(|v| given.contains(&v));
    let mut order: Vec<&Holder> = holders.iter().collect();
    order.sort_by_key(|h| (!holds_13(h), !spelt_as_given(h), h.0));
    for holder in order {
        let found = given.iter().find_map(|g| {
            [
                ("isbn_10", &holder.1, book.isbn_10.as_deref()),
                ("isbn_13", &holder.2, book.isbn_13.as_deref()),
            ]
            .into_iter()
            .find_map(|(col, held, mine)| {
                let held = held.as_ref()?;
                (same_isbn(g, held) && mine.is_none_or(|m| same_isbn(m, held)))
                    .then(|| (col, held.clone()))
            })
        });
        let Some((on, spelt)) = found else {
            continue;
        };
        for (col, isbn) in [
            ("isbn_10", &mut book.isbn_10),
            ("isbn_13", &mut book.isbn_13),
        ] {
            if col == on {
                *isbn = Some(spelt.clone());
            } else if isbn.as_deref().is_some_and(|mine| {
                holders.iter().any(|other| {
                    other.0 != holder.0
                        && held(other).any(|v| form(&v) == form(mine) && same_isbn(mine, &v))
                })
            }) {
                *isbn = None;
            }
        }
        return Ok((book, Some(on)));
    }
    Ok((book, None))
}

/// The row that holds now the book `id` was when a sync step took `mark` ([`ids_gone_mark`]):
/// where the step removed it, the row sync joined it to, and none where it went otherwise or the
/// sync kernel cannot say; otherwise `id`, while it stays.
pub(crate) async fn holding_since(
    conn: &mut SqliteConnection,
    id: i64,
    mark: i64,
) -> Result<Option<i64>> {
    let going: Option<Past> = sqlx::query_as(
        "SELECT rowid, created_at, gid, redated FROM book_ids_gone
          WHERE id = ? AND NOT redated AND rowid > ? ORDER BY rowid LIMIT 1",
    )
    .bind(id)
    .bind(mark)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(going) = going {
        return holding(conn, &going).await;
    }
    Ok(sqlx::query_scalar("SELECT id FROM books WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?)
}

/// Gives the latest going of the id of each book `touched` lists as removed its sync id, unless
/// it has one.
pub(crate) async fn ids_gone_by_sync(
    conn: &mut SqliteConnection,
    touched: &[Touched],
) -> Result<()> {
    // Latest first: an id that went twice in one step is known only by its last going.
    for t in touched
        .iter()
        .rev()
        .filter(|t| t.collection == "books" && t.deleted)
    {
        let Some(&id) = super::synced::ids(&t.key).first() else {
            continue;
        };
        sqlx::query(
            "UPDATE book_ids_gone SET gid = ?2
              WHERE gid IS NULL
                AND rowid = (SELECT max(rowid) FROM book_ids_gone WHERE id = ?1 AND NOT redated)",
        )
        .bind(id)
        .bind(t.gid.0.to_vec())
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// The last row of `book_ids_gone`, for [`forget_dates_since`].
async fn ids_gone_mark(conn: &mut SqliteConnection) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT coalesce(max(rowid), 0) FROM book_ids_gone")
            .fetch_one(&mut *conn)
            .await?,
    )
}

/// Forgets the dates written over `id`'s since `mark` was taken, as dates no record of it holds.
async fn forget_dates_since(conn: &mut SqliteConnection, id: i64, mark: i64) -> Result<()> {
    sqlx::query("DELETE FROM book_ids_gone WHERE id = ? AND redated AND rowid > ?")
        .bind(id)
        .bind(mark)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// `created_at` is the date a book it inserts is made with, now when `None`.
pub(super) async fn upsert_book_in(
    conn: &mut sqlx::SqliteConnection,
    book: &Book,
    claims: &[(&'static str, Source)],
    created_at: Option<i64>,
) -> Result<i64> {
    let (book, readers_kind) = split_readers_kind(book, claims);
    let (book, held_on) = as_held(&mut *conn, &book).await?;
    let book = &book;
    let guard = Guard::of(claims);
    // A book in Recently deleted that is added again comes back with all it had, rather than
    // a second book being made beside it.
    let set_clause = format!(
        "{},\n            last_modified = excluded.last_modified,\n            removed_at = NULL",
        merge_set(Winner::Incoming, guard, |_, col| format!("excluded.{col}"))
    );

    // Built from `MERGE_RULES` plus `created_at` and `last_modified`, so a column change cannot desync
    // it.
    let holes = std::iter::repeat_n("?", MERGE_RULES.len() + 2)
        .collect::<Vec<_>>()
        .join(", ");
    let insert = format!(
        "INSERT INTO books ({}, created_at, last_modified) VALUES ({holes})",
        merge_columns().collect::<Vec<_>>().join(", ")
    );

    let on = held_on.or(if book.isbn_10.is_some() {
        Some("isbn_10")
    } else if book.isbn_13.is_some() {
        Some("isbn_13")
    } else {
        None
    });
    let sql = match on {
        Some(col) => format!("{insert} ON CONFLICT({col}) DO UPDATE SET {set_clause} RETURNING id"),
        None => format!("{insert} RETURNING id"),
    };

    let now = now_unix();
    let row = bind_merge_columns(sqlx::query(&sql), book)?
        .bind(created_at.unwrap_or(now))
        .bind(now)
        .fetch_one(&mut *conn)
        .await?;
    let id: i64 = row.try_get("id")?;
    stamp_claims(&mut *conn, id, book, claims, guard.user).await?;
    if let Some(kind) = readers_kind {
        reader_values::say(&mut *conn, id, reader_values::KIND, Some(&kind)).await?;
    }
    // After the stamp: a `Source::User` claim on `sort_title` tells the derivation to leave it alone.
    refresh_sort_keys(&mut *conn, id).await?;
    Ok(id)
}

impl Storage {
    /// Merges a partial record into a book already identified by id. Never inserts, unlike
    /// `upsert_book`, whose ISBN-less branch would create a second row.
    /// `Some(Source::User)` claims the fields it writes, so no provider merge overwrites them.
    pub async fn enrich_book(
        &self,
        book_id: i64,
        book: &Book,
        source: Option<Source>,
    ) -> Result<()> {
        let claims: Vec<(&'static str, Source)> = match source {
            Some(source) => fields_said(book).into_iter().map(|f| (f, source)).collect(),
            // `None` is a writer that cannot name a source, so it claims no fields.
            None => Vec::new(),
        };
        self.enrich_book_attributed(book_id, book, &claims).await
    }

    /// `enrich_book` where fields came from different sources, each named: one merged write,
    /// attribution stamped per field.
    pub async fn enrich_book_attributed(
        &self,
        book_id: i64,
        book: &Book,
        claims: &[(&'static str, Source)],
    ) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        enrich_in(&mut tx, book_id, book, claims).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Merges a fallback record: the stored row wins and this fills only what it is silent about.
    pub async fn fill_book(&self, book_id: i64, book: &Book, source: Option<Source>) -> Result<()> {
        let claims: Vec<(&'static str, Source)> = match source {
            Some(source) => fields_said(book).into_iter().map(|f| (f, source)).collect(),
            None => Vec::new(),
        };
        let (book, readers_kind) = split_readers_kind(book, &claims);
        let book = &*book;
        let (modified, id) = tail_params();
        let sql = format!(
            "UPDATE books SET {}, last_modified = {modified} WHERE id = {id}",
            merge_set(Winner::Stored, Guard::by(source), |i, _| format!(
                "?{}",
                i + 1
            ))
        );
        let mut tx = begin::write(self.pool()).await?;
        // Read before the write, or the gaps it filled are already closed.
        let select = format!("SELECT {BOOK_COLUMNS} {BOOK_FROM} WHERE books.id = ?");
        let stored = sqlx::query(&select)
            .bind(book_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;
        let gaps = gap_fields(&row_to_book(&stored)?, book);

        bind_merge_columns(sqlx::query(&sql), book)?
            .bind(now_unix())
            .bind(book_id)
            .execute(&mut *tx)
            .await?;
        if let Some(source) = source {
            let gaps = claimable(&mut tx, book_id, &gaps, guards_user(Some(source))).await?;
            field_provenance::stamp(&mut tx, book_id, &gaps, source).await?;
        }
        if let Some(kind) = readers_kind
            && reader_values::said(&mut tx, book_id, reader_values::KIND)
                .await?
                .is_none()
        {
            reader_values::say(&mut tx, book_id, reader_values::KIND, Some(&kind)).await?;
        }
        refresh_sort_keys(&mut tx, book_id).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn get_book(&self, id: i64) -> Result<Option<Book>> {
        let sql = format!("SELECT {BOOK_COLUMNS} {BOOK_FROM} WHERE books.id = ?");
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        row.as_ref().map(row_to_book).transpose()
    }

    /// The books among `ids` that exist, in one read and in no order.
    pub(crate) async fn books_by_ids(&self, ids: &[i64]) -> Result<Vec<Book>> {
        let sql = format!(
            "SELECT {BOOK_COLUMNS} {BOOK_FROM}
              WHERE books.id IN (SELECT value FROM json_each(?))"
        );
        let rows = sqlx::query(&sql)
            .bind(serde_json::to_string(ids).map_err(|e| EngineError::Other(e.to_string()))?)
            .fetch_all(self.pool())
            .await?;
        rows.iter().map(row_to_book).collect()
    }

    /// The book holding `isbn` however either spells it ([`isbn_spelling`]), in the library or
    /// not; of two holding it, one spelt as given, else the older.
    pub async fn find_book_by_isbn(&self, isbn: &str) -> Result<Option<Book>> {
        let mut conn = self.pool().acquire().await?;
        let Some(id) = isbn_holder_in(&mut conn, isbn, None).await? else {
            return Ok(None);
        };
        drop(conn);
        self.get_book(id).await
    }

    /// The book other than `except` holding `isbn` however either spells it.
    pub(crate) async fn isbn_holder(&self, isbn: &str, except: Option<i64>) -> Result<Option<i64>> {
        let mut conn = self.pool().acquire().await?;
        isbn_holder_in(&mut conn, isbn, except).await
    }

    pub async fn find_books_by_title(&self, fragment: &str) -> Result<Vec<Book>> {
        self.find_books_by_title_in(fragment, LibraryScope::All)
            .await
    }

    pub async fn find_books_by_title_in(
        &self,
        fragment: &str,
        scope: LibraryScope,
    ) -> Result<Vec<Book>> {
        let scoped = scope
            .clause("books.id")
            .map(|c| format!(" AND {c}"))
            .unwrap_or_default();
        let sql = format!(
            "SELECT {BOOK_COLUMNS} {BOOK_FROM} WHERE books.title LIKE ?{scoped}
             ORDER BY books.last_modified DESC, books.id DESC"
        );
        let rows = sqlx::query(&sql)
            .bind(format!("%{fragment}%"))
            .fetch_all(self.pool())
            .await?;
        rows.iter().map(row_to_book).collect()
    }

    pub async fn list_books(&self, query: &BookQuery) -> Result<Vec<Book>> {
        let predicate = query.filter.predicate();
        let sql = format!(
            "SELECT {BOOK_COLUMNS} {BOOK_FROM} {} ORDER BY {} LIMIT ? OFFSET ?",
            predicate.sql,
            order_by(query.sort)
        );
        let q = bind_all(sqlx::query(&sql), &predicate.binds)
            .bind(query.limit)
            .bind(query.offset.max(0));
        let rows = q.fetch_all(self.pool()).await?;
        rows.iter().map(row_to_book).collect()
    }

    pub async fn count_books(&self, filter: &BookFilter) -> Result<i64> {
        let predicate = filter.predicate();
        let sql = format!("SELECT COUNT(*) {BOOK_FROM} {}", predicate.sql);
        let row = bind_all(sqlx::query(&sql), &predicate.binds)
            .fetch_one(self.pool())
            .await?;
        Ok(row.try_get::<i64, _>(0)?)
    }

    /// One `BookSummary` per id, in the order given and zeros included; cost does not grow per row.
    pub async fn book_summaries(&self, book_ids: &[i64]) -> Result<Vec<BookSummary>> {
        let mut totals: HashMap<i64, BookSummary> = HashMap::new();
        for id in book_ids {
            totals.entry(*id).or_insert(BookSummary {
                book_id: *id,
                ..Default::default()
            });
        }
        // Chunked to stay under SQLite's parameter ceiling (999 on older builds).
        let ids: Vec<i64> = totals.keys().copied().collect();
        for chunk in ids.chunks(500) {
            let holes = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            for (table, pick) in [
                ("highlights", 0usize),
                ("notes", 1usize),
                ("book_files", 2usize),
            ] {
                let sql = format!(
                    "SELECT book_id, COUNT(*) AS n FROM {table} \
                     WHERE book_id IN ({holes}) GROUP BY book_id"
                );
                let mut q = sqlx::query(&sql);
                for id in chunk {
                    q = q.bind(*id);
                }
                for row in q.fetch_all(self.pool()).await? {
                    let id: i64 = row.try_get("book_id")?;
                    let n: i64 = row.try_get("n")?;
                    if let Some(s) = totals.get_mut(&id) {
                        match pick {
                            0 => s.highlights = n,
                            1 => s.notes = n,
                            _ => s.files = n,
                        }
                    }
                }
            }
        }
        Ok(book_ids.iter().map(|id| totals[id]).collect())
    }

    /// Folds two books into one in one transaction: `src`, the duplicate, and `dst`, the book whose
    /// details to keep. Which row remains is not the caller's choice: it is the one
    /// [`super::survivor`] picks, the same on every device, so the same fold made on two devices
    /// with the books named either way round removes the same row. The row that remains takes
    /// `dst`'s details with the gaps filled from `src`'s, and everything of the row removed:
    /// highlights, notes, flashcards, readings, copies, tags, external ids, list entries, logged
    /// days, device links and files. A moved highlight that collides with one on the remaining
    /// row is dropped after its anchors and cards are repointed. Marks of the row removed as not a
    /// duplicate of others are carried to the row that remains.
    ///
    /// Repeating it once `src` is gone returns a report with `src_existed == false` and changes
    /// nothing. Repeating it once `dst` is gone, because `src`'s row remained, also changes
    /// nothing, but is not found: no stored state tells that from a wrong id, so the error names
    /// `src` as the book that remains if the two were folded already.
    ///
    /// In a library that syncs, the two books are declared one record ([`super::fold_away`]), so
    /// every device folds them: its local files and device links of either follow the book that
    /// remains there, folds of overlapping pairs made on two devices join all the books, and what
    /// a device that has not synced yet adds under either book stays. Where sync refuses, as for
    /// two books with different ISBNs, and in a library that does not sync, the fold is a delete
    /// of one row and edits to the other: another device that has not made the same fold loses
    /// the removed book's local file and device links; two devices folding overlapping but
    /// different pairs of books before they sync can still lose one book's dependents; and
    /// anything added under the removed book on a device that has not synced yet goes with it.
    /// Either way each field the fold changes is written as new: it beats an edit to that field
    /// that another device made before hearing of the fold, which must be made again, while an
    /// edit made after it stands. The exception is a removal: the book that remains is in the
    /// library, even of two books in Recently deleted, and a removal another device made before
    /// hearing of the fold is undone by the first sync that reads the whole log with both
    /// ([`super::keep_folds_shown`]).
    pub async fn merge_books(&self, src: i64, dst: i64) -> Result<MergeReport> {
        if src == dst {
            // Not an error: merging a book into itself is already true, and proceeding would delete it.
            return Ok(MergeReport {
                remains: dst,
                src_existed: self.get_book(src).await?.is_some(),
                ..MergeReport::default()
            });
        }
        // Immediate: a read before the write would otherwise fail at once on a sync's lock.
        let mut tx = begin::write(self.pool()).await?;
        let report = fold_books(&mut tx, src, dst, Fold::Manual)
            .await?
            .ok_or_else(|| EngineError::Other("a fold by hand was refused".into()))?;
        tx.commit().await?;
        Ok(report)
    }

    /// Backdates `created_at` of a book just made, as an importer dates it: the date it was made
    /// with is not kept as one the book had.
    #[cfg(test)]
    pub(crate) async fn set_book_created_at(&self, book_id: i64, created_at: i64) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        let mark = ids_gone_mark(&mut tx).await?;
        sqlx::query("UPDATE books SET created_at = ? WHERE id = ?")
            .bind(created_at)
            .bind(book_id)
            .execute(&mut *tx)
            .await?;
        forget_dates_since(&mut tx, book_id, mark).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records a cover file and its measurements in one statement, by straight assignment; the only
    /// writer of `cover_width`, `cover_height`, `cover_accent` and `cover_thumb_path`.
    /// `source` claims `cover_path` only; the measurements have no origin to name.
    pub async fn set_cover(
        &self,
        book_id: i64,
        cover: &crate::images::CoverFile,
        source: Option<Source>,
    ) -> Result<()> {
        self.set_cover_as(book_id, cover, source, CoverRef::Keep)
            .await
    }

    /// [`Storage::set_cover`], also saying what the references of covers sync carries become in
    /// the same statement: with a sync and a fold of two books, the only writer of
    /// `reader_cover` and `file_cover`.
    pub(crate) async fn set_cover_as(
        &self,
        book_id: i64,
        cover: &crate::images::CoverFile,
        source: Option<Source>,
        reference: CoverRef<'_>,
    ) -> Result<()> {
        let metrics = cover.metrics;
        let (which, file) = match reference {
            CoverRef::Keep => ("keep", None),
            CoverRef::Provider => ("provider", None),
            CoverRef::Reader(file) => ("reader", Some(file)),
            CoverRef::File(file) => ("file", Some(file)),
        };
        let mut tx = begin::write(self.pool()).await?;
        sqlx::query(
            "UPDATE books SET cover_path = ?1, cover_thumb_path = ?2, cover_width = ?3,
                    cover_height = ?4, cover_accent = ?5, last_modified = ?6,
                    reader_cover = CASE ?8 WHEN 'provider' THEN NULL WHEN 'reader' THEN ?9
                                   ELSE reader_cover END,
                    file_cover = CASE ?8 WHEN 'provider' THEN NULL WHEN 'file' THEN ?9
                                 ELSE file_cover END
             WHERE id = ?7",
        )
        .bind(cover.path.display().to_string())
        .bind(cover.thumb_path.as_ref().map(|p| p.display().to_string()))
        .bind(metrics.map(|m| m.width))
        .bind(metrics.map(|m| m.height))
        .bind(metrics.map(|m| m.accent))
        .bind(now_unix())
        .bind(book_id)
        .bind(which)
        .bind(file)
        .execute(&mut *tx)
        .await?;
        if let Some(source) = source {
            field_provenance::stamp(&mut tx, book_id, &["cover_path"], source).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Returns a book to no known kind as the reader's say: it shows none, whatever a provider or
    /// a file says, until the reader says a kind or gives it back. Written even where the book
    /// shows none here, so it orders against an edit made elsewhere that has not arrived.
    /// Returns whether the book showed a kind.
    pub async fn clear_item_kind(&self, book_id: i64) -> Result<bool> {
        let mut tx = begin::write(self.pool()).await?;
        let had = shown_kind_in(&mut tx, book_id).await?.is_some();
        reader_values::say(&mut tx, book_id, reader_values::KIND, Some("")).await?;
        tx.commit().await?;
        Ok(had)
    }

    /// Gives a book's kind back to the providers: it shows what they or its file say, if
    /// anything, until the reader says a kind or clears it again. Written even where the reader
    /// said nothing of it here, so it orders against an act made elsewhere that has not
    /// arrived. Returns whether the reader had a kind or a clearing for it here.
    pub async fn reset_item_kind(&self, book_id: i64) -> Result<bool> {
        let mut tx = begin::write(self.pool()).await?;
        let had = reader_values::said(&mut tx, book_id, reader_values::KIND)
            .await?
            .is_some();
        reader_values::say(&mut tx, book_id, reader_values::KIND, None).await?;
        // A kind the reader gave before the reader's layer is `books.kind` under a `user` claim,
        // which would keep the providers' kind from being filled or merged in: given back, it
        // goes.
        let legacy = sqlx::query(
            "DELETE FROM field_provenance WHERE book_id = ? AND field = 'kind' AND source = ?",
        )
        .bind(book_id)
        .bind(Source::User.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if legacy > 0 {
            sqlx::query("UPDATE books SET kind = NULL, last_modified = ? WHERE id = ?")
                .bind(now_unix())
                .bind(book_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(had)
    }

    /// Lets go of the cover the reader chose for a book, so that it shows the cover taken from
    /// its file, if any, else its URL's. The reference sync carries it shows afterwards.
    pub(crate) async fn clear_reader_cover(&self, book_id: i64) -> Result<Option<Vec<u8>>> {
        let mut tx = begin::write(self.pool()).await?;
        sqlx::query(
            "UPDATE books SET reader_cover = NULL, last_modified = ?1
              WHERE id = ?2 AND reader_cover IS NOT NULL",
        )
        .bind(now_unix())
        .bind(book_id)
        .execute(&mut *tx)
        .await?;
        let shown: Option<Vec<u8>> =
            sqlx::query_scalar(&format!("SELECT {SHOWN_COVER} FROM books WHERE id = ?"))
                .bind(book_id)
                .fetch_one(&mut *tx)
                .await?;
        if shown.is_none() {
            sqlx::query(
                "UPDATE books SET cover_path = NULL, cover_thumb_path = NULL, cover_width = NULL,
                        cover_height = NULL, cover_accent = NULL
                  WHERE id = ?",
            )
            .bind(book_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(shown)
    }

    /// Books with a cover URL and no cover file here, most recently changed first, at most
    /// `limit`: what a sync hands back to fetch. Failed fetches are not remembered, so a URL that
    /// cannot be fetched keeps a place in this list; the limit bounds what that costs.
    /// A book whose cover is one sync carries is left out: that cover arrives by itself, and
    /// fetching from the URL would replace it.
    pub(crate) async fn covers_to_fetch(&self, limit: i64) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM books
              WHERE cover_url IS NOT NULL AND cover_path IS NULL
                AND reader_cover IS NULL AND file_cover IS NULL
              ORDER BY last_modified DESC, id DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(self.pool())
        .await?)
    }

    /// The books that show a cover sync carries, with the reference shown: one cover's or
    /// every cover's.
    pub(crate) async fn synced_covers(&self, reference: Option<&[u8]>) -> Result<Vec<SyncedCover>> {
        let rows: Vec<(i64, Vec<u8>, Option<String>)> = sqlx::query_as(&format!(
            "SELECT id, {SHOWN_COVER}, cover_path FROM books
              WHERE (?1 IS NULL AND (reader_cover IS NOT NULL OR file_cover IS NOT NULL))
                 OR reader_cover = ?1 OR (reader_cover IS NULL AND file_cover = ?1)
              ORDER BY id"
        ))
        .bind(reference)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(book_id, reference, cover_path)| SyncedCover {
                book_id,
                reference,
                cover_path,
            })
            .collect())
    }

    /// Every reference of a cover sync carries that some book names, shown or not.
    pub(crate) async fn named_covers(&self) -> Result<Vec<Vec<u8>>> {
        Ok(sqlx::query_scalar(
            "SELECT reader_cover FROM books WHERE reader_cover IS NOT NULL
             UNION SELECT file_cover FROM books WHERE file_cover IS NOT NULL",
        )
        .fetch_all(self.pool())
        .await?)
    }

    /// The SHA-256s, in hex, of the files the sync kernel still has to send to `library` from
    /// here, queued or parked.
    pub(crate) async fn queued_to_send(&self, library: LibraryId) -> Result<Vec<String>> {
        let mut conn = self.pool().acquire().await?;
        let hashes = fongo_sync_client::queued_uploads(&mut conn, library)
            .await
            .map_err(crate::sync::client_error)?;
        Ok(hashes.iter().map(super::sha256_hex).collect())
    }

    /// Whether a book names `reference` as a cover sync carries, shown or not.
    pub(crate) async fn cover_named(&self, reference: &[u8]) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT 1 FROM books WHERE reader_cover = ?1
             UNION ALL SELECT 1 FROM books WHERE file_cover = ?1 LIMIT 1",
        )
        .bind(reference)
        .fetch_optional(self.pool())
        .await?
        .is_some())
    }

    /// The cover paths of the books that name `reference` as a cover sync carries.
    pub(crate) async fn paths_naming(&self, reference: &[u8]) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT cover_path FROM books WHERE reader_cover = ?1 AND cover_path IS NOT NULL
             UNION SELECT cover_path FROM books WHERE file_cover = ?1 AND cover_path IS NOT NULL",
        )
        .bind(reference)
        .fetch_all(self.pool())
        .await?)
    }

    /// The reference of the cover sync carries that a book shows, if any.
    pub(crate) async fn shown_cover_of(&self, book_id: i64) -> Result<Option<Vec<u8>>> {
        Ok(sqlx::query_scalar::<_, Option<Vec<u8>>>(&format!(
            "SELECT {SHOWN_COVER} FROM books WHERE id = ?"
        ))
        .bind(book_id)
        .fetch_optional(self.pool())
        .await?
        .flatten())
    }

    /// Points a book whose cover sync carries at a file here holding its bytes, with what was
    /// measured of it, if it still shows `reference`. Only this device's columns: what it shows
    /// is not a change to the book.
    pub(crate) async fn show_synced_cover(
        &self,
        book_id: i64,
        reference: &[u8],
        cover: &crate::images::CoverFile,
    ) -> Result<bool> {
        let metrics = cover.metrics;
        let shown = sqlx::query(&format!(
            "UPDATE books SET cover_path = ?1, cover_thumb_path = ?2, cover_width = ?3,
                    cover_height = ?4, cover_accent = ?5
              WHERE id = ?6 AND {SHOWN_COVER} = ?7"
        ))
        .bind(cover.path.display().to_string())
        .bind(cover.thumb_path.as_ref().map(|p| p.display().to_string()))
        .bind(metrics.map(|m| m.width))
        .bind(metrics.map(|m| m.height))
        .bind(metrics.map(|m| m.accent))
        .bind(book_id)
        .bind(reference)
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(shown == 1)
    }

    /// Records that the cover of SHA-256 `sha256` was refused here.
    pub(crate) async fn decline_cover(&self, sha256: &[u8]) -> Result<()> {
        sqlx::query(
            "INSERT INTO declined_covers (sha256, declined_at) VALUES (?, ?)
             ON CONFLICT (sha256) DO NOTHING",
        )
        .bind(sha256)
        .bind(now_unix())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// The SHA-256s of every cover refused here, and whether a sync has said so of each.
    pub(crate) async fn declined_covers(&self) -> Result<HashMap<Vec<u8>, bool>> {
        let rows: Vec<(Vec<u8>, bool)> =
            sqlx::query_as("SELECT sha256, reported FROM declined_covers")
                .fetch_all(self.pool())
                .await?;
        Ok(rows.into_iter().collect())
    }

    /// Forgets refusals of covers no book names any more, and records that the rest were said.
    pub(crate) async fn settle_declined_covers(&self, named: &[Vec<u8>]) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        let declined: Vec<Vec<u8>> = sqlx::query_scalar("SELECT sha256 FROM declined_covers")
            .fetch_all(&mut *tx)
            .await?;
        for sha256 in declined {
            let still = named.iter().any(|n| n.as_slice() == sha256.as_slice());
            let sql = if still {
                "UPDATE declined_covers SET reported = 1 WHERE sha256 = ?"
            } else {
                "DELETE FROM declined_covers WHERE sha256 = ?"
            };
            sqlx::query(sql).bind(&sha256).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Whether the cover of SHA-256 `sha256` was refused here.
    pub(crate) async fn cover_declined(&self, sha256: &[u8]) -> Result<bool> {
        Ok(
            sqlx::query_scalar::<_, i64>("SELECT 1 FROM declined_covers WHERE sha256 = ?")
                .bind(sha256)
                .fetch_optional(self.pool())
                .await?
                .is_some(),
        )
    }

    /// The books whose cover this device held before covers synced and has not yet named, with
    /// their cover's path and whether it is the reader's own.
    pub(crate) async fn covers_to_name(&self) -> Result<Vec<(i64, Option<String>, bool)>> {
        Ok(sqlx::query_as(
            "SELECT b.id, b.cover_path, c.kind = 'reader'
               FROM cover_backfill c JOIN books b ON b.id = c.book_id
              ORDER BY b.id",
        )
        .fetch_all(self.pool())
        .await?)
    }

    /// Names a book's cover as the reader's (`reader`) or as its file's, only where that
    /// reference is still empty and the cover is as it was read, and forgets the book's place in
    /// [`Storage::covers_to_name`] either way. `named` is the cover's path as it was read, the
    /// same bytes stored under their content's name where that path was not already that, and
    /// their reference.
    pub(crate) async fn name_held_cover(
        &self,
        book_id: i64,
        reader: bool,
        named: Option<(&str, Option<&crate::images::CoverFile>, &[u8])>,
    ) -> Result<()> {
        let column = if reader { "reader_cover" } else { "file_cover" };
        let mut tx = begin::write(self.pool()).await?;
        if let Some((was, moved, reference)) = named {
            let named = sqlx::query(&format!(
                "UPDATE books SET {column} = ?1 WHERE id = ?2 AND {column} IS NULL AND cover_path = ?3"
            ))
            .bind(reference)
            .bind(book_id)
            .bind(was)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if named == 1
                && let Some(cover) = moved
            {
                let metrics = cover.metrics;
                sqlx::query(
                    "UPDATE books SET cover_path = ?1, cover_thumb_path = ?2, cover_width = ?3,
                            cover_height = ?4, cover_accent = ?5
                      WHERE id = ?6",
                )
                .bind(cover.path.display().to_string())
                .bind(cover.thumb_path.as_ref().map(|p| p.display().to_string()))
                .bind(metrics.map(|m| m.width))
                .bind(metrics.map(|m| m.height))
                .bind(metrics.map(|m| m.accent))
                .bind(book_id)
                .execute(&mut *tx)
                .await?;
            }
        }
        sqlx::query("DELETE FROM cover_backfill WHERE book_id = ?")
            .bind(book_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The file name of every cover and thumbnail a book refers to, whatever folder its stored
    /// path names.
    pub(crate) async fn cover_file_names(&self) -> Result<std::collections::HashSet<String>> {
        let rows: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT cover_path, cover_thumb_path FROM books
              WHERE cover_path IS NOT NULL OR cover_thumb_path IS NOT NULL",
        )
        .fetch_all(self.pool())
        .await?;
        let mut names = std::collections::HashSet::new();
        for (cover, thumb) in rows {
            let cover = cover.map(std::path::PathBuf::from);
            let derived = cover.as_deref().map(crate::images::thumb_path_of);
            for path in [cover, thumb.map(Into::into), derived]
                .into_iter()
                .flatten()
            {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    names.insert(name.to_owned());
                }
            }
        }
        Ok(names)
    }

    pub async fn cover_paths(&self) -> Result<Vec<(i64, Option<String>, Option<String>)>> {
        let rows = sqlx::query(
            "SELECT id, cover_path, cover_thumb_path FROM books
             WHERE cover_path IS NOT NULL OR cover_thumb_path IS NOT NULL",
        )
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| {
                Ok((
                    r.try_get("id")?,
                    r.try_get("cover_path")?,
                    r.try_get("cover_thumb_path")?,
                ))
            })
            .collect()
    }

    /// Re-points cover paths only; `last_modified`, provenance and measurements are untouched.
    pub async fn reroot_cover(
        &self,
        book_id: i64,
        cover_path: Option<&str>,
        cover_thumb_path: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE books SET cover_path = ?1, cover_thumb_path = ?2 WHERE id = ?3")
            .bind(cover_path)
            .bind(cover_thumb_path)
            .bind(book_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Books with a cover on disk and unmeasured; `cover_width IS NULL` means not measured, never no
    /// cover.
    pub async fn unmeasured_covers(&self) -> Result<Vec<(i64, String)>> {
        let rows = sqlx::query(
            "SELECT id, cover_path FROM books
              WHERE cover_path IS NOT NULL AND cover_width IS NULL
              ORDER BY id",
        )
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| Ok((r.try_get("id")?, r.try_get("cover_path")?)))
            .collect()
    }

    /// Books whose filing keys were never computed (`sort_author IS NULL`); `sort_title` rides along,
    /// as one
    /// statement writes both.
    pub async fn stale_sort_keys(&self) -> Result<Vec<i64>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM books WHERE sort_author IS NULL ORDER BY id")
                .fetch_all(self.pool())
                .await?,
        )
    }

    /// Recomputes both filing keys for one book; the only writer of `sort_title` and `sort_author`.
    pub async fn refresh_sort_keys_of(&self, book_id: i64) -> Result<()> {
        let mut tx = begin::write(self.pool()).await?;
        refresh_sort_keys(&mut tx, book_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Recomputes filing keys for books that lack them; returns rows written. Idempotent.
    pub async fn rebuild_sort_keys(&self) -> Result<usize> {
        let stale = self.stale_sort_keys().await?;
        for id in &stale {
            self.refresh_sort_keys_of(*id).await?;
        }
        Ok(stale.len())
    }

    /// Removes a book for good at once, as a removal for good does, wherever it is; returns its
    /// cover path only when no other book uses it, since covers are shared by content hash. For
    /// tests, behind `internals`: a shipped build removes a book for good only through the
    /// engine's removal, which syncs first.
    #[cfg(any(test, feature = "internals"))]
    #[doc(hidden)]
    pub async fn delete_book(&self, id: i64) -> Result<Option<String>> {
        let mut tx = begin::write(self.pool()).await?;
        let removed = super::removals::remove_for_good_in(&mut tx, id, self.removal_now()).await?;
        tx.commit().await?;
        Ok(removed.orphaned_cover)
    }
}

/// How a fold of two books ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fold {
    /// The reader's ([`Storage::merge_books`]): `dst`'s details win, and where sync refuses, the
    /// row removed is deleted.
    Manual,
    /// Two books found to be one item: a value the user gave either book wins over one they did
    /// not, then `dst`'s; where sync refuses, the fold returns `None` for the caller to undo.
    Join,
}

/// [`Storage::merge_books`] on a connection in the caller's transaction, `src != dst`.
pub(crate) async fn fold_books(
    conn: &mut SqliteConnection,
    src: i64,
    dst: i64,
    how: Fold,
) -> Result<Option<MergeReport>> {
    let mut report = MergeReport {
        remains: dst,
        ..MergeReport::default()
    };
    let sql = format!("SELECT {BOOK_COLUMNS} {BOOK_FROM} WHERE books.id = ?");
    let Some(keep_row) = sqlx::query(&sql)
        .bind(dst)
        .fetch_optional(&mut *conn)
        .await?
    else {
        // Nothing stored tells a repeat of a fold that kept `src`'s row from a wrong id.
        let src_here = sqlx::query_scalar::<_, i64>("SELECT 1 FROM books WHERE id = ?")
            .bind(src)
            .fetch_optional(&mut *conn)
            .await?
            .is_some();
        return Err(EngineError::NotFound(if src_here {
            format!(
                "book id {dst}; if it was already folded together with book {src}, \
                 book {src} is the one that remains"
            )
        } else {
            format!("book id {dst}")
        }));
    };
    let Some(other_row) = sqlx::query(&sql)
        .bind(src)
        .fetch_optional(&mut *conn)
        .await?
    else {
        // Already merged or never existed: an empty report makes merging twice equal merging once.
        return Ok(Some(report));
    };
    let other = row_to_book(&other_row)?;
    let held = row_to_book(&keep_row)?;
    let isbns = isbn_pairs(&held, &other);
    let (keep, user_wins) = kept_details(conn, held, &other, how).await?;
    report.src_existed = true;

    let (stays, goes) = super::survivor(conn, "books", dst, src).await?;
    report.remains = stays;
    let covers = merged_covers(conn, dst, src).await?;
    let twins = move_dependents(conn, goes, stays, dst, &mut report).await?;

    move_field_claims(conn, (goes, stays, dst), &keep, &other, &user_wins).await?;

    // `goes` before the remaining row's details: isbn_10 and isbn_13 are UNIQUE, so the
    // remaining row cannot take an ISBN `goes` still holds.
    let created: i64 = sqlx::query_scalar("SELECT created_at FROM books WHERE id = ?")
        .bind(stays)
        .fetch_one(&mut *conn)
        .await?;
    // A rescued book's ISBN, held while it is in Recently deleted, comes with it.
    sqlx::query(
        "UPDATE books SET held_isbn = (SELECT held_isbn FROM books WHERE id = ?1)
          WHERE id = ?2 AND held_isbn IS NULL",
    )
    .bind(goes)
    .bind(stays)
    .execute(&mut *conn)
    .await?;
    // The kept details are written over the remaining row below.
    give_up_isbns_spelt_otherwise(conn, goes, &isbns).await?;
    let mark = ids_gone_mark(conn).await?;
    let Some(declared) = fold_book_away(conn, how, stays, goes, &twins).await? else {
        return Ok(None);
    };

    // `dst` wins and `src` fills only what `dst` lacks, whichever row remains. The user guard is
    // off; both books are ours. Once declared one, the remaining row shows each field's latest
    // write of either book, so `dst`'s values are written over it before `src` fills the gaps.
    // A join writes `keep` whole either way: it may hold values of `src`'s the user gave.
    let writes: &[(Winner, &Book)] = if declared || how == Fold::Join {
        &[(Winner::Incoming, &keep), (Winner::Stored, &other)]
    } else if stays == dst {
        &[(Winner::Stored, &other)]
    } else {
        &[(Winner::Incoming, &keep)]
    };
    let (modified, id_param) = tail_params();
    for &(winner, incoming) in writes {
        let write = format!(
            "UPDATE books SET {}, last_modified = {modified} WHERE id = {id_param}",
            merge_set(winner, Guard::NONE, |i, _| format!("?{}", i + 1))
        );
        bind_merge_columns(sqlx::query(&write), incoming)?
            .bind(now_unix())
            .bind(stays)
            .execute(&mut *conn)
            .await?;
    }
    if declared {
        sqlx::query("UPDATE books SET created_at = ? WHERE id = ?")
            .bind(created)
            .bind(stays)
            .execute(&mut *conn)
            .await?;
        // The kernel's fold may have given `stays` the other book's date: one it never showed.
        forget_dates_since(conn, stays, mark).await?;
    }
    if stays != dst {
        // Kept only where `dst`'s claim on it came along; otherwise re-derived below.
        sqlx::query("UPDATE books SET sort_title = ? WHERE id = ?")
            .bind(&keep.sort_title)
            .bind(stays)
            .execute(&mut *conn)
            .await?;
    }

    carry_cover_metrics(conn, &keep, &other, goes, stays).await?;

    // Covers are content-addressed, so another book may share `src`'s file; only report a path nothing
    // else references.
    if keep.cover_path.is_some()
        && let Some(src_cover) = &other.cover_path
    {
        let others: i64 = sqlx::query_scalar("SELECT count(*) FROM books WHERE cover_path = ?")
            .bind(src_cover)
            .fetch_one(&mut *conn)
            .await?;
        // A file the merged book still names as a cover sync carries is not orphaned.
        let named = [&covers.0, &covers.1]
            .into_iter()
            .flatten()
            .any(|r| super::synced::shows(Some(src_cover), r));
        if others == 0 && !named {
            report.orphaned_cover = Some(src_cover.clone());
        }
    }

    write_covers(conn, stays, &covers).await?;
    super::removals::show_folded(conn, stays).await?;

    // Filing keys are re-derived from the merged row: it may have taken the other's title or authors.
    refresh_sort_keys(conn, stays).await?;

    Ok(Some(report))
}

/// The two books' values of `isbn_10`, then of `isbn_13`.
fn isbn_pairs(a: &Book, b: &Book) -> [(Option<String>, Option<String>); 2] {
    [
        (a.isbn_10.clone(), b.isbn_10.clone()),
        (a.isbn_13.clone(), b.isbn_13.clone()),
    ]
}

/// Clears in `goes` each ISBN column whose pair ([`isbn_pairs`]) is one ISBN spelt two ways.
/// Sync declares two rows one only where an identity column both fill is written alike.
async fn give_up_isbns_spelt_otherwise(
    conn: &mut SqliteConnection,
    goes: i64,
    isbns: &[(Option<String>, Option<String>); 2],
) -> Result<()> {
    for (col, (a, b)) in ["isbn_10", "isbn_13"].into_iter().zip(isbns) {
        if let (Some(a), Some(b)) = (a, b)
            && a != b
            && same_isbn(a, b)
        {
            sqlx::query(&format!("UPDATE books SET {col} = NULL WHERE id = ?"))
                .bind(goes)
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

/// The kind `book_id` shows, if any.
async fn shown_kind_in(conn: &mut SqliteConnection, book_id: i64) -> Result<Option<String>> {
    Ok(sqlx::query_scalar::<_, Option<String>>(&format!(
        "SELECT {} FROM books WHERE books.id = ?",
        reader_values::kind_sql("books")
    ))
    .bind(book_id)
    .fetch_optional(&mut *conn)
    .await?
    .flatten())
}

/// What a fold keeps of `keep` (`dst`'s row), and, for a join, the columns whose values it takes
/// from `other` (`src`'s) because the user gave them there and not on `keep`.
async fn kept_details(
    conn: &mut SqliteConnection,
    mut keep: Book,
    other: &Book,
    how: Fold,
) -> Result<(Book, Vec<&'static str>)> {
    let (Some(src), Some(dst)) = (other.id, keep.id) else {
        return Ok((keep, Vec::new()));
    };
    let user_wins = match how {
        Fold::Manual => Vec::new(),
        Fold::Join => only_user_owned(conn, src, dst).await?,
    };
    for col in &user_wins {
        if let Some(rule) = MERGE_RULES.iter().find(|r| r.col == *col) {
            match rule.federated {
                Federated::Fill(take) | Federated::Prefer(_, take) | Federated::WithPair(take) => {
                    take(&mut keep, other);
                }
                Federated::Local => {}
            }
        }
    }
    Ok((keep, user_wins))
}

/// Claims travel with the values they attribute: the gaps' when `dst`'s row remains, and every
/// field `dst` says when `src`'s row remains and takes `dst`'s details. A join's user-owned
/// values keep their `user` claims, wherever they were.
async fn move_field_claims(
    conn: &mut SqliteConnection,
    (goes, stays, dst): (i64, i64, i64),
    keep: &Book,
    other: &Book,
    user_wins: &[&'static str],
) -> Result<()> {
    if stays == dst {
        field_provenance::move_claims(conn, goes, stays, &gap_fields(keep, other)).await?;
        field_provenance::take_claims(conn, goes, stays, user_wins).await
    } else {
        let mut said = fields_said(keep);
        said.retain(|f| !user_wins.contains(f));
        said.push("sort_title");
        field_provenance::take_claims(conn, goes, stays, &said).await
    }
}

/// Cover metrics describe the file they were measured from, so they come with it from the row
/// removed.
async fn carry_cover_metrics(
    conn: &mut SqliteConnection,
    keep: &Book,
    other: &Book,
    goes: i64,
    stays: i64,
) -> Result<()> {
    let cover_from = if keep.cover_path.is_some() {
        keep
    } else {
        other
    };
    if cover_from.id == Some(goes) && cover_from.cover_path.is_some() {
        sqlx::query(
            "UPDATE books SET cover_width = ?1, cover_height = ?2, cover_accent = ?3,
                    cover_thumb_path = ?4 WHERE id = ?5",
        )
        .bind(cover_from.cover_width)
        .bind(cover_from.cover_height)
        .bind(cover_from.cover_accent)
        .bind(cover_from.cover_thumb_path.clone())
        .bind(stays)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Whether two of `books` hold different values the user gave for one merge column, a pair
/// counting as one: folding them automatically would drop one, so the reader chooses.
pub(crate) async fn user_values_differ(conn: &mut SqliteConnection, books: &[i64]) -> Result<bool> {
    let sql = format!("SELECT {BOOK_COLUMNS} {BOOK_FROM} WHERE books.id = ?");
    let mut held: Vec<(Book, Vec<String>)> = Vec::with_capacity(books.len());
    for &id in books {
        let Some(row) = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
        else {
            continue;
        };
        let owned: Vec<String> = sqlx::query_scalar(
            "SELECT field FROM field_provenance WHERE book_id = ? AND source = 'user'",
        )
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        held.push((row_to_book(&row)?, owned));
    }
    let unit = |rule: &Rule| std::iter::once(rule.col).chain(rule.pair);
    for (i, (a, a_owns)) in held.iter().enumerate() {
        for (b, b_owns) in &held[i + 1..] {
            // A clearing is a say; a giving back is none.
            if let (Some(x), Some(y)) = (&a.reader_kind, &b.reader_kind)
                && x != y
            {
                return Ok(true);
            }
            for rule in MERGE_RULES.iter() {
                if rule.col == reader_values::KIND {
                    continue;
                }
                let owns = |owned: &Vec<String>| unit(rule).any(|c| owned.iter().any(|o| o == c));
                if !(owns(a_owns) && owns(b_owns)) {
                    continue;
                }
                // ISBNs that name one book are one value, whatever their form.
                let differ = if rule.col.starts_with("isbn_") {
                    super::identifiers::isbns_differ(
                        &(a.isbn_10.clone(), a.isbn_13.clone()),
                        &(b.isbn_10.clone(), b.isbn_13.clone()),
                    )
                } else {
                    let values = |book: &Book| -> Vec<Option<String>> {
                        unit(rule).map(|c| field_value(book, c)).collect()
                    };
                    values(a) != values(b)
                };
                if differ {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// The merge columns the user owns on `src` and not on `dst`, either half of a pair counting for
/// both, so a pair moves whole.
async fn only_user_owned(
    conn: &mut SqliteConnection,
    src: i64,
    dst: i64,
) -> Result<Vec<&'static str>> {
    let mut out = Vec::new();
    for rule in MERGE_RULES.iter() {
        // The reader's kind is in the reader's layer, which the fold moves itself.
        if matches!(rule.federated, Federated::Local) || rule.col == reader_values::KIND {
            continue;
        }
        let halves = std::iter::once(rule.col).chain(rule.pair);
        let (mut on_src, mut on_dst) = (false, false);
        for col in halves {
            on_src |= field_provenance::user_owns_now(conn, src, col).await?;
            on_dst |= field_provenance::user_owns_now(conn, dst, col).await?;
        }
        if on_src && !on_dst {
            out.push(rule.col);
        }
    }
    Ok(out)
}

/// Ends the fold of book `goes` into `stays` as `how` asks ([`super::fold_away`]): `Some(true)`
/// where declared one, `None` where a join was refused. A highlight both books held (`twins`, each
/// emptied into its twin) is left under `goes`: once the books are declared one, sync finds it one
/// with its twin by their identity, on every device, so a reference made anywhere to either names
/// the one kept, and keeps either row. Where it does not, it is deleted, as without sync.
async fn fold_book_away(
    conn: &mut SqliteConnection,
    how: Fold,
    stays: i64,
    goes: i64,
    twins: &[i64],
) -> Result<Option<bool>> {
    let leave = ["highlights"];
    let declared = match how {
        Fold::Manual => Some(super::fold_away(conn, "books", stays, goes, &leave).await?),
        Fold::Join => super::fold_away_unless_refused(conn, "books", stays, goes, &leave).await?,
    };
    if declared.is_some() {
        // Sync may have kept either row already; delete only a twin that still has its pair.
        for twin in twins {
            sqlx::query(
                "DELETE FROM highlights WHERE id = ?1 AND EXISTS (
                     SELECT 1 FROM highlights o, highlights t
                      WHERE t.id = ?1 AND o.id <> t.id AND o.book_id = ?2
                        AND o.identity_hash = t.identity_hash)",
            )
            .bind(twin)
            .bind(stays)
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(declared)
}

/// `merge_books`' first half: everything that names the book `goes` is moved to `stays`, before
/// `goes` is deleted, because deleting first would cascade. `keep` is the book of the two whose
/// details the fold keeps.
/// Returns the highlights of `goes` that `stays` holds too, each emptied into its twin and left
/// for the caller.
async fn move_dependents(
    conn: &mut SqliteConnection,
    goes: i64,
    stays: i64,
    keep: i64,
    report: &mut MergeReport,
) -> Result<Vec<i64>> {
    // A highlight's hash does not name its book, so the same highlight on both books collides.
    let rows = sqlx::query("SELECT id, identity_hash FROM highlights WHERE book_id = ?")
        .bind(goes)
        .fetch_all(&mut *conn)
        .await?;
    let mut twins = Vec::new();
    for r in &rows {
        let id: i64 = r.try_get("id")?;
        let hash: String = r.try_get("identity_hash")?;
        let held: Option<i64> =
            sqlx::query_scalar("SELECT id FROM highlights WHERE book_id = ? AND identity_hash = ?")
                .bind(stays)
                .bind(&hash)
                .fetch_optional(&mut *conn)
                .await?;
        match held {
            Some(keep) => {
                move_highlight_dependents(conn, id, keep).await?;
                twins.push(id);
                report.highlights_dropped += 1;
            }
            None => {
                sqlx::query("UPDATE highlights SET book_id = ? WHERE id = ?")
                    .bind(stays)
                    .bind(id)
                    .execute(&mut *conn)
                    .await?;
                report.highlights_moved += 1;
            }
        }
    }

    report.notes_moved = sqlx::query("UPDATE notes SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?
        .rows_affected() as usize;

    report.flashcards_dropped = sqlx::query(
        "DELETE FROM flashcards WHERE book_id = ?1
         AND word IN (SELECT word FROM flashcards WHERE book_id = ?2)",
    )
    .bind(goes)
    .bind(stays)
    .execute(&mut *conn)
    .await?
    .rows_affected() as usize;
    report.flashcards_moved = sqlx::query("UPDATE flashcards SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?
        .rows_affected() as usize;

    // Two open readings would violate `idx_readings_one_open`: close the older as `abandoned` first,
    // before the move and before the delete of `goes` cascades its readings away.
    let open: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT id, COALESCE(started_at, created_at) FROM readings
          WHERE book_id IN (?1, ?2) AND finished_at IS NULL",
    )
    .bind(goes)
    .bind(stays)
    .fetch_all(&mut *conn)
    .await?;
    if let [(a, a_began), (b, b_began)] = open[..] {
        let older = match a_began.cmp(&b_began) {
            std::cmp::Ordering::Less => a,
            std::cmp::Ordering::Greater => b,
            std::cmp::Ordering::Equal => super::survivor(conn, "readings", a, b).await?.0,
        };
        super::readings::give_up_open_reading(conn, older).await?;
    }
    report.readings_moved = sqlx::query("UPDATE readings SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?
        .rows_affected() as usize;

    report.device_links_moved = sqlx::query("UPDATE device_books SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?
        .rows_affected() as usize;

    copies::repoint_copies(conn, goes, stays).await?;

    // `book_files` cascades on `books`: left alone, its rows would be deleted with `goes` while the
    // bytes stay on disk.
    // Plain UPDATE: the sha256 is the primary key, so two books cannot both hold one file.
    report.files_moved = sqlx::query("UPDATE book_files SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?
        .rows_affected() as usize;

    sqlx::query("UPDATE OR IGNORE store_files SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    same_bytes_left(conn, goes, stays).await?;

    // `external_ids`, `book_tags` and `reading_events` cascade on `books`; losing `external_ids`
    // would make the next Goodreads import recreate the duplicate. `UPDATE OR IGNORE` where a key
    // names the book: both books on one shelf is ordinary, and a day logged for both from one
    // source keeps the remaining book's.
    for sql in [
        "UPDATE external_ids SET book_id = ? WHERE book_id = ?",
        "UPDATE OR IGNORE book_tags SET book_id = ? WHERE book_id = ?",
        "UPDATE OR IGNORE reading_events SET book_id = ? WHERE book_id = ?",
    ] {
        sqlx::query(sql)
            .bind(stays)
            .bind(goes)
            .execute(&mut *conn)
            .await?;
    }

    // List entries cascade too: repoint them, keeping the earlier position.
    super::lists::repoint_entries(conn, goes, stays).await?;
    // References too: a link to either book names the one that remains.
    super::refs::move_refs(conn, crate::refs::RefKind::Item, goes, stays).await?;

    super::moments::repoint_book(conn, goes, stays).await?;
    super::duplicates::carry_marks(conn, DuplicateKind::Books, goes, stays).await?;
    super::zotero::follow_folds_in(conn, &[(goes, stays)]).await?;
    super::item_fields::repoint_items(conn, goes, stays, keep).await?;
    Ok(twins)
}

/// Makes each record of the book store still on `goes`, which holds bytes `stays` holds too, a
/// file of no book, named by no synced field, as a removal leaves one. Its file stays where it
/// is, and stays recorded: sync would otherwise make it one record with `stays`'s and drop its
/// place. `stays`'s record takes its place, and an ask for it, where it has none.
async fn same_bytes_left(conn: &mut SqliteConnection, goes: i64, stays: i64) -> Result<()> {
    let left: Vec<i64> = sqlx::query_scalar("SELECT id FROM store_files WHERE book_id = ?")
        .bind(goes)
        .fetch_all(&mut *conn)
        .await?;
    for file in left {
        hand_place_to(conn, file, stays).await?;
    }
    sqlx::query(
        "UPDATE store_files
            SET book_id = NULL, content = NULL,
                unreferenced_since = coalesce(unreferenced_since, ?2)
          WHERE book_id = ?1",
    )
    .bind(goes)
    .bind(now_unix())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Gives the place and the ask here of the record `file` to `book`'s record of the same bytes,
/// each where that record has none.
pub(crate) async fn hand_place_to(conn: &mut SqliteConnection, file: i64, book: i64) -> Result<()> {
    for table in ["store_file_places", "store_file_asks"] {
        sqlx::query(&format!(
            "UPDATE OR IGNORE {table}
                SET file_id = (SELECT s.id FROM store_files g JOIN store_files s
                                   ON s.sha256 = g.sha256 AND s.book_id = ?2
                                WHERE g.id = ?1)
              WHERE file_id = ?1
                AND EXISTS (SELECT 1 FROM store_files g JOIN store_files s
                                   ON s.sha256 = g.sha256 AND s.book_id = ?2
                             WHERE g.id = ?1)"
        ))
        .bind(file)
        .bind(book)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One ISBN in its two forms, each spelt any way, is one ISBN; a `979` ISBN-13 has no
    /// ISBN-10, and two ISBNs are two.
    #[test]
    fn an_isbn_is_one_in_either_form_and_any_spelling() {
        for (a, b) in [
            ("1900000172", "9781900000178"),
            ("1-900000-17-2", "978-1-900000-17-8"),
            ("0-8044-2957-x", "9780804429573"),
            ("978 1 900000 17 8", "9781900000178"),
        ] {
            assert!(same_isbn(a, b), "{a} {b}");
            assert!(same_isbn(b, a), "{b} {a}");
        }
        for (a, b) in [
            ("9791032305690", "1032305690"),
            ("9781900000178", "9780316769488"),
            ("1900000172", "0316769487"),
        ] {
            assert!(!same_isbn(a, b), "{a} {b}");
            assert!(!same_isbn(b, a), "{b} {a}");
        }
    }

    /// A column's ISBN compares in SQL as `isbn_spelling` spells it, whatever comes before a
    /// colon in it: a book whose ISBN was typed after `ISBN:` is found by that ISBN in either
    /// form.
    #[tokio::test]
    async fn an_isbn_is_spelt_alike_in_sql_and_in_rust() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        for typed in [
            "ISBN: 978-1-900000-17-8",
            "urn:isbn:1900000172",
            "isbn:0-8044-2957-x",
            "978 1 900000 17 8",
            "a:b:9781900000178",
            "9781900000178\t",
            "\r\n1900000172",
            "ISBN:",
            ":",
            "",
            "Middlemarch",
        ] {
            let sql: String = sqlx::query_scalar(&format!("SELECT {}", isbn_spelling_sql("?1")))
                .bind(typed)
                .fetch_one(s.pool())
                .await
                .unwrap();
            assert_eq!(sql, isbn_spelling(typed), "{typed:?}");
        }
        let id = s
            .upsert_book(
                &Book {
                    isbn_13: Some("ISBN: 978-1-900000-17-8".into()),
                    ..sample()
                },
                None,
            )
            .await
            .unwrap();
        for isbn in ["9781900000178", "1900000172", "urn:isbn:978-1900000178"] {
            let found = s.find_book_by_isbn(isbn).await.unwrap();
            assert_eq!(found.and_then(|b| b.id), Some(id), "{isbn}");
        }
    }

    /// Each index of ISBN spellings is on the expression [`isbn_spelling_sql`] writes for its
    /// column, the one the lookups name, so SQLite can use it: a change to the function that the
    /// migration does not follow is caught here.
    #[tokio::test]
    async fn the_indexes_of_isbn_spellings_are_on_the_expression_the_lookups_name() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let squeeze = |sql: &str| sql.split_whitespace().collect::<Vec<_>>().join(" ");
        for col in ["isbn_10", "isbn_13"] {
            let name = format!("idx_books_{col}_spelt");
            let sql: String = sqlx::query_scalar(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?",
            )
            .bind(&name)
            .fetch_one(s.pool())
            .await
            .unwrap();
            assert_eq!(
                squeeze(&sql),
                squeeze(&format!(
                    "CREATE INDEX {name} ON books({}) WHERE {col} IS NOT NULL",
                    isbn_spelling_sql(col)
                ))
            );
        }
    }

    /// The books holding an ISBN, as a save and a join ask for them, are found through the
    /// indexes of spellings and never by reading every book.
    #[tokio::test]
    async fn isbn_holders_are_looked_up_through_the_indexes_of_spellings() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        for live in [false, true] {
            let plan: Vec<String> =
                sqlx::query(&format!("EXPLAIN QUERY PLAN {}", spelt_holders_sql(live)))
                    .bind("[\"9781900000178\"]")
                    .fetch_all(s.pool())
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| row.try_get::<String, _>("detail").unwrap())
                    .collect();
            let plan = plan.join("\n");
            for index in ["idx_books_isbn_10_spelt", "idx_books_isbn_13_spelt"] {
                assert!(
                    plan.contains(&format!("SEARCH books USING INDEX {index}")),
                    "live: {live}\n{plan}"
                );
            }
            assert!(!plan.contains("SCAN books"), "live: {live}\n{plan}");
        }
    }

    /// A record carrying both forms of an ISBN that two books hold, one form each, is written
    /// onto the book holding the ISBN-13, and the ISBN-10 the other holds is not given to it,
    /// however either spells its ISBN.
    #[tokio::test]
    async fn a_record_of_an_isbn_two_books_hold_a_form_each_is_written_onto_the_isbn_13s() {
        for (thirteen, ten) in [
            ("9781900000178", "1900000172"),
            ("978-1-900000-17-8", "1-900000-17-2"),
            ("978-1-900000-17-8", "1900000172"),
        ] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let a = s
                .upsert_book(
                    &Book {
                        isbn_13: Some(thirteen.into()),
                        ..sample()
                    },
                    None,
                )
                .await
                .unwrap();
            let b = s
                .upsert_book(
                    &Book {
                        title: Some("Middlemarch: A Study of Provincial Life".into()),
                        authors: vec!["George Eliot".into()],
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
            // As a sync leaves them: each device gave the book one form.
            sqlx::query("UPDATE books SET isbn_10 = ? WHERE id = ?")
                .bind(ten)
                .bind(b)
                .execute(s.pool())
                .await
                .unwrap();
            let record = Book {
                isbn_10: Some("1900000172".into()),
                isbn_13: Some("9781900000178".into()),
                publisher: Some("Penguin".into()),
                ..sample()
            };
            let id = s
                .upsert_book(&record, Some(Source::OpenLibrary))
                .await
                .unwrap();
            assert_eq!(id, a, "{thirteen}");
            for (book, isbns) in [
                (a, (None, Some(thirteen.to_owned()))),
                (b, (Some(ten.to_owned()), None)),
            ] {
                let held: (Option<String>, Option<String>) =
                    sqlx::query_as("SELECT isbn_10, isbn_13 FROM books WHERE id = ?")
                        .bind(book)
                        .fetch_one(s.pool())
                        .await
                        .unwrap();
                assert_eq!(held, isbns, "{thirteen}");
            }
            let publisher = s.get_book(a).await.unwrap().and_then(|b| b.publisher);
            assert_eq!(publisher.as_deref(), Some("Penguin"));
        }
    }

    fn sample() -> Book {
        Book {
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            isbn_13: Some("9781900000178".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn upsert_merges_without_clobbering() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut b = sample();
        b.description = Some("A sweeping saga.".into());
        let id1 = s.upsert_book(&b, None).await.unwrap();

        let mut b2 = sample();
        b2.page_count = Some(490);
        let id2 = s.upsert_book(&b2, None).await.unwrap();
        assert_eq!(id1, id2);

        let got = s.get_book(id1).await.unwrap().unwrap();
        assert_eq!(got.description.as_deref(), Some("A sweeping saga."));
        assert_eq!(got.page_count, Some(490));
        assert_eq!(got.authors, vec!["George Eliot".to_string()]);
    }

    #[tokio::test]
    async fn enrich_merges_a_partial_record_exactly_as_the_upsert_does() {
        let mut full = sample();
        full.description = Some("A sweeping saga.".into());
        full.publisher = Some("Blackwood".into());
        full.page_count = Some(490);

        let partial = Book {
            title: None,
            isbn_13: full.isbn_13.clone(),
            publish_year: Some(2017),
            language: Some("en".into()),
            ..Default::default()
        };

        let (by_upsert, prov_upsert) = {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = s
                .upsert_book(&full, Some(Source::GoogleBooks))
                .await
                .unwrap();
            assert_eq!(
                s.upsert_book(&partial, Some(Source::OpenLibrary))
                    .await
                    .unwrap(),
                id
            );
            (
                s.get_book(id).await.unwrap().unwrap(),
                sources(&s, id).await,
            )
        };
        let (by_enrich, prov_enrich) = {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = s
                .upsert_book(&full, Some(Source::GoogleBooks))
                .await
                .unwrap();
            s.enrich_book(id, &partial, Some(Source::OpenLibrary))
                .await
                .unwrap();
            (
                s.get_book(id).await.unwrap().unwrap(),
                sources(&s, id).await,
            )
        };

        for (name, a, b) in [
            ("title", by_upsert.title.clone(), by_enrich.title.clone()),
            (
                "publisher",
                by_upsert.publisher.clone(),
                by_enrich.publisher.clone(),
            ),
            (
                "description",
                by_upsert.description.clone(),
                by_enrich.description.clone(),
            ),
            (
                "language",
                by_upsert.language.clone(),
                by_enrich.language.clone(),
            ),
        ] {
            assert_eq!(a, b, "{name} merged differently");
        }
        assert_eq!(by_upsert.authors, by_enrich.authors);
        assert_eq!(by_upsert.page_count, by_enrich.page_count);
        assert_eq!(by_upsert.publish_year, by_enrich.publish_year);
        // Guards against both blanking everything, which would pass a same-vs-same assertion.
        assert_eq!(by_enrich.title.as_deref(), Some("Middlemarch"));
        assert_eq!(by_enrich.authors, vec!["George Eliot".to_string()]);
        assert_eq!(by_enrich.page_count, Some(490));
        assert_eq!(by_enrich.publish_year, Some(2017));

        assert_eq!(prov_upsert, prov_enrich, "provenance stamped differently");
        assert!(
            prov_enrich.contains(&("publish_year".into(), "openlibrary".into())),
            "the field the partial record supplied is claimed by it: {prov_enrich:?}"
        );
        assert!(
            prov_enrich.contains(&("description".into(), "googlebooks".into())),
            "a field the partial record is silent about keeps its claim: {prov_enrich:?}"
        );
    }

    #[tokio::test]
    async fn enrich_updates_an_isbn_less_book_where_upsert_would_duplicate_it() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s
            .upsert_book(
                &Book {
                    title: Some("Untitled Draft".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();

        s.enrich_book(
            id,
            &Book {
                publisher: Some("Self".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            s.list_books(&BookQuery::new(10, BookSort::Title))
                .await
                .unwrap()
                .len(),
            1
        );
        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.publisher.as_deref(), Some("Self"));
        assert_eq!(got.title.as_deref(), Some("Untitled Draft"));

        s.upsert_book(
            &Book {
                id: Some(id),
                publisher: Some("Self".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            s.list_books(&BookQuery::new(10, BookSort::Title))
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn upsert_branches_on_isbn10() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let b = Book {
            title: Some("X".into()),
            isbn_10: Some("0306406152".into()),
            ..Default::default()
        };
        let id1 = s.upsert_book(&b, None).await.unwrap();
        let id2 = s.upsert_book(&b, None).await.unwrap();
        assert_eq!(id1, id2);
        let found = s.find_book_by_isbn("0306406152").await.unwrap();
        assert!(found.is_some());
    }

    #[tokio::test]
    async fn progress_and_finish_flow() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();
        let b = s.update_progress(id, Some(100), None).await.unwrap();
        assert_eq!(b.current_page, Some(100));
        assert!(!b.finished);
        assert!(b.date_started.is_some());

        let b = s.update_progress(id, None, Some(true)).await.unwrap();
        assert!(b.finished);
        assert!(b.date_finished.is_some());
        assert_eq!(b.current_page, Some(100));
    }

    #[tokio::test]
    async fn a_provider_upsert_never_touches_reading_state() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();
        s.update_progress(id, Some(100), Some(true)).await.unwrap();
        let before = s.list_readings(id).await.unwrap();

        let refreshed = Book {
            page_count: Some(490),
            current_page: Some(1),
            finished: false,
            date_started: Some(1),
            date_finished: Some(2),
            ..sample()
        };
        assert_eq!(s.upsert_book(&refreshed, None).await.unwrap(), id);

        let b = s.get_book(id).await.unwrap().unwrap();
        assert!(b.finished, "a provider upsert must not un-finish a book");
        assert_eq!(b.current_page, Some(100));
        assert_eq!(b.page_count, Some(490), "metadata still lands");
        assert_eq!(s.list_readings(id).await.unwrap(), before);

        let fresh = s
            .upsert_book(
                &Book {
                    title: Some("Never opened".into()),
                    current_page: Some(42),
                    finished: true,
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        assert!(s.list_readings(fresh).await.unwrap().is_empty());
        let b = s.get_book(fresh).await.unwrap().unwrap();
        assert_eq!(b.current_page, None);
        assert!(!b.finished);
    }

    use crate::storage::{LinkedBy, NewHighlight, Reading};

    fn hl(text: &str, datetime: &str) -> NewHighlight {
        NewHighlight {
            text: text.into(),
            chapter: None,
            page: Some(1),
            pos0: Some(format!("/body/p[1]/text().{}", text.len())),
            pos1: None,
            ko_datetime: Some(datetime.into()),
            ko_datetime_updated: None,
            color: None,
            note: None,
            source: "koreader".into(),
        }
    }

    async fn book(s: &Storage, title: &str) -> i64 {
        s.upsert_book(
            &Book {
                title: Some(title.into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
    }

    async fn count(s: &Storage, sql: &str, id: i64) -> i64 {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn merge_moves_everything_and_drops_the_identity_collision() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        // `dst` first, so its row is the older and remains, and the counts are of `src`'s.
        let dst = book(&s, "Middlemarch").await;
        let src = book(&s, "Middlemarch (dupe)").await;

        // Same annotation on both sides: it differs only because `book_id` feeds the hash.
        let shared = hl(
            "We are all of us born in moral stupidity.",
            "2026-01-05 21:14:08",
        );
        let only_on_src = hl("middlemarch", "2026-01-06 08:02:11");
        s.insert_highlight(dst, &shared).await.unwrap();
        let src_shared = s.insert_highlight(src, &shared).await.unwrap().unwrap();
        s.insert_highlight(src, &only_on_src).await.unwrap();

        s.insert_flashcard(src, Some(src_shared), "middlemarch", None)
            .await
            .unwrap();
        s.link_device_book("abc", src, LinkedBy::Auto)
            .await
            .unwrap();

        let r = s.merge_books(src, dst).await.unwrap();
        assert!(r.src_existed);
        assert_eq!(r.highlights_moved, 1);
        assert_eq!(r.highlights_dropped, 1, "the collision must not duplicate");
        assert_eq!(r.flashcards_moved, 1);
        assert_eq!(r.device_links_moved, 1);

        let (stays, goes) = (r.remains, if r.remains == src { dst } else { src });
        assert!(s.get_book(goes).await.unwrap().is_none(), "one is gone");
        let texts: Vec<String> = s
            .list_highlights(stays)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.text)
            .collect();
        assert_eq!(texts.len(), 2, "two distinct annotations, got {texts:?}");
        assert_eq!(
            s.find_book_by_partial_md5("abc").await.unwrap().unwrap().id,
            Some(stays)
        );
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM flashcards WHERE book_id = ?",
                stays
            )
            .await,
            1
        );
    }

    /// Run with each book's row remaining in turn: identifiers and offers move once each, and of
    /// two values of one detail the user's wins, then the kept book's.
    #[tokio::test]
    async fn a_merge_moves_identifiers_details_and_offers() {
        for dst_first in [true, false] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let (dst, src) = if dst_first {
                let dst = book(&s, "Middlemarch").await;
                (dst, book(&s, "Middlemarch (dupe)").await)
            } else {
                let src = book(&s, "Middlemarch (dupe)").await;
                (book(&s, "Middlemarch").await, src)
            };
            for (id, doi) in [
                (dst, "10.5555/both"),
                (src, "10.5555/both"),
                (src, "10.5555/src"),
            ] {
                s.link_item_identifier(id, "doi", doi, Source::User)
                    .await
                    .unwrap();
            }
            for (id, field, value, source) in [
                (dst, "volume", "dst", Source::OpenLibrary),
                (src, "volume", "src", Source::OpenLibrary),
                (dst, "issue", "dst", Source::OpenLibrary),
                (src, "issue", "src", Source::User),
                (src, "page", "src", Source::OpenLibrary),
            ] {
                s.set_item_field(id, field, value, source).await.unwrap();
            }
            for (id, key) in [(dst, "both"), (src, "both"), (src, "only")] {
                s.suggest_for_item(id, "crossref", key, &format!("{{\"on\":{id}}}"))
                    .await
                    .unwrap();
            }

            let r = s.merge_books(src, dst).await.unwrap();
            let held: Vec<String> = s
                .item_identifiers(r.remains)
                .await
                .unwrap()
                .into_iter()
                .map(|i| i.value)
                .collect();
            assert_eq!(
                held,
                ["10.5555/both", "10.5555/src"],
                "dst first: {dst_first}"
            );
            let details: Vec<String> = s
                .item_fields(r.remains)
                .await
                .unwrap()
                .into_iter()
                .map(|f| format!("{}={}", f.field, f.value))
                .collect();
            assert_eq!(
                details,
                ["issue=src", "page=src", "volume=dst"],
                "dst first: {dst_first}"
            );
            let offers: Vec<String> = s
                .item_suggestions(r.remains)
                .await
                .unwrap()
                .into_iter()
                .map(|o| o.key)
                .collect();
            assert_eq!(offers, ["both", "only"], "dst first: {dst_first}");
            for table in [
                "item_identifiers",
                "item_fields",
                "item_reader_values",
                "item_suggestions",
            ] {
                assert_eq!(
                    count(
                        &s,
                        &format!("SELECT count(*) FROM {table} WHERE book_id != ?"),
                        r.remains
                    )
                    .await,
                    0,
                    "{table}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_kind_is_filled_never_replaced_and_the_users_is_kept() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch").await;
        let said = |kind: &str| Book {
            kind: Some(kind.into()),
            ..Default::default()
        };
        s.enrich_book(id, &said("paper"), Some(Source::OpenLibrary))
            .await
            .unwrap();
        assert_eq!(
            s.get_book(id).await.unwrap().unwrap().kind.as_deref(),
            Some("paper")
        );
        s.enrich_book(id, &said(" Book "), Some(Source::User))
            .await
            .unwrap();
        s.enrich_book(id, &said("chapter"), Some(Source::GoogleBooks))
            .await
            .unwrap();
        s.enrich_book(id, &Book::default(), Some(Source::GoogleBooks))
            .await
            .unwrap();
        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(
            got.shown_kind(),
            Some("book"),
            "stored normalised, the user's shown"
        );
        assert_eq!(got.kind.as_deref(), Some("chapter"), "the providers' kept");
        s.enrich_book(id, &said(""), Some(Source::User))
            .await
            .unwrap();
        assert_eq!(
            s.get_book(id).await.unwrap().unwrap().shown_kind(),
            Some("book"),
            "empty text says nothing"
        );
    }

    /// A stored book sent back as it is shown, its kind the reader's, writes nothing of that kind
    /// into the providers': given back, the book shows the providers' kind, however it was saved.
    #[tokio::test]
    async fn a_book_sent_back_never_gives_the_providers_the_readers_kind() {
        for how in ["save", "upsert", "enrich", "fill"] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = book(&s, "Middlemarch").await;
            let kind = |k: &str| Book {
                kind: Some(k.into()),
                ..Default::default()
            };
            s.enrich_book(id, &kind("book"), Some(Source::OpenLibrary))
                .await
                .unwrap();
            s.enrich_book(id, &kind("essay"), Some(Source::User))
                .await
                .unwrap();
            let stored = s.get_book(id).await.unwrap().unwrap();
            assert_eq!(
                (stored.kind.as_deref(), stored.shown_kind()),
                (Some("book"), Some("essay"))
            );
            let sent = Book {
                kind: stored.shown_kind().map(str::to_string),
                reader_kind: None,
                isbn_13: Some("9780141439549".into()),
                ..stored.clone()
            };
            match how {
                "save" => {
                    s.save_book_attributed(&sent, &[]).await.unwrap();
                }
                "upsert" => {
                    s.enrich_book(id, &sent, None).await.unwrap();
                    s.upsert_book_attributed(&sent, &[]).await.unwrap();
                }
                "enrich" => s.enrich_book(id, &sent, None).await.unwrap(),
                _ => s.fill_book(id, &sent, None).await.unwrap(),
            }
            assert!(s.reset_item_kind(id).await.unwrap());
            assert_eq!(
                s.get_book(id).await.unwrap().unwrap().shown_kind(),
                Some("book"),
                "{how}"
            );
        }
    }

    /// Books the reader gave different kinds, or one a kind and the other none by clearing it,
    /// are kept apart; a kind given back is no obstacle.
    #[tokio::test]
    async fn the_readers_kinds_differ_where_both_said_one_a_clearing_being_one() {
        for (a_says, b_says, differ) in [
            (Some("essay"), Some("article"), true),
            (Some("essay"), Some(""), true),
            (Some("essay"), None, false),
            (Some("essay"), Some("essay"), false),
            (Some(""), Some(""), false),
        ] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let (a, b) = (
                book(&s, "Middlemarch").await,
                book(&s, "Middlemarch.").await,
            );
            for (id, says) in [(a, a_says), (b, b_says)] {
                match says {
                    Some("") => {
                        s.clear_item_kind(id).await.unwrap();
                    }
                    Some(k) => {
                        let said = Book {
                            kind: Some(k.into()),
                            ..Default::default()
                        };
                        s.enrich_book(id, &said, Some(Source::User)).await.unwrap();
                    }
                    None => {
                        s.clear_item_kind(id).await.unwrap();
                        s.reset_item_kind(id).await.unwrap();
                    }
                }
            }
            let mut conn = s.pool().acquire().await.unwrap();
            assert_eq!(
                user_values_differ(&mut conn, &[a, b]).await.unwrap(),
                differ,
                "{a_says:?} and {b_says:?}"
            );
        }
    }

    #[test]
    fn the_providers_kind_is_read_as_merges_read_it() {
        assert!(
            BOOK_COLUMNS
                .replace(['\\', '\n', ' '], "")
                .contains(&reader_values::providers_kind_sql("books").replace(['\n', ' '], "")),
            "{BOOK_COLUMNS}"
        );
    }

    #[tokio::test]
    async fn a_dropped_duplicate_hands_its_dependents_to_the_survivor() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let src = book(&s, "Middlemarch (dupe)").await;
        let dst = book(&s, "Middlemarch").await;

        let shared = hl("a shared passage", "2026-01-05 21:14:08");
        let on_dst = s.insert_highlight(dst, &shared).await.unwrap().unwrap();
        let on_src = s.insert_highlight(src, &shared).await.unwrap().unwrap();
        s.insert_flashcard(dst, Some(on_dst), "shared", None)
            .await
            .unwrap();
        s.insert_flashcard(src, Some(on_src), "passage", None)
            .await
            .unwrap();

        let r = s.merge_books(src, dst).await.unwrap();
        let keep = if r.remains == src { on_src } else { on_dst };

        let anchored: Vec<Option<i64>> = sqlx::query_scalar("SELECT highlight_id FROM flashcards")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(
            anchored,
            [Some(keep), Some(keep)],
            "the flashcards must follow the survivor"
        );
    }

    #[tokio::test]
    async fn a_word_both_books_captured_is_dropped_not_a_constraint_error() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        // `dst` first, so its row is the older and remains, and the counts are of `src`'s.
        let dst = book(&s, "Middlemarch").await;
        let src = book(&s, "Middlemarch (dupe)").await;
        s.insert_flashcard(src, None, "middlemarch", None)
            .await
            .unwrap();
        s.insert_flashcard(dst, None, "middlemarch", None)
            .await
            .unwrap();
        s.insert_flashcard(src, None, "ardent", None).await.unwrap();

        let r = s.merge_books(src, dst).await.unwrap();
        assert_eq!(r.flashcards_dropped, 1);
        assert_eq!(r.flashcards_moved, 1);
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM flashcards WHERE book_id = ?",
                r.remains
            )
            .await,
            2
        );
    }

    #[tokio::test]
    async fn dst_wins_and_src_fills_the_gaps() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let src = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    isbn_13: Some("9781900000178".into()),
                    description: Some("from the duplicate".into()),
                    page_count: Some(490),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        s.update_progress(src, None, Some(true)).await.unwrap();
        let dst = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch (the keeper)".into()),
                    description: Some("the one to keep".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();

        let r = s.merge_books(src, dst).await.unwrap();
        assert_eq!(r.remains, src, "the older row remains");

        let got = s.get_book(r.remains).await.unwrap().unwrap();
        assert_eq!(got.title.as_deref(), Some("Middlemarch (the keeper)"));
        assert_eq!(got.description.as_deref(), Some("the one to keep"));
        assert_eq!(got.isbn_13.as_deref(), Some("9781900000178"), "gap filled");
        assert_eq!(got.page_count, Some(490));
        assert!(got.finished, "src's reading survives the fold");
    }

    #[tokio::test]
    /// Run with each book's row remaining in turn: the kept book's row takes the other's claims
    /// on the gaps it fills, and the other's row gives up its claims on the fields it takes.
    async fn a_merge_moves_a_claim_only_where_it_moved_the_value() {
        for dst_first in [true, false] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let make_src = async || {
                s.upsert_book(
                    &Book {
                        title: Some("Middlemarch (dupe)".into()),
                        description: Some("from the duplicate".into()),
                        page_count: Some(490),
                        publisher: Some("from the duplicate".into()),
                        ..Default::default()
                    },
                    Some(Source::Goodreads),
                )
                .await
                .unwrap()
            };
            let make_dst = async || {
                s.upsert_book(
                    &Book {
                        title: Some("Middlemarch".into()),
                        description: Some("the one to keep".into()),
                        ..Default::default()
                    },
                    Some(Source::Calibre),
                )
                .await
                .unwrap()
            };
            let (src, dst) = if dst_first {
                let dst = make_dst().await;
                (make_src().await, dst)
            } else {
                let src = make_src().await;
                (src, make_dst().await)
            };
            sqlx::query("UPDATE books SET publisher = 'unattributed history' WHERE id = ?")
                .bind(dst)
                .execute(s.pool())
                .await
                .unwrap();

            let r = s.merge_books(src, dst).await.unwrap();
            assert_eq!(
                r.remains,
                if dst_first { dst } else { src },
                "the older row remains"
            );
            let got = s.get_book(r.remains).await.unwrap().unwrap();
            assert_eq!(got.description.as_deref(), Some("the one to keep"));
            assert_eq!(got.page_count, Some(490), "the gap is filled");
            assert_eq!(got.publisher.as_deref(), Some("unattributed history"));

            let claim = async |field: &str| s.field_source(r.remains, field).await.unwrap();
            assert_eq!(
                claim("description").await.as_deref(),
                Some("calibre"),
                "dst kept its value, so it keeps its claim ({dst_first})"
            );
            assert_eq!(
                claim("page_count").await.as_deref(),
                Some("goodreads"),
                "src's value arrived, so src's claim arrived with it ({dst_first})"
            );
            assert_eq!(
                claim("publisher").await,
                None,
                "an unattributed value must not inherit the claim of a discarded one ({dst_first})"
            );
        }
    }

    #[tokio::test]
    async fn an_attributed_merge_stamps_each_field_with_its_own_source() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();

        s.enrich_book_attributed(
            id,
            &Book {
                page_count: Some(490),
                description: Some("a sweeping saga".into()),
                publisher: Some("Blackwood".into()),
                ..Default::default()
            },
            &[
                ("page_count", Source::OpenLibrary),
                ("description", Source::GoogleBooks),
                ("language", Source::OpenLibrary),
            ],
        )
        .await
        .unwrap();

        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.page_count, Some(490));
        assert_eq!(got.description.as_deref(), Some("a sweeping saga"));
        assert_eq!(got.publisher.as_deref(), Some("Blackwood"));

        assert_eq!(
            s.field_source(id, "page_count").await.unwrap().as_deref(),
            Some("openlibrary")
        );
        assert_eq!(
            s.field_source(id, "description").await.unwrap().as_deref(),
            Some("googlebooks")
        );
        assert_eq!(
            s.field_source(id, "language").await.unwrap(),
            None,
            "a claim on a field the record is silent about must not be recorded"
        );
        assert_eq!(
            s.field_source(id, "publisher").await.unwrap(),
            None,
            "a field written with no claim stays unattributed"
        );
    }

    #[tokio::test]
    async fn an_attributed_merge_still_cannot_take_a_user_field() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();
        s.enrich_book(
            id,
            &Book {
                page_count: Some(496),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();

        s.enrich_book_attributed(
            id,
            &Book {
                page_count: Some(490),
                description: Some("a sweeping saga".into()),
                ..Default::default()
            },
            &[
                ("page_count", Source::OpenLibrary),
                ("description", Source::OpenLibrary),
            ],
        )
        .await
        .unwrap();

        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.page_count, Some(496));
        assert_eq!(got.description.as_deref(), Some("a sweeping saga"));
        assert_eq!(
            s.field_source(id, "page_count").await.unwrap().as_deref(),
            Some("user")
        );
    }

    #[tokio::test]
    async fn merging_moves_readings_and_leaves_exactly_one_open() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        // `dst` first, so its row is the older and remains, and the counts are of `src`'s.
        let dst = book(&s, "Middlemarch").await;
        let src = book(&s, "Middlemarch (dupe)").await;

        s.open_reading(src, Some(1_000), "manual").await.unwrap();
        s.finish_reading(src).await.unwrap();
        s.open_reading(src, Some(2_000), "manual").await.unwrap();
        s.open_reading(dst, Some(3_000), "manual").await.unwrap();

        let r = s.merge_books(src, dst).await.unwrap();
        assert_eq!(r.readings_moved, 2);

        let readings = s.list_readings(r.remains).await.unwrap();
        assert_eq!(readings.len(), 3, "nothing is deleted");
        let open: Vec<&Reading> = readings
            .iter()
            .filter(|r| r.finished_at.is_none())
            .collect();
        assert_eq!(open.len(), 1, "the index invariant survives the merge");
        assert_eq!(open[0].started_at, Some(3_000), "the newer one stays open");

        let closed = readings
            .iter()
            .find(|r| r.started_at == Some(2_000))
            .expect("src's open reading moved");
        assert_eq!(closed.status, crate::storage::STATUS_ABANDONED);
        assert!(closed.finished_at.is_some());
    }

    #[tokio::test]
    async fn merging_one_open_reading_leaves_it_open() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let src = book(&s, "Middlemarch (dupe)").await;
        let dst = book(&s, "Middlemarch").await;
        s.open_reading(src, Some(2_000), "manual").await.unwrap();

        let r = s.merge_books(src, dst).await.unwrap();
        let readings = s.list_readings(r.remains).await.unwrap();
        assert_eq!(readings.len(), 1);
        assert_eq!(readings[0].finished_at, None);
        assert_eq!(readings[0].status, crate::storage::STATUS_READING);
    }

    #[tokio::test]
    async fn a_cover_is_adopted_or_reported_as_orphaned() {
        for (dst_cover, expect_orphan) in [(None, None), (Some("dst.jpg"), Some("src.jpg"))] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let src = s
                .upsert_book(
                    &Book {
                        title: Some("a".into()),
                        cover_path: Some("src.jpg".into()),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
            let dst = s
                .upsert_book(
                    &Book {
                        title: Some("b".into()),
                        cover_path: dst_cover.map(str::to_string),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();

            let r = s.merge_books(src, dst).await.unwrap();
            assert_eq!(r.orphaned_cover.as_deref(), expect_orphan);
            assert_eq!(
                s.get_book(r.remains)
                    .await
                    .unwrap()
                    .unwrap()
                    .cover_path
                    .as_deref(),
                Some(dst_cover.unwrap_or("src.jpg"))
            );
        }
    }

    /// What was shown of the book removed is not shown again as the remaining book's.
    #[tokio::test]
    async fn a_merge_carries_which_moments_were_shown() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let dst = book(&s, "Middlemarch").await;
        let src = book(&s, "Middlemarch (dupe)").await;
        let other = format!("reflection_reached:7:1{src}");
        for id in [
            format!("first_annotation:{src}"),
            format!("reflection_reached:7:{src}"),
            other.clone(),
        ] {
            s.acknowledge_moment(&id).await.unwrap();
        }
        assert_eq!(s.merge_books(src, dst).await.unwrap().remains, dst);
        let mut shown: Vec<String> = sqlx::query_scalar("SELECT id FROM moments")
            .fetch_all(s.pool())
            .await
            .unwrap();
        shown.sort();
        let mut want = vec![
            format!("first_annotation:{dst}"),
            format!("reflection_reached:7:{dst}"),
            other,
        ];
        want.sort();
        assert_eq!(shown, want);
    }

    #[tokio::test]
    async fn the_degenerate_cases_are_distinguished() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch").await;

        assert!(matches!(
            s.merge_books(id, 9999).await,
            Err(EngineError::NotFound(_))
        ));

        let gone = s.merge_books(9999, id).await.unwrap();
        assert!(!gone.src_existed);

        let itself = s.merge_books(id, id).await.unwrap();
        assert!(itself.src_existed);
        assert!(
            s.get_book(id).await.unwrap().is_some(),
            "must not self-delete"
        );
    }

    /// A fold sent again after it kept `src`'s row changes nothing; it cannot be told from a wrong
    /// id, so it is not found, and the error names the book that remains.
    #[tokio::test]
    async fn a_fold_repeated_after_it_kept_the_duplicates_row_changes_nothing() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let src = book(&s, "Middlemarch (dupe)").await;
        let dst = book(&s, "Middlemarch").await;
        assert_eq!(s.merge_books(src, dst).await.unwrap().remains, src);
        let before = format!("{:?}", s.get_book(src).await.unwrap());
        let again = s.merge_books(src, dst).await.unwrap_err();
        assert!(matches!(again, EngineError::NotFound(_)), "{again}");
        assert!(
            again
                .to_string()
                .contains(&format!("book {src} is the one that remains")),
            "{again}"
        );
        assert_eq!(format!("{:?}", s.get_book(src).await.unwrap()), before);
        let wrong = s.merge_books(9998, 9999).await.unwrap_err();
        assert_eq!(wrong.to_string(), "not found: book id 9999");
    }

    fn cover_at(path: &str) -> crate::images::CoverFile {
        crate::images::CoverFile {
            path: path.into(),
            thumb_path: Some(crate::images::thumb_path_of(std::path::Path::new(path))),
            metrics: Some(crate::images::CoverMetrics {
                width: 600,
                height: 900,
                accent: 0x00a0_2020,
            }),
        }
    }

    #[test]
    fn the_cover_metrics_sit_outside_the_merge_table_and_the_path_does_not() {
        let ruled: Vec<&str> = MERGE_RULES.iter().map(|r| r.col).collect();
        for col in COVER_METRICS {
            assert!(
                !ruled.contains(&col),
                "{col} became a MERGE_RULES column — read migration 0014 before \
                 deleting this assertion, including why Rule::pair is not the fix"
            );
        }
        assert!(
            ruled.contains(&"cover_path"),
            "cover_path left the merge table, and invalidate_cover_metrics is \
             generated from its value expression"
        );
        for winner in [Winner::Incoming, Winner::Stored] {
            for guard in [Guard::NONE, Guard::by(None)] {
                let sql = merge_set(winner, guard, |i, _| format!("?{}", i + 1));
                for col in COVER_METRICS {
                    assert!(sql.contains(&format!("{col} = CASE WHEN")), "{col}: {sql}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_provider_write_never_touches_the_cover_metrics() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();
        s.set_cover(id, &cover_at("/img/aaa.jpg"), None)
            .await
            .unwrap();

        // `cover_path` is cleared on purpose: a record that moves it invalidates the metrics, tested
        // separately.
        let loud = Book {
            cover_path: None,
            ..says_everything(9)
        };
        s.enrich_book(id, &loud, Some(Source::GoogleBooks))
            .await
            .unwrap();
        s.fill_book(id, &loud, Some(Source::OpenLibrary))
            .await
            .unwrap();
        s.enrich_book(
            id,
            &Book {
                cover_width: Some(1),
                cover_height: Some(1),
                cover_accent: Some(1),
                cover_thumb_path: Some("/img/lie.jpg".into()),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();

        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.cover_thumb_path.as_deref(), Some("/img/aaa.thumb.jpg"));
        assert_eq!((got.cover_width, got.cover_height), (Some(600), Some(900)));
        assert_eq!(got.cover_accent, Some(0x00a0_2020));
        assert_eq!(got.cover_path.as_deref(), Some("/img/aaa.jpg"));
    }

    #[tokio::test]
    async fn moving_the_cover_path_throws_away_what_was_measured_from_the_old_one() {
        for user in [false, true] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = s.upsert_book(&sample(), None).await.unwrap();
            s.set_cover(id, &cover_at("/img/aaa.jpg"), None)
                .await
                .unwrap();

            let source = user.then_some(Source::User).or(Some(Source::Calibre));
            s.enrich_book(
                id,
                &Book {
                    cover_path: Some("/img/bbb.jpg".into()),
                    ..Default::default()
                },
                source,
            )
            .await
            .unwrap();

            let got = s.get_book(id).await.unwrap().unwrap();
            assert_eq!(got.cover_path.as_deref(), Some("/img/bbb.jpg"));
            assert_eq!(
                (
                    got.cover_width,
                    got.cover_height,
                    got.cover_accent,
                    got.cover_thumb_path
                ),
                (None, None, None, None),
                "user={user}: the row kept the old jacket's dimensions"
            );
            s.set_cover(id, &cover_at("/img/bbb.jpg"), None)
                .await
                .unwrap();
            s.enrich_book(
                id,
                &Book {
                    publisher: Some("Blackwood".into()),
                    ..Default::default()
                },
                source,
            )
            .await
            .unwrap();
            assert_eq!(
                s.get_book(id).await.unwrap().unwrap().cover_width,
                Some(600),
                "user={user}: a write that did not touch the cover cleared it"
            );
        }
    }

    #[tokio::test]
    async fn refetching_a_cover_repoints_the_row() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();
        s.set_cover(id, &cover_at("/img/old.jpg"), None)
            .await
            .unwrap();
        s.set_cover(id, &cover_at("/img/new.jpg"), Some(Source::OpenLibrary))
            .await
            .unwrap();

        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.cover_path.as_deref(), Some("/img/new.jpg"));
        assert_eq!(got.cover_thumb_path.as_deref(), Some("/img/new.thumb.jpg"));
        assert_eq!(
            s.field_source(id, "cover_path").await.unwrap().as_deref(),
            Some("openlibrary")
        );
    }

    #[tokio::test]
    async fn a_shared_cover_survives_deleting_one_of_its_books() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mk = |t: &str| Book {
            title: Some(t.into()),
            ..Default::default()
        };
        let a = s.upsert_book(&mk("a"), None).await.unwrap();
        let b = s.upsert_book(&mk("b"), None).await.unwrap();
        let shared = cover_at("/img/shared.jpg");
        s.set_cover(a, &shared, None).await.unwrap();
        s.set_cover(b, &shared, None).await.unwrap();

        assert_eq!(
            s.delete_book(a).await.unwrap(),
            None,
            "the surviving book is still using this file"
        );
        assert_eq!(
            s.delete_book(b).await.unwrap(),
            Some("/img/shared.jpg".to_string()),
            "the last holder is gone; now it is an orphan"
        );
    }

    #[tokio::test]
    async fn a_cover_and_its_measurements_change_hands_together() {
        let mk = |t: &str| Book {
            title: Some(t.into()),
            ..Default::default()
        };

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let src = s.upsert_book(&mk("src"), None).await.unwrap();
        let dst = s.upsert_book(&mk("dst"), None).await.unwrap();
        s.set_cover(src, &cover_at("/img/src.jpg"), None)
            .await
            .unwrap();
        let report = s.merge_books(src, dst).await.unwrap();
        let got = s.get_book(report.remains).await.unwrap().unwrap();
        assert_eq!(got.cover_path.as_deref(), Some("/img/src.jpg"));
        assert_eq!(got.cover_width, Some(600));
        assert_eq!(got.cover_thumb_path.as_deref(), Some("/img/src.thumb.jpg"));
        assert_eq!(report.orphaned_cover, None, "the file is in use by dst");

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let src = s.upsert_book(&mk("src"), None).await.unwrap();
        let dst = s.upsert_book(&mk("dst"), None).await.unwrap();
        s.set_cover(src, &cover_at("/img/src.jpg"), None)
            .await
            .unwrap();
        s.enrich_book(
            dst,
            &Book {
                cover_path: Some("/img/dst.jpg".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        let report = s.merge_books(src, dst).await.unwrap();
        let got = s.get_book(report.remains).await.unwrap().unwrap();
        assert_eq!(got.cover_path.as_deref(), Some("/img/dst.jpg"));
        assert_eq!(
            (got.cover_width, got.cover_height, got.cover_accent),
            (None, None, None),
            "dst kept its own jacket and took src's dimensions for it"
        );
        assert_eq!(got.cover_thumb_path, None);
        assert_eq!(report.orphaned_cover.as_deref(), Some("/img/src.jpg"));

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let src = s.upsert_book(&mk("src"), None).await.unwrap();
        let dst = s.upsert_book(&mk("dst"), None).await.unwrap();
        let shared = cover_at("/img/same.jpg");
        s.set_cover(src, &shared, None).await.unwrap();
        s.set_cover(dst, &shared, None).await.unwrap();
        let report = s.merge_books(src, dst).await.unwrap();
        assert_eq!(
            report.orphaned_cover, None,
            "unlinking this would take the surviving book's cover with it"
        );
        assert_eq!(
            s.get_book(report.remains)
                .await
                .unwrap()
                .unwrap()
                .cover_width,
            Some(600)
        );
    }

    #[tokio::test]
    async fn the_backfill_list_is_covers_on_disk_without_measurements() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mk = |t: &str| Book {
            title: Some(t.into()),
            ..Default::default()
        };
        let none = s.upsert_book(&mk("no cover at all"), None).await.unwrap();
        let old = s.upsert_book(&mk("pre-0014"), None).await.unwrap();
        let fresh = s.upsert_book(&mk("measured"), None).await.unwrap();
        s.enrich_book(
            old,
            &Book {
                cover_path: Some("/img/old.jpg".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        s.set_cover(fresh, &cover_at("/img/fresh.jpg"), None)
            .await
            .unwrap();

        assert_eq!(
            s.unmeasured_covers().await.unwrap(),
            vec![(old, "/img/old.jpg".to_string())]
        );
        assert!(
            !s.unmeasured_covers()
                .await
                .unwrap()
                .iter()
                .any(|(id, _)| { *id == none || *id == fresh })
        );
    }

    use crate::book::ReadingState;
    use crate::storage::query::StatusFilter;

    /// Five books with colliding sort keys on purpose: two share a title (case-insensitive), two a
    /// year,
    /// all written in the same second.
    async fn shelf(s: &Storage) -> Vec<i64> {
        let mut ids = Vec::new();
        for (title, author, year, lang) in [
            ("Dune", "Frank Herbert", Some(1965), "en"),
            ("dune", "Frank Herbert", Some(1965), "en"),
            ("Kindred", "Octavia E. Butler", Some(1979), "en"),
            ("Solaris", "Stanisław Lem", Some(1961), "pl"),
            ("Ubik", "Philip K. Dick", None, "en"),
        ] {
            ids.push(
                s.upsert_book(
                    &Book {
                        title: Some(title.into()),
                        authors: vec![author.into()],
                        publish_year: year,
                        language: Some(lang.into()),
                        page_count: Some(300),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap(),
            );
        }
        ids
    }

    fn all(sort: BookSort) -> BookQuery {
        BookQuery {
            sort,
            ..Default::default()
        }
    }

    const EVERY_SORT: [BookSort; 5] = [
        BookSort::LastModified,
        BookSort::Title,
        BookSort::Progress,
        BookSort::Year,
        BookSort::Author,
    ];

    #[tokio::test]
    async fn a_page_and_its_successor_partition_the_list() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let ids = shelf(&s).await;
        for sort in EVERY_SORT {
            let whole: Vec<Option<i64>> = s
                .list_books(&all(sort))
                .await
                .unwrap()
                .iter()
                .map(|b| b.id)
                .collect();
            assert_eq!(whole.len(), ids.len(), "{sort:?}");
            for page in 1..=ids.len() as i64 + 1 {
                let mut walked = Vec::new();
                let mut offset = 0;
                loop {
                    let got = s
                        .list_books(&BookQuery::new(page, sort).at_offset(offset))
                        .await
                        .unwrap();
                    if got.is_empty() {
                        break;
                    }
                    assert!(got.len() as i64 <= page, "{sort:?} overran its limit");
                    walked.extend(got.iter().map(|b| b.id));
                    offset += page;
                }
                assert_eq!(walked, whole, "{sort:?} at page size {page}");
            }
        }
    }

    /// Reads the keys via SQL: `sort_author` is deliberately not a field on `Book`.
    async fn keys(s: &Storage, id: i64) -> (Option<String>, Option<String>) {
        let row = sqlx::query("SELECT sort_title, sort_author FROM books WHERE id = ?")
            .bind(id)
            .fetch_one(s.pool())
            .await
            .unwrap();
        (
            row.try_get("sort_title").unwrap(),
            row.try_get("sort_author").unwrap(),
        )
    }

    fn titled(title: &str, authors: &[&str]) -> Book {
        Book {
            title: Some(title.to_string()),
            authors: authors.iter().map(|a| a.to_string()).collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_written_book_files_under_both_keys_immediately() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s
            .upsert_book(&titled("The Overstory", &["Richard Powers"]), None)
            .await
            .unwrap();
        let (title, author) = keys(&s, id).await;
        assert_eq!(
            title.as_deref(),
            Some("Overstory"),
            "the article is dropped"
        );
        assert_eq!(
            author,
            Some(crate::sort::author_key(&["Richard Powers".into()]))
        );
    }

    #[tokio::test]
    async fn every_writer_that_moves_a_title_moves_the_key() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut seed = titled("A Wizard of Earthsea", &["Ursula K. Le Guin"]);
        seed.isbn_13 = Some("9780553383041".into());
        let id = s.upsert_book(&seed, None).await.unwrap();
        assert_eq!(keys(&s, id).await.0.as_deref(), Some("Wizard of Earthsea"));
        let mut again = seed.clone();
        again.title = Some("The Tombs of Atuan".into());
        assert_eq!(s.upsert_book(&again, None).await.unwrap(), id);
        assert_eq!(keys(&s, id).await.0.as_deref(), Some("Tombs of Atuan"));

        s.enrich_book(id, &titled("An Ordinary Title", &[]), None)
            .await
            .unwrap();
        assert_eq!(keys(&s, id).await.0.as_deref(), Some("Ordinary Title"));

        let before = keys(&s, id).await;
        s.fill_book(id, &titled("Something Else", &["Nobody At All"]), None)
            .await
            .unwrap();
        assert_eq!(
            keys(&s, id).await,
            before,
            "a fill that filled nothing must not move a key"
        );

        // `dst` first, so its row is the older and remains, and takes the title.
        let dst = s.upsert_book(&Book::default(), None).await.unwrap();
        let src = s
            .upsert_book(
                &titled("The Left Hand of Darkness", &["Ursula K. Le Guin"]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(s.merge_books(src, dst).await.unwrap().remains, dst);
        assert_eq!(
            keys(&s, dst).await.0.as_deref(),
            Some("Left Hand of Darkness"),
            "dst took src's title and must take its filing name with it"
        );
    }

    #[tokio::test]
    async fn an_authorless_book_has_a_key_and_files_last() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let lonely = s.upsert_book(&titled("Beowulf", &[]), None).await.unwrap();
        let known = s
            .upsert_book(&titled("Zuleika Dobson", &["Max Beerbohm"]), None)
            .await
            .unwrap();
        let (_, lonely_key) = keys(&s, lonely).await;
        assert!(lonely_key.is_some(), "absence must not be spelled as NULL");
        assert!(lonely_key > keys(&s, known).await.1);

        assert!(
            s.stale_sort_keys().await.unwrap().is_empty(),
            "a book written through the engine is never in the back-fill's list"
        );

        let order: Vec<Option<i64>> = s
            .list_books(&BookQuery::new(-1, BookSort::Author))
            .await
            .unwrap()
            .iter()
            .map(|b| b.id)
            .collect();
        assert_eq!(order, vec![Some(known), Some(lonely)]);
    }

    #[tokio::test]
    async fn the_back_fill_files_a_row_no_writer_touched_and_then_does_nothing() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, authors, created_at, last_modified)
             VALUES ('The Dispossessed', '[\"Ursula K. Le Guin\"]', 0, 0) RETURNING id",
        )
        .fetch_one(s.pool())
        .await
        .unwrap();
        assert_eq!(keys(&s, id).await, (None, None));
        assert_eq!(s.stale_sort_keys().await.unwrap(), vec![id]);

        assert_eq!(s.rebuild_sort_keys().await.unwrap(), 1);
        let filed = keys(&s, id).await;
        assert_eq!(filed.0.as_deref(), Some("Dispossessed"));

        assert_eq!(s.rebuild_sort_keys().await.unwrap(), 0);
        assert_eq!(keys(&s, id).await, filed);
        let fresh = s
            .upsert_book(&titled("The Dispossessed", &["Ursula K. Le Guin"]), None)
            .await
            .unwrap();
        assert_eq!(keys(&s, fresh).await, filed);
    }

    #[tokio::test]
    async fn a_row_the_writer_never_reached_still_files_under_its_title() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        for title in ["Middlemarch", "Zuleika Dobson"] {
            sqlx::query("INSERT INTO books (title, created_at, last_modified) VALUES (?, 0, 0)")
                .bind(title)
                .execute(s.pool())
                .await
                .unwrap();
        }
        let titles: Vec<String> = s
            .list_books(&BookQuery::new(-1, BookSort::Title))
            .await
            .unwrap()
            .iter()
            .map(|b| b.display_title().to_string())
            .collect();
        assert_eq!(titles, vec!["Middlemarch", "Zuleika Dobson"]);
    }

    /// The outer query's own plan lines (`parent` 0): `BOOK_FROM`'s correlated subquery has its own
    /// temp b-tree
    /// by design, which would pollute a whole-tree assertion.
    async fn outer_plan(s: &Storage, sql: &str) -> Vec<String> {
        sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
            .fetch_all(s.pool())
            .await
            .expect("query plan")
            .iter()
            .filter(|r| r.try_get::<i64, _>("parent").unwrap_or(-1) == 0)
            .map(|r| r.try_get::<String, _>("detail").unwrap_or_default())
            .collect()
    }

    fn list_sql(sort: BookSort) -> String {
        format!(
            "SELECT {BOOK_COLUMNS} {BOOK_FROM}  ORDER BY {} LIMIT 20 OFFSET 40",
            super::order_by(sort)
        )
    }

    #[tokio::test]
    async fn the_sort_key_indexes_are_the_plan_the_planner_picks() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        for (sort, index) in [
            (BookSort::LastModified, "idx_books_last_modified"),
            (BookSort::Title, "idx_books_sort_title"),
            (BookSort::Year, "idx_books_publish_year"),
            (BookSort::Author, "idx_books_sort_author"),
        ] {
            let plan = outer_plan(&s, &list_sql(sort)).await.join("; ");
            assert!(
                plan.contains(index),
                "{sort:?} must scan {index}, got: {plan}"
            );
            assert!(
                !plan.contains("USE TEMP B-TREE FOR ORDER BY"),
                "{sort:?} reached {index} and sorted anyway, which buys nothing: {plan}"
            );
        }
    }

    #[tokio::test]
    async fn the_one_sort_that_cannot_be_indexed_still_says_so() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let plan = outer_plan(&s, &list_sql(BookSort::Progress))
            .await
            .join("; ");
        assert!(
            plan.contains("USE TEMP B-TREE FOR ORDER BY"),
            "a computed ratio has no index to reach; if this passes, the plan \
             filter above is wrong rather than the sort being fast: {plan}"
        );
    }

    #[test]
    fn order_by_is_a_total_order() {
        for sort in EVERY_SORT {
            let clause = super::order_by(sort);
            assert!(
                clause.trim_end().ends_with("books.id ASC")
                    || clause.trim_end().ends_with("books.id DESC"),
                "{sort:?} orders by `{clause}`, which ties — and a tie under \
                 LIMIT/OFFSET is a book on two pages and another on none"
            );
        }
    }

    #[tokio::test]
    async fn the_count_agrees_with_the_page_for_every_filter() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let ids = shelf(&s).await;
        s.update_progress(ids[0], Some(100), None).await.unwrap();
        s.update_progress(ids[1], None, Some(true)).await.unwrap();
        s.add_book_tags(ids[2], "goodreads", &[("sf".to_string(), "SF".to_string())])
            .await
            .unwrap();

        for filter in [
            BookFilter::default(),
            BookFilter {
                status: Some(StatusFilter::NoReading),
                ..Default::default()
            },
            BookFilter {
                status: Some(StatusFilter::Is(ReadingState::Reading)),
                ..Default::default()
            },
            BookFilter {
                status: Some(StatusFilter::Is(ReadingState::Finished)),
                ..Default::default()
            },
            BookFilter {
                title: Some("dun".into()),
                ..Default::default()
            },
            BookFilter {
                title: Some("nothing here".into()),
                ..Default::default()
            },
            BookFilter {
                author: Some("herbert".into()),
                ..Default::default()
            },
            BookFilter {
                year: Some(1965),
                ..Default::default()
            },
            BookFilter {
                language: Some("PL".into()),
                ..Default::default()
            },
            BookFilter {
                tag: Some("SF".into()),
                ..Default::default()
            },
            BookFilter {
                has_cover: Some(false),
                ..Default::default()
            },
            BookFilter {
                author: Some("herbert".into()),
                year: Some(1965),
                language: Some("en".into()),
                ..Default::default()
            },
            BookFilter {
                title: Some("dun".into()),
                author: Some("herbert".into()),
                year: Some(1965),
                ..Default::default()
            },
        ] {
            let count = s.count_books(&filter).await.unwrap();
            for sort in EVERY_SORT {
                let rows = s
                    .list_books(&all(sort).with_filter(filter.clone()))
                    .await
                    .unwrap();
                assert_eq!(
                    count,
                    rows.len() as i64,
                    "{filter:?} counted {count} and listed {} under {sort:?}",
                    rows.len()
                );
            }
        }
    }

    #[tokio::test]
    async fn a_title_filter_pages_and_counts_like_every_other_predicate() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        shelf(&s).await;

        let dunes = BookFilter {
            title: Some("DUNE".into()),
            ..Default::default()
        };
        assert_eq!(s.count_books(&dunes).await.unwrap(), 2);

        let query = BookQuery::new(1, BookSort::Title).with_filter(dunes.clone());
        let first = s.list_books(&query).await.unwrap();
        let second = s.list_books(&query.clone().at_offset(1)).await.unwrap();
        let third = s.list_books(&query.at_offset(2)).await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert!(third.is_empty(), "there is no third page of two books");
        assert_ne!(first[0].id, second[0].id, "the pages partition the answer");

        let none = BookFilter {
            title: Some("thermodynamics".into()),
            ..Default::default()
        };
        assert_eq!(s.count_books(&none).await.unwrap(), 0);
        assert!(
            s.list_books(&BookQuery::default().with_filter(none))
                .await
                .unwrap()
                .is_empty()
        );

        assert_eq!(
            s.count_books(&BookFilter {
                title: Some("%".into()),
                ..Default::default()
            })
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn a_status_filter_has_four_cases_and_one_of_them_is_absence() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let ids = shelf(&s).await;
        s.update_progress(ids[0], Some(100), None).await.unwrap();
        s.update_progress(ids[1], None, Some(true)).await.unwrap();
        s.open_reading(ids[2], None, "local").await.unwrap();
        s.abandon_reading(ids[2]).await.unwrap();

        let of = |st: StatusFilter| BookFilter {
            status: Some(st),
            ..Default::default()
        };
        let mut counted = 0;
        for (case, want) in [
            (StatusFilter::Is(ReadingState::Reading), vec![ids[0]]),
            (StatusFilter::Is(ReadingState::Finished), vec![ids[1]]),
            (StatusFilter::Is(ReadingState::Abandoned), vec![ids[2]]),
            (StatusFilter::NoReading, vec![ids[3], ids[4]]),
        ] {
            let mut got: Vec<i64> = s
                .list_books(&all(BookSort::Title).with_filter(of(case.clone())))
                .await
                .unwrap()
                .iter()
                .filter_map(|b| b.id)
                .collect();
            got.sort();
            let mut want = want;
            want.sort();
            assert_eq!(got, want, "{case:?}");
            counted += s.count_books(&of(case)).await.unwrap();
        }
        assert_eq!(counted, ids.len() as i64);
    }

    #[tokio::test]
    async fn a_limit_selects_along_the_sort_key() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        shelf(&s).await;
        let titles: Vec<String> = s
            .list_books(&BookQuery::new(2, BookSort::Title))
            .await
            .unwrap()
            .iter()
            .filter_map(|b| b.title.clone())
            .collect();
        assert_eq!(titles, vec!["Dune".to_string(), "dune".to_string()]);
        let authors: Vec<String> = s
            .list_books(&BookQuery::new(2, BookSort::Author))
            .await
            .unwrap()
            .iter()
            .map(|b| b.authors[0].clone())
            .collect();
        assert_eq!(
            authors,
            vec![
                "Octavia E. Butler".to_string(),
                "Philip K. Dick".to_string()
            ],
            "Butler and Dick by last name, not whatever the recency order was"
        );
    }

    #[tokio::test]
    async fn the_author_arm_filters_and_pages_like_the_others() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        shelf(&s).await;
        let q = all(BookSort::Author).with_filter(BookFilter {
            language: Some("en".into()),
            ..Default::default()
        });
        let names: Vec<String> = s
            .list_books(&q)
            .await
            .unwrap()
            .iter()
            .map(|b| b.authors[0].clone())
            .collect();
        assert_eq!(
            names,
            vec![
                "Octavia E. Butler".to_string(),
                "Philip K. Dick".to_string(),
                "Frank Herbert".to_string(),
                "Frank Herbert".to_string(),
            ]
        );
        let second = s
            .list_books(&BookQuery::new(1, BookSort::Author).at_offset(1))
            .await
            .unwrap();
        assert_eq!(second[0].authors[0], "Philip K. Dick");
    }

    #[tokio::test]
    async fn a_negative_limit_is_the_whole_library_in_every_arm() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let ids = shelf(&s).await;
        for sort in EVERY_SORT {
            assert_eq!(
                s.list_books(&BookQuery::new(-1, sort)).await.unwrap().len(),
                ids.len(),
                "{sort:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_summary_counts_what_is_behind_a_book() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let ids = shelf(&s).await;
        for text in ["one", "two", "three"] {
            s.insert_highlight(
                ids[1],
                &crate::NewHighlight {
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
                },
            )
            .await
            .unwrap();
        }
        s.insert_note(
            crate::storage::NewNoteMeta {
                book_id: Some(ids[1]),
                reading_id: None,
                highlight_id: None,
                page: None,
                location: None,
                file_path: "vault/a.md",
                title: "a thought",
                kind: "note",
            },
            "a body",
            &[],
        )
        .await
        .unwrap();

        let got = s.book_summaries(&[ids[0], ids[1]]).await.unwrap();
        assert_eq!(got[0].book_id, ids[0], "the order asked for is kept");
        assert_eq!(
            (got[0].highlights, got[0].notes, got[0].files),
            (0, 0, 0),
            "nothing behind a book is an answer, not a missing row"
        );
        assert!(!got[0].has());
        assert_eq!((got[1].highlights, got[1].notes, got[1].files), (3, 1, 0));
        assert!(got[1].has());
        assert!(
            s.book_summaries(&[]).await.unwrap().is_empty(),
            "no ids is no rows, not every row"
        );
    }

    use super::tests_support::{PROBES, columns, probes_cover_the_merge_table, says_everything};

    async fn sources(s: &Storage, id: i64) -> Vec<(String, String)> {
        s.field_provenance(id)
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.field, f.source))
            .collect()
    }

    #[test]
    fn show_and_says_agree_on_every_column() {
        probes_cover_the_merge_table();
        for (col, set) in PROBES {
            let mut book = Book::default();
            assert!(!MERGE_RULES.iter().any(|r| r.col == col && (r.says)(&book)));
            assert_eq!(field_value(&book, col), None, "{col} printed from nothing");

            set(&mut book, 7);
            let rule = MERGE_RULES
                .iter()
                .find(|r| r.col == col)
                .expect("probes cover the table");
            assert!(
                (rule.says)(&book),
                "{col}: says nothing about a value it has"
            );
            assert!(
                field_value(&book, col).is_some(),
                "{col}: claimed but unprintable"
            );
        }
    }

    #[test]
    fn an_unknown_column_prints_nothing() {
        assert_eq!(field_value(&says_everything(1), "ko_percent"), None);
        assert_eq!(
            merge_columns().count(),
            MERGE_RULES.len(),
            "merge_columns must be the whole table"
        );
    }

    #[tokio::test]
    async fn a_record_claims_exactly_the_fields_it_supplies() {
        probes_cover_the_merge_table();
        for (col, set) in PROBES {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = s
                .upsert_book(&says_everything(1), Some(Source::GoogleBooks))
                .await
                .unwrap();
            let before = columns(&s, id).await;

            let mut partial = Book::default();
            set(&mut partial, 2);
            s.enrich_book(id, &partial, Some(Source::OpenLibrary))
                .await
                .unwrap();

            let after = columns(&s, id).await;
            for ((name, was), (_, now)) in before.iter().zip(after.iter()) {
                if name == col {
                    assert_ne!(
                        was, now,
                        "{col}: the record said something and nothing moved"
                    );
                } else {
                    assert_eq!(was, now, "a {col} record moved {name}");
                }
            }
            for (name, _) in PROBES {
                let want = if name == col {
                    "openlibrary"
                } else {
                    "googlebooks"
                };
                assert_eq!(
                    s.field_source(id, name).await.unwrap().as_deref(),
                    Some(want),
                    "a {col} record claimed {name}"
                );
            }
        }
    }

    #[test]
    fn every_provider_column_survives_a_federated_merge() {
        probes_cover_the_merge_table();
        for (col, set) in PROBES {
            let rule = MERGE_RULES.iter().find(|r| r.col == col).unwrap();
            let mut src = Book::default();
            set(&mut src, 2);
            let mut dst = Book::default();
            let claimed = merge_provider_record(&mut dst, &src, Source::OpenLibrary);

            match rule.federated {
                Federated::Local => assert!(
                    claimed.is_empty() && !(rule.says)(&dst),
                    "{col} is Local and merged anyway: {claimed:?}"
                ),
                Federated::WithPair(_) => assert!(
                    claimed.is_empty(),
                    "{col} moves with its pair and was taken on its own: {claimed:?}"
                ),
                Federated::Fill(_) | Federated::Prefer(..) => {
                    assert!(
                        (rule.says)(&dst),
                        "{col} was supplied and did not reach the merged record"
                    );
                    assert!(
                        claimed.contains(&col),
                        "{col} moved without being claimed, which is how a \
                         federated field loses its origin: {claimed:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn only_our_own_columns_sit_out_the_federated_merge() {
        let local: Vec<&str> = MERGE_RULES
            .iter()
            .filter(|r| matches!(r.federated, Federated::Local))
            .map(|r| r.col)
            .collect();
        assert_eq!(local, ["cover_path"]);
    }

    #[test]
    fn a_series_index_travels_with_the_name_or_not_at_all() {
        let mut dst = Book::default();
        let orphan = Book {
            series_index: Some(7.0),
            ..Default::default()
        };
        assert!(merge_provider_record(&mut dst, &orphan, Source::GoogleBooks).is_empty());
        assert_eq!(dst.series_index, None);

        let both = Book {
            series: Some("Dune".into()),
            series_index: Some(2.0),
            ..Default::default()
        };
        let claimed = merge_provider_record(&mut dst, &both, Source::GoogleBooks);
        assert_eq!(claimed, ["series", "series_index"]);
        assert_eq!(dst.series_index, Some(2.0));

        let other = Book {
            series: Some("Other".into()),
            series_index: Some(9.0),
            ..Default::default()
        };
        assert!(merge_provider_record(&mut dst, &other, Source::OpenLibrary).is_empty());
        assert_eq!(dst.series.as_deref(), Some("Dune"));
        assert_eq!(dst.series_index, Some(2.0));

        let mut fresh = Book::default();
        let nameless = Book {
            series: Some("Dune".into()),
            ..Default::default()
        };
        let claimed = merge_provider_record(&mut fresh, &nameless, Source::OpenLibrary);
        assert_eq!(claimed, ["series"]);
        assert_eq!(fresh.series_index, None);
    }

    #[tokio::test]
    async fn a_user_owned_field_survives_every_provider_merge() {
        probes_cover_the_merge_table();
        for (col, set) in PROBES {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = s
                .upsert_book(&says_everything(1), Some(Source::GoogleBooks))
                .await
                .unwrap();

            let mut mine = Book::default();
            set(&mut mine, 2);
            s.enrich_book(id, &mine, Some(Source::User)).await.unwrap();
            let corrected = columns(&s, id).await;

            for source in Source::ALL.into_iter().filter(|s| *s != Source::User) {
                let mut theirs = Book::default();
                set(&mut theirs, 3);
                s.enrich_book(id, &theirs, Some(source)).await.unwrap();
                s.enrich_book(id, &theirs, None).await.unwrap();
            }

            let mut now = columns(&s, id).await;
            if col == reader_values::KIND {
                // The user's kind is the reader's layer, shown over the providers' own.
                let book = s.get_book(id).await.unwrap().unwrap();
                assert_eq!(book.shown_kind(), Some("kind-2"));
                assert_eq!(book.kind.as_deref(), Some("kind-3"));
                let at = now.iter().position(|(c, _)| c == col).unwrap();
                now[at] = corrected[at].clone();
            }
            assert_eq!(now, corrected, "{col} was overwritten");
            assert_eq!(
                s.field_source(id, col).await.unwrap().as_deref(),
                Some("user"),
                "{col} lost the user's claim"
            );
        }
    }

    #[test]
    fn pairs_are_symmetric() {
        for rule in MERGE_RULES.iter() {
            let Some(other) = rule.pair else { continue };
            let back = MERGE_RULES
                .iter()
                .find(|r| r.col == other)
                .unwrap_or_else(|| panic!("{}: pair names no column", rule.col));
            assert_eq!(
                back.pair,
                Some(rule.col),
                "{} pairs with {other}, which does not pair back",
                rule.col
            );
        }
    }

    #[tokio::test]
    async fn owning_half_a_pair_holds_the_other_half() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();

        s.enrich_book(
            id,
            &Book {
                series: Some("Dune".into()),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();
        s.enrich_book(
            id,
            &Book {
                isbn_13: Some("9780441013593".into()),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();

        s.enrich_book(
            id,
            &Book {
                series: Some("Dune Chronicles".into()),
                series_index: Some(2.0),
                isbn_10: Some("0441013597".into()),
                ..Default::default()
            },
            Some(Source::OpenLibrary),
        )
        .await
        .unwrap();

        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.series.as_deref(), Some("Dune"));
        assert_eq!(
            got.series_index, None,
            "an index from a series the user did not name is not this book's"
        );
        assert_eq!(got.isbn_13.as_deref(), Some("9780441013593"));
        assert_eq!(
            got.isbn_10, None,
            "the other edition's isbn_10 landed beside the user's isbn_13"
        );
        assert_eq!(s.field_source(id, "series_index").await.unwrap(), None);
        assert_eq!(s.field_source(id, "isbn_10").await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_unowned_pair_still_fills() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s.upsert_book(&sample(), None).await.unwrap();
        s.enrich_book(
            id,
            &Book {
                series: Some("Dune".into()),
                series_index: Some(0.5),
                ..Default::default()
            },
            Some(Source::OpenLibrary),
        )
        .await
        .unwrap();
        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.series.as_deref(), Some("Dune"));
        assert_eq!(got.series_index, Some(0.5));
    }

    #[tokio::test]
    async fn subjects_are_replaced_whole_and_an_empty_set_says_nothing() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut b = sample();
        b.subjects = vec!["Fiction / Literary".into(), "Historical".into()];
        let id = s.upsert_book(&b, Some(Source::GoogleBooks)).await.unwrap();
        assert_eq!(
            s.get_book(id).await.unwrap().unwrap().subjects,
            vec!["Fiction / Literary", "Historical"]
        );

        s.enrich_book(id, &Book::default(), Some(Source::OpenLibrary))
            .await
            .unwrap();
        assert_eq!(
            s.get_book(id).await.unwrap().unwrap().subjects.len(),
            2,
            "an empty set must read as silence, not as 'no subjects'"
        );

        s.enrich_book(
            id,
            &Book {
                subjects: vec!["Provincial England".into()],
                ..Default::default()
            },
            Some(Source::OpenLibrary),
        )
        .await
        .unwrap();
        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.subjects, vec!["Provincial England"]);
        assert_eq!(
            s.field_source(id, "subjects").await.unwrap().as_deref(),
            Some("openlibrary")
        );
    }

    #[tokio::test]
    async fn the_upsert_honours_the_user_guard_too() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut b = sample();
        b.description = Some("what the provider said".into());
        let id = s.upsert_book(&b, Some(Source::GoogleBooks)).await.unwrap();

        s.enrich_book(
            id,
            &Book {
                description: Some("what I actually think".into()),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();

        let mut refreshed = sample();
        refreshed.description = Some("the provider, again".into());
        refreshed.publisher = Some("Blackwood".into());
        assert_eq!(
            s.upsert_book(&refreshed, Some(Source::OpenLibrary))
                .await
                .unwrap(),
            id
        );

        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.description.as_deref(), Some("what I actually think"));
        assert_eq!(
            got.publisher.as_deref(),
            Some("Blackwood"),
            "one held field must not hold the rest of the record"
        );
        assert_eq!(
            s.field_source(id, "description").await.unwrap().as_deref(),
            Some("user")
        );
        assert_eq!(
            s.field_source(id, "publisher").await.unwrap().as_deref(),
            Some("openlibrary")
        );
    }

    #[tokio::test]
    async fn a_fallback_record_claims_only_the_gaps_it_filled() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    description: Some("from the provider".into()),
                    ..Default::default()
                },
                Some(Source::GoogleBooks),
            )
            .await
            .unwrap();

        s.fill_book(
            id,
            &Book {
                title: Some("MIDDLEMARCH (epub metadata)".into()),
                description: Some("from the file".into()),
                language: Some("en".into()),
                ..Default::default()
            },
            Some(Source::Epub),
        )
        .await
        .unwrap();

        let got = s.get_book(id).await.unwrap().unwrap();
        assert_eq!(got.title.as_deref(), Some("Middlemarch"), "stored wins");
        assert_eq!(got.description.as_deref(), Some("from the provider"));
        assert_eq!(got.language.as_deref(), Some("en"), "the gap is filled");

        let mut got = sources(&s, id).await;
        got.sort();
        assert_eq!(
            got,
            vec![
                ("description".to_string(), "googlebooks".to_string()),
                ("language".to_string(), "epub".to_string()),
                ("title".to_string(), "googlebooks".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn delete_returns_cover_path() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut b = sample();
        b.cover_path = Some("database/images/x.jpg".into());
        let id = s.upsert_book(&b, None).await.unwrap();
        let cover = s.delete_book(id).await.unwrap();
        assert_eq!(cover.as_deref(), Some("database/images/x.jpg"));
        assert!(s.get_book(id).await.unwrap().is_none());
        assert!(matches!(
            s.delete_book(id).await,
            Err(EngineError::NotFound(_))
        ));
    }
}

#[cfg(test)]
mod props {
    use super::tests_support::*;
    use super::{Book, BookFilter, BookQuery, Storage};
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn merging_twice_equals_merging_once(
            src_texts in proptest::collection::vec("[a-c]{1,3}", 0..6),
            dst_texts in proptest::collection::vec("[a-c]{1,3}", 0..6),
            src_words in proptest::collection::vec("[x-z]{1,2}", 0..4),
            dst_words in proptest::collection::vec("[x-z]{1,2}", 0..4),
        ) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let s = fixture(&src_texts, &dst_texts, &src_words, &dst_words).await;
                let (src, dst) = (s.src, s.dst);

                let first = s.storage.merge_books(src, dst).await.unwrap();
                prop_assert!(first.src_existed);
                let (stays, goes) = (first.remains, if first.remains == src { dst } else { src });
                let after_one = snapshot(&s.storage, stays).await;

                let second = s.storage.merge_books(goes, stays).await.unwrap();
                prop_assert!(!second.src_existed, "one is gone; there is nothing left to do");
                prop_assert_eq!(
                    second,
                    super::MergeReport { remains: stays, ..super::MergeReport::default() }
                );
                prop_assert_eq!(after_one, snapshot(&s.storage, stays).await);
                Ok(())
            })?;
        }

        #[test]
        fn paging_partitions_the_library(
            titles in proptest::collection::vec("[a-c]", 1..7),
            years in proptest::collection::vec(proptest::option::of(1960i64..1963), 1..7),
            page in 1usize..5,
            sort in 0usize..5,
        ) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let sort = [
                    super::BookSort::LastModified,
                    super::BookSort::Title,
                    super::BookSort::Progress,
                    super::BookSort::Year,
                    super::BookSort::Author,
                ][sort];
                let s = Storage::connect("sqlite::memory:").await.unwrap();
                for (i, title) in titles.iter().enumerate() {
                    s.upsert_book(
                        &Book {
                            title: Some(title.clone()),
                            authors: vec![title.clone()],
                            publish_year: *years.get(i).unwrap_or(&None),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                    .unwrap();
                }

                let whole: Vec<Option<i64>> = s
                    .list_books(&BookQuery { sort, ..Default::default() })
                    .await
                    .unwrap()
                    .iter()
                    .map(|b| b.id)
                    .collect();

                let mut walked = Vec::new();
                let mut offset = 0i64;
                loop {
                    let got = s
                        .list_books(&BookQuery::new(page as i64, sort).at_offset(offset))
                        .await
                        .unwrap();
                    if got.is_empty() {
                        break;
                    }
                    walked.extend(got.iter().map(|b| b.id));
                    offset += page as i64;
                }
                prop_assert_eq!(&walked, &whole, "{:?} at page size {}", sort, page);
                prop_assert_eq!(
                    s.count_books(&BookFilter::default()).await.unwrap(),
                    walked.len() as i64
                );
                Ok(())
            })?;
        }
    }
}

#[cfg(test)]
mod tests_support {
    use super::*;
    use crate::storage::NewHighlight;

    pub struct Fixture {
        pub storage: Storage,
        pub src: i64,
        pub dst: i64,
    }

    /// One writer per `MERGE_RULES` column; tests assert its names equal the table's, so a new rule
    /// fails loudly.
    #[allow(clippy::type_complexity)]
    pub const PROBES: [(&str, fn(&mut Book, u32)); 20] = [
        ("title", |b, n| b.title = Some(format!("title-{n}"))),
        ("authors", |b, n| b.authors = vec![format!("author-{n}")]),
        ("translators", |b, n| {
            b.translators = vec![format!("translator-{n}")]
        }),
        ("publisher", |b, n| b.publisher = Some(format!("pub-{n}"))),
        ("publish_year", |b, n| {
            b.publish_year = Some(1900 + i64::from(n))
        }),
        ("first_published", |b, n| {
            b.first_published = Some(1800 + i64::from(n))
        }),
        ("language", |b, n| b.language = Some(format!("l{n}"))),
        ("isbn_10", |b, n| b.isbn_10 = Some(format!("isbn10-{n}"))),
        ("isbn_13", |b, n| b.isbn_13 = Some(format!("isbn13-{n}"))),
        ("openlibrary_key", |b, n| {
            b.openlibrary_key = Some(format!("/works/OL{n}W"))
        }),
        ("googlebooks_id", |b, n| {
            b.googlebooks_id = Some(format!("gb-{n}"))
        }),
        ("cover_url", |b, n| {
            b.cover_url = Some(format!("https://example.invalid/{n}.jpg"))
        }),
        ("cover_path", |b, n| {
            b.cover_path = Some(format!("database/images/{n}.jpg"))
        }),
        ("page_count", |b, n| b.page_count = Some(100 + i64::from(n))),
        ("description", |b, n| {
            b.description = Some(format!("description-{n}"))
        }),
        ("first_sentence", |b, n| {
            b.first_sentence = Some(format!("first-{n}"))
        }),
        ("subjects", |b, n| b.subjects = vec![format!("subject-{n}")]),
        ("series", |b, n| b.series = Some(format!("series-{n}"))),
        ("series_index", |b, n| {
            b.series_index = Some(f64::from(n) + 0.5)
        }),
        ("kind", |b, n| b.kind = Some(format!("kind-{n}"))),
    ];

    pub fn says_everything(n: u32) -> Book {
        let mut b = Book::default();
        for (_, set) in PROBES {
            set(&mut b, n);
        }
        b
    }

    pub async fn columns(storage: &Storage, id: i64) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        for (col, _) in PROBES {
            let v: Option<String> = sqlx::query_scalar(&format!(
                "SELECT CAST({col} AS TEXT) FROM books WHERE id = ?"
            ))
            .bind(id)
            .fetch_one(storage.pool())
            .await
            .unwrap();
            out.push((col.to_string(), v));
        }
        out
    }

    pub fn probes_cover_the_merge_table() {
        let probed: Vec<&str> = PROBES.iter().map(|(c, _)| *c).collect();
        let ruled: Vec<&str> = super::MERGE_RULES.iter().map(|r| r.col).collect();
        assert_eq!(
            probed, ruled,
            "PROBES must name every MERGE_RULES column, in order: a column with \
             no probe is a column no provenance test covers"
        );
    }

    /// Highlights are keyed on text: a text in both lists is an identity collision, in one a plain
    /// move.
    /// Flashcard words work the same way against `UNIQUE(book_id, word)`.
    pub async fn fixture(
        src_texts: &[String],
        dst_texts: &[String],
        src_words: &[String],
        dst_words: &[String],
    ) -> Fixture {
        let storage = Storage::connect("sqlite::memory:").await.unwrap();
        let mk = |title: &str| Book {
            title: Some(title.to_string()),
            ..Default::default()
        };
        let src = storage.upsert_book(&mk("src"), None).await.unwrap();
        let dst = storage.upsert_book(&mk("dst"), None).await.unwrap();

        for (book_id, texts) in [(src, src_texts), (dst, dst_texts)] {
            for t in texts {
                let h = NewHighlight {
                    text: t.clone(),
                    chapter: None,
                    page: Some(1),
                    pos0: Some(format!("/body/p[1]/text().{t}")),
                    pos1: None,
                    ko_datetime: Some("2026-01-01 00:00:00".into()),
                    ko_datetime_updated: None,
                    color: None,
                    note: None,
                    source: "koreader".into(),
                };
                storage.insert_highlight(book_id, &h).await.unwrap();
            }
        }
        for (book_id, words) in [(src, src_words), (dst, dst_words)] {
            for w in words {
                storage.insert_flashcard(book_id, None, w, None).await.ok();
            }
        }
        Fixture { storage, src, dst }
    }

    pub async fn snapshot(storage: &Storage, dst: i64) -> (Vec<String>, Vec<String>, i64) {
        let mut texts: Vec<String> = storage
            .list_highlights(dst)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.text)
            .collect();
        texts.sort();
        let mut words: Vec<String> = storage
            .list_flashcards_for_book(dst)
            .await
            .unwrap()
            .into_iter()
            .map(|f| f.word)
            .collect();
        words.sort();
        let books: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(storage.pool())
            .await
            .unwrap();
        (texts, words, books)
    }
}
