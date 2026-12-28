//! How long queries take over a large library: 10,000 items, 100,000 passages, 5,000 notes.
//! A measurement, not a check. Run in release, where SQLite is optimised as it ships:
//! `cargo test -p bookmole --release --lib query::perf_tests -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use super::db_tests::{engine, exec, request};
use super::{QuerySort, Scope};
use crate::Engine;

const WORDS: &[&str] = &[
    "grief",
    "moral",
    "stupidity",
    "vocation",
    "river",
    "marriage",
    "provincial",
    "egoism",
    "sympathy",
    "reform",
    "duty",
    "growing",
    "good",
    "world",
    "unhistoric",
    "acts",
    "faithfully",
    "hidden",
    "life",
    "tombs",
];

async fn seed(e: &Engine) {
    let words: Vec<String> = WORDS
        .iter()
        .enumerate()
        .map(|(i, w)| format!("({i}, '{w}')"))
        .collect();
    let words = words.join(", ");
    let n = WORDS.len();
    for sql in [
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10000)
         INSERT INTO books (id, title, sort_title, sort_author, authors, first_published,
                            publish_year, language, kind, page_count, cover_path, created_at,
                            last_modified, removed_at)
         SELECT i,
                CASE WHEN i % 500 = 0 THEN 'Middlemarch ' || i ELSE 'Book ' || i END,
                'Book ' || i, 'k' || (i % 100),
                CASE i % 10 WHEN 0 THEN '[\"George Eliot\"]' WHEN 1 THEN '[\"Mary Shelley\"]'
                            ELSE '[\"Author ' || (i % 900) || '\"]' END,
                CASE WHEN i % 3 = 0 THEN 1800 + i % 220 END, 1900 + i % 120,
                CASE i % 3 WHEN 0 THEN 'en' WHEN 1 THEN 'en-GB' ELSE 'fr' END,
                CASE i % 4 WHEN 0 THEN 'book' WHEN 1 THEN 'paper' WHEN 2 THEN 'poem' END,
                CASE WHEN i % 5 = 0 THEN NULL ELSE 300 END,
                CASE WHEN i % 2 = 0 THEN 'c/' || i END,
                1600000000 + i * 10800, 1600000000 + i * 10800,
                CASE WHEN i % 200 = 0 THEN 1700000000 END
           FROM n"
            .to_string(),
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
         INSERT OR IGNORE INTO book_tags (book_id, tag, source)
         SELECT 1 + i % 10000, CASE WHEN i % 7 = 0 THEN 'classic' ELSE 'tag' || (i % 50) END,
                'goodreads' FROM n"
            .into(),
        "INSERT INTO book_lists (id, name, created_at, updated_at)
         SELECT value, 'List ' || value, 0, 0 FROM json_each('[1,2,3,4,5,6,7,8,9,10]')"
            .into(),
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
         INSERT OR IGNORE INTO book_list_entries (list_id, book_id, position, added_at)
         SELECT 1 + i % 10, 1 + (i * 7) % 10000, i, 0 FROM n"
            .into(),
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 12000)
         INSERT INTO readings (book_id, status, started_at, finished_at, current_page,
                               created_at, last_modified)
         SELECT 1 + i % 10000,
                CASE WHEN i <= 10000 AND i % 5 = 0 THEN 'reading'
                     WHEN i <= 10000 AND i % 5 = 1 THEN 'abandoned' ELSE 'finished' END,
                1600000000 + i * 9000,
                CASE WHEN i <= 10000 AND i % 5 IN (0, 1) THEN NULL
                     ELSE 1600000000 + i * 9000 + 2000000 END,
                i % 300, i, i
           FROM n"
            .into(),
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 12000)
         INSERT INTO copies (book_id, form, tenure, have_now, learned_from, created_at,
                             updated_at)
         SELECT 1 + i % 10000, CASE i % 3 WHEN 0 THEN 'file' WHEN 1 THEN 'print' ELSE 'app' END,
                'own', CASE i % 4 WHEN 0 THEN 0 WHEN 1 THEN 1 END, 'user', i, i FROM n"
            .into(),
        "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
         SELECT id, 'doi', '10.1000/' || id, 'user', 0 FROM books WHERE kind = 'paper'"
            .into(),
        format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000),
                  w(k, w) AS (VALUES {words})
             INSERT INTO highlights (id, book_id, text, page, color, origin, source, ko_datetime,
                                     annotation, identity_hash, created_at)
             SELECT i, 1 + (i * 7) % 10000,
                    (SELECT w FROM w WHERE k = i % {n}) || ' ' ||
                    (SELECT w FROM w WHERE k = (i * 7) % {n}) || ' ' ||
                    (SELECT w FROM w WHERE k = (i * 13) % {n}) || ' passage ' || i,
                    i % 400,
                    CASE i % 3 WHEN 0 THEN 'yellow' WHEN 1 THEN 'red' END,
                    CASE i % 4 WHEN 0 THEN 'koreader' WHEN 1 THEN 'apple_books'
                               WHEN 2 THEN 'preview' END, 'koreader',
                    CASE WHEN i % 5 <> 0 THEN strftime('%Y-%m-%d %H:%M:%S',
                         1577836800 + (i * 1777) % 220000000, 'unixepoch') END,
                    CASE WHEN i % 10 = 0 THEN 'a note on ' ||
                         (SELECT w FROM w WHERE k = (i * 3) % {n}) END,
                    'h' || i, 1577836800 + (i * 1777) % 220000000
               FROM n"
        ),
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
         INSERT INTO notes (id, book_id, file_path, title, kind, created_at, last_modified,
                            latest_part_at, parts)
         SELECT i, CASE WHEN i % 3 = 0 THEN NULL ELSE 1 + (i * 7) % 10000 END,
                'n/' || i || '.md', 'Note ' || i,
                CASE i % 5 WHEN 0 THEN 'note' WHEN 1 THEN 'question' WHEN 2 THEN 'claim'
                           WHEN 3 THEN 'session' ELSE 'literature' END,
                1600000000 + i * 40000, 1600000000 + i * 41000, 1600000000 + i * 41000,
                1 + i % 3
           FROM n"
            .into(),
        format!(
            "WITH w(k, w) AS (VALUES {words})
             INSERT INTO note_bodies (note_id, body)
             SELECT id, 'On ' || (SELECT w FROM w WHERE k = id % {n}) || ' and ' ||
                        (SELECT w FROM w WHERE k = (id * 11) % {n}) || '. [[Note ' ||
                        (1 + (id * 13) % 5000) || ']]'
               FROM notes"
        ),
        "INSERT INTO notes_fts (rowid, title, body)
         SELECT n.id, n.title, b.body FROM notes n JOIN note_bodies b ON b.note_id = n.id"
            .into(),
        "INSERT OR IGNORE INTO note_links (from_note, ordinal, form, to_note, target_title)
         SELECT id, 0, 'wikilink', 1 + (id * 13) % 5000, 'Note ' || (1 + (id * 13) % 5000) FROM notes"
            .into(),
        "INSERT OR IGNORE INTO citations (note_id, highlight_id, created_at)
         SELECT id, 1 + (id * 17) % 100000, 0 FROM notes"
            .into(),
        "ANALYZE".into(),
    ] {
        exec(e, &sql).await;
    }
}

/// The least of several runs: the machine may be busy with other work.
async fn least(e: &Engine, r: &super::QueryRequest) -> (Duration, usize) {
    let mut best = Duration::MAX;
    let mut rows = 0;
    for _ in 0..5 {
        let started = Instant::now();
        let page = e.query(r).await.unwrap();
        best = best.min(started.elapsed());
        rows = page.rows.len();
    }
    (best, rows)
}

#[tokio::test]
#[ignore = "a measurement, not a check"]
async fn queries_over_a_large_library() {
    let (_tmp, e) = engine().await;
    let started = Instant::now();
    seed(&e).await;
    eprintln!("seeded in {:?}", started.elapsed());
    let cases: &[(Scope, &str, Option<QuerySort>)] = &[
        (Scope::Items, "", None),
        (Scope::Items, "tag:classic", None),
        (
            Scope::Items,
            "author:eliot year:1850..1880 -kind:poem",
            None,
        ),
        (Scope::Items, "state:reading", Some(QuerySort::Progress)),
        (
            Scope::Items,
            "copy:file -state:unread",
            Some(QuerySort::Title),
        ),
        (Scope::Items, "passage:(marked:2024 has:annotation)", None),
        (
            Scope::Items,
            "note:(kind:question)",
            Some(QuerySort::Author),
        ),
        (Scope::Items, "middlemarch", None),
        (Scope::Items, "eliot", Some(QuerySort::Title)),
        (
            Scope::Items,
            "list:\"list 3\" OR doi:10.1000/5",
            Some(QuerySort::Year),
        ),
        (Scope::Items, "kind:book", None),
        (Scope::Items, "citekey:eliot1871", None),
        (Scope::Items, "zotero:users/42/items/ABCD2345", None),
        (Scope::Items, "part-of:(title:middlemarch)", None),
        (Scope::Passages, "", None),
        (Scope::Passages, "", Some(QuerySort::Item)),
        (Scope::Passages, "item:(author:eliot) marked:30d", None),
        (Scope::Passages, "item:(author:eliot) marked:2y", None),
        (Scope::Passages, "grief", None),
        (Scope::Passages, "moral -grief", Some(QuerySort::Marked)),
        (Scope::Passages, "colour:yellow page:100..200", None),
        (Scope::Passages, "mark:underline label:xiv", None),
        (Scope::Passages, "cited-by:(kind:question)", None),
        (
            Scope::Passages,
            "origin:apple-books has:annotation",
            Some(QuerySort::Page),
        ),
        (Scope::Notes, "", None),
        (Scope::Notes, "links-to:(item:(kind:paper))", None),
        (Scope::Notes, "kind:question created:1y", None),
        (Scope::Notes, "grief", None),
        (Scope::Notes, "cites:(item:(tag:classic))", None),
        (Scope::Notes, "has:backlinks", Some(QuerySort::Title)),
        (
            Scope::Notes,
            "links-from:(cites:(colour:yellow))",
            Some(QuerySort::Created),
        ),
    ];
    measure(&e, cases).await;

    eprintln!("\nwith candidate indexes, which the schema does not have:");
    for sql in CANDIDATE_INDEXES {
        eprintln!("  {sql}");
        exec(&e, sql).await;
    }
    exec(&e, "ANALYZE").await;
    measure(&e, cases).await;
}

/// Indexes this measurement weighs; none is in a migration (`idx_highlights_marked` is, since
/// 0052).
const CANDIDATE_INDEXES: &[&str] = &[
    "CREATE INDEX idx_notes_last_modified ON notes (last_modified, id)",
    "CREATE INDEX idx_notes_created ON notes (created_at, id)",
];

fn index_name(create: &str) -> &str {
    create.split_whitespace().nth(2).unwrap_or(create)
}

async fn measure(e: &Engine, cases: &[(Scope, &str, Option<QuerySort>)]) {
    for (scope, text, sort) in cases {
        let mut r = request(*scope, text);
        r.limit = 50;
        r.sort = *sort;
        let (first, rows) = least(e, &r).await;
        r.cursor = e.query(&r).await.unwrap().next;
        let second = if r.cursor.is_some() {
            format!("{:?}", least(e, &r).await.0)
        } else {
            "-".into()
        };
        r.cursor = None;
        let (_, _, plan) = super::run::plan(&r).unwrap();
        let explained = e.storage().explain_query(*scope, &plan).await.unwrap();
        let scans: Vec<&String> = explained
            .iter()
            .filter(|l| {
                (l.starts_with("SCAN") && !l.contains("VIRTUAL TABLE"))
                    || CANDIDATE_INDEXES.iter().any(|c| l.contains(index_name(c)))
            })
            .collect();
        eprintln!(
            "{:>7?}  next page {second:>10}  {rows:>3} rows  {scope:<8} {text:?} {}",
            first,
            sort.map_or("", |s| s.as_str())
        );
        for s in scans {
            eprintln!("          {s}");
        }
    }
}
