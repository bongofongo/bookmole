use super::*;
use crate::book::Book;
use crate::storage::Storage;
use std::collections::BTreeMap;

async fn fresh() -> Storage {
    Storage::open("sqlite::memory:").await.unwrap()
}

async fn file(dir: &std::path::Path) -> Storage {
    Storage::open(&format!("sqlite://{}", dir.join("library.db").display()))
        .await
        .unwrap()
}

async fn rows(s: &Storage) -> Vec<(String, Option<i64>, String, Option<String>)> {
    sqlx::query_as("SELECT entity, entity_id, change, fields FROM events ORDER BY seq")
        .fetch_all(s.pool())
        .await
        .unwrap()
}

async fn clear(s: &Storage) {
    sqlx::query("DELETE FROM events")
        .execute(s.pool())
        .await
        .unwrap();
}

async fn run(s: &Storage, sql: &str) {
    sqlx::raw_sql(sql).execute(s.pool()).await.unwrap();
}

async fn trigger_names(s: &Storage) -> BTreeSet<String> {
    let mut conn = s.pool().acquire().await.unwrap();
    installed(&mut conn).await.unwrap().into_keys().collect()
}

fn middlemarch() -> Book {
    Book {
        title: Some("Middlemarch".into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    }
}

/// Every table of the schema is told of, or named silent with why, so a table a migration adds
/// is neither: this fails until it is one or the other.
#[tokio::test]
async fn every_table_is_told_of_or_named_silent() {
    let s = fresh().await;
    let names = trigger_names(&s).await;
    let all: Vec<(String, String)> =
        sqlx::query_as("SELECT name, coalesce(sql, '') FROM sqlite_master WHERE type = 'table'")
            .fetch_all(s.pool())
            .await
            .unwrap();
    let virtual_tables: Vec<&str> = all
        .iter()
        .filter(|(_, sql)| sql.starts_with("CREATE VIRTUAL TABLE"))
        .map(|(n, _)| n.as_str())
        .collect();
    let told: BTreeSet<String> = sources().unwrap().into_iter().map(|s| s.table).collect();
    let mut unclassified = Vec::new();
    for (table, _) in &all {
        let derived = virtual_tables
            .iter()
            .any(|v| table == v || table.starts_with(&format!("{v}_")));
        if derived || table.starts_with("sqlite_") || table.starts_with("fongo_") {
            continue;
        }
        if told.contains(table) {
            for suffix in ["ai", "au", "bd"] {
                let name = format!("{PREFIX}{table}_{suffix}");
                assert!(names.contains(&name), "no trigger {name}");
            }
        } else if silent(table) {
            assert!(
                !names
                    .iter()
                    .any(|n| n.starts_with(&format!("{PREFIX}{table}_"))),
                "{table} is silent but has triggers"
            );
        } else {
            unclassified.push(table.clone());
        }
    }
    assert!(
        unclassified.is_empty(),
        "tell of these tables (a synced table, or `LOCAL`) or name them in `SILENT` with why: \
         {unclassified:?}"
    );
    for (table, _) in SILENT {
        assert!(
            all.iter().any(|(t, _)| t == table),
            "{table} is gone; take it off `SILENT`"
        );
        assert!(!told.contains(*table));
    }
    assert!(told.len() > 25, "{told:?}");
    assert!(names.contains(&format!("{PREFIX}prune")));
}

/// A row with no id is named by its key, never by text a reader wrote.
#[tokio::test]
async fn a_table_without_ids_names_its_rows_by_key() {
    for source in sources().unwrap() {
        assert!(
            source.id.is_some() || !source.key.is_empty(),
            "{} has neither an id nor a key",
            source.table
        );
    }
    let s = fresh().await;
    run(
        &s,
        "INSERT INTO dismissed_shelves (source, tag, dismissed_at) VALUES ('goodreads', 'to-read', 0);
         INSERT INTO device_names (device_id, name) VALUES ('d41d8cd9', 'The study');",
    )
    .await;
    let keys: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT entity, key FROM events ORDER BY seq")
            .fetch_all(s.pool())
            .await
            .unwrap();
    assert_eq!(
        keys,
        [
            ("dismissed_shelves".into(), Some("goodreads:1".into())),
            ("device_names".into(), Some("d41d8cd9".into())),
        ]
    );
}

/// A row moved from one entity to another is a change to both.
#[tokio::test]
async fn a_row_moved_to_another_owner_is_told_to_the_one_it_left() {
    let s = fresh().await;
    let middlemarch = s.upsert_book(&middlemarch(), None).await.unwrap();
    let romola = s
        .upsert_book(
            &Book {
                title: Some("Romola".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    run(
        &s,
        &format!(
            "INSERT INTO book_tags (book_id, tag, source) VALUES ({middlemarch}, 'victorian', 'user')"
        ),
    )
    .await;
    clear(&s).await;
    run(
        &s,
        &format!("UPDATE book_tags SET book_id = {romola} WHERE book_id = {middlemarch}"),
    )
    .await;
    assert_eq!(
        rows(&s).await,
        [
            (
                "book_tags".into(),
                Some(middlemarch),
                "changed".into(),
                Some(r#"["book_id"]"#.into())
            ),
            (
                "book_tags".into(),
                Some(romola),
                "changed".into(),
                Some(r#"["book_id"]"#.into())
            ),
        ]
    );
}

/// The reference an event carries is read when the write is made, of the entity a row of
/// another table belongs to too.
#[tokio::test]
async fn an_event_carries_the_reference_its_entity_had_when_written() {
    let s = fresh().await;
    let book = s.upsert_book(&middlemarch(), None).await.unwrap();
    run(
        &s,
        &format!(
            "INSERT INTO item_refs (ref, book_id, created_at) VALUES ('mdlmrch', {book}, 0);
             INSERT INTO book_tags (book_id, tag, source) VALUES ({book}, 'victorian', 'user');
             DELETE FROM books WHERE id = {book};"
        ),
    )
    .await;
    let refs: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT entity, change, ref FROM events ORDER BY seq")
            .fetch_all(s.pool())
            .await
            .unwrap();
    assert_eq!(
        refs,
        [
            ("books".into(), "added".into(), None),
            ("item_refs".into(), "added".into(), Some("mdlmrch".into())),
            ("book_tags".into(), "added".into(), Some("mdlmrch".into())),
            ("books".into(), "removed".into(), Some("mdlmrch".into())),
        ]
    );
}

#[tokio::test]
async fn an_open_that_finds_the_triggers_as_wanted_writes_nothing() {
    let s = fresh().await;
    let mut conn = s.pool().acquire().await.unwrap();
    assert_eq!(install(&mut conn).await.unwrap(), 0);
}

#[tokio::test]
async fn a_column_added_to_a_table_is_told_once_the_library_opens_again() {
    let dir = tempfile::tempdir().unwrap();
    let s = file(dir.path()).await;
    let book = s.upsert_book(&middlemarch(), None).await.unwrap();
    run(&s, "ALTER TABLE books ADD COLUMN shelf_mark TEXT").await;
    clear(&s).await;
    run(&s, "UPDATE books SET shelf_mark = 'E1' WHERE true").await;
    assert_eq!(rows(&s).await, []);
    s.pool().close().await;

    let s = file(dir.path()).await;
    let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = ?")
        .bind(format!("{PREFIX}books_au"))
        .fetch_one(s.pool())
        .await
        .unwrap();
    assert!(sql.contains("shelf_mark"), "{sql}");
    run(&s, "UPDATE books SET shelf_mark = 'E2' WHERE true").await;
    assert_eq!(
        rows(&s).await,
        [(
            "books".into(),
            Some(book),
            "changed".into(),
            Some(r#"["shelf_mark"]"#.into())
        )]
    );
}

#[tokio::test]
async fn an_update_that_changes_nothing_or_only_what_is_derived_tells_nothing() {
    let s = fresh().await;
    let book = s.upsert_book(&middlemarch(), None).await.unwrap();
    clear(&s).await;
    run(&s, "UPDATE books SET title = title").await;
    run(&s, "UPDATE books SET sort_title = 'zzz', last_modified = 1").await;
    assert_eq!(rows(&s).await, []);
    run(
        &s,
        "UPDATE books SET title = 'Middlemarch, a Study', sort_title = 'm'",
    )
    .await;
    assert_eq!(
        rows(&s).await,
        [(
            "books".into(),
            Some(book),
            "changed".into(),
            Some(r#"["title"]"#.into())
        )]
    );
}

#[tokio::test]
async fn a_row_removed_with_the_row_it_belongs_to_is_not_told_again() {
    let s = fresh().await;
    let book = s.upsert_book(&middlemarch(), None).await.unwrap();
    run(
        &s,
        &format!("INSERT INTO book_tags (book_id, tag, source) VALUES ({book}, 'novels', 'user')"),
    )
    .await;
    clear(&s).await;
    run(&s, &format!("DELETE FROM books WHERE id = {book}")).await;
    let told: Vec<String> = rows(&s).await.into_iter().map(|r| r.0).collect();
    assert_eq!(told, ["books"]);

    let other = s.upsert_book(&middlemarch(), None).await.unwrap();
    run(
        &s,
        &format!("INSERT INTO book_tags (book_id, tag, source) VALUES ({other}, 'novels', 'user')"),
    )
    .await;
    clear(&s).await;
    run(&s, "DELETE FROM book_tags").await;
    assert_eq!(
        rows(&s).await,
        [("book_tags".into(), Some(other), "removed".into(), None)]
    );
}

/// The triggers this build writes on a new library, with the version they were recorded at.
const TRIGGERS_GOLDEN: &str = "src/storage/events_triggers.txt";

#[tokio::test]
async fn a_change_to_the_triggers_moves_their_version() {
    let s = fresh().await;
    let mut conn = s.pool().acquire().await.unwrap();
    let mut all = String::new();
    for (name, sql) in wanted(&mut conn).await.unwrap() {
        all.push_str(&format!("{name}\n{sql}\n"));
    }
    let now = format!(
        "version {TRIGGERS_VERSION}\nsha256 {}\n",
        crate::notes::sha256_hex(all.as_bytes())
    );
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(TRIGGERS_GOLDEN);
    let recorded = std::fs::read_to_string(&path).unwrap_or_default();
    if recorded == now {
        return;
    }
    let version: Option<i64> = recorded
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("version "))
        .and_then(|v| v.parse().ok());
    assert_ne!(
        version,
        Some(TRIGGERS_VERSION),
        "the triggers changed but TRIGGERS_VERSION did not: bump it, then re-record \
         {TRIGGERS_GOLDEN} with UPDATE_GOLDEN=1"
    );
    if std::env::var("UPDATE_GOLDEN").is_ok() {
        std::fs::write(&path, now).unwrap();
        return;
    }
    panic!("TRIGGERS_VERSION moved: re-record {TRIGGERS_GOLDEN} with UPDATE_GOLDEN=1");
}

#[tokio::test]
async fn a_rolled_back_write_leaves_no_event() {
    let s = fresh().await;
    let mut tx = s.pool().begin().await.unwrap();
    sqlx::query("INSERT INTO books (title, authors, created_at, last_modified) VALUES ('Romola', '[]', 0, 0)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(rows(&s).await, []);
}

async fn seed_old(s: &Storage, n: i64, at: i64) {
    run(
        s,
        &format!(
            "WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < {n})
             INSERT INTO events (at, entity, entity_id, change) SELECT {at}, 'books', i, 'added' FROM k"
        ),
    )
    .await;
}

#[tokio::test]
async fn pruning_drops_what_is_older_than_thirty_days_but_keeps_the_newest_thousand() {
    let s = fresh().await;
    let now = now_ms();
    seed_old(&s, 1_500, now - KEEP_MS - 1).await;
    let mut conn = s.pool().acquire().await.unwrap();
    assert_eq!(prune(&mut conn, now).await.unwrap(), 500);
    let (count, min): (i64, i64) = sqlx::query_as("SELECT count(*), min(seq) FROM events")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!((count, min), (1_000, 501));

    // Young events stay however many there are.
    drop(conn);
    seed_old(&s, 2_000, now).await;
    let mut conn = s.pool().acquire().await.unwrap();
    prune(&mut conn, now).await.unwrap();
    let (count, min): (i64, i64) = sqlx::query_as("SELECT count(*), min(seq) FROM events")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!((count, min), (2_000, 1_501));
}

#[tokio::test]
async fn writing_prunes_as_it_goes() {
    let s = fresh().await;
    let now = now_ms();
    seed_old(&s, 3_000, now - KEEP_MS - 1).await;
    // The 3,072nd insert prunes.
    for _ in 0..72 {
        s.upsert_book(&middlemarch(), None).await.unwrap();
    }
    let (count, min): (i64, i64) = sqlx::query_as("SELECT count(*), min(seq) FROM events")
        .fetch_one(s.pool())
        .await
        .unwrap();
    assert!((1_000..3_072).contains(&count), "{count}");
    assert!(min > 1, "{min}");
}

#[tokio::test]
async fn a_pruning_write_reads_at_most_a_batch_however_long_the_backlog() {
    let s = fresh().await;
    let plan = async |sql: String| -> Vec<String> {
        sqlx::query_as::<_, (i64, i64, i64, String)>(&format!("EXPLAIN QUERY PLAN {sql}"))
            .fetch_all(s.pool())
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.3)
            .collect()
    };
    let batched = plan(prune_sql("0", Some(PRUNE_BATCH))).await;
    assert!(
        !batched.iter().any(|d| d.starts_with("SCAN")),
        "{batched:?}"
    );
    let whole = plan(prune_sql("0", None)).await;
    assert!(whole.iter().any(|d| d.starts_with("SCAN")), "{whole:?}");

    let now = now_ms();
    seed_old(&s, PRUNE_EVERY * 40 - 1, now - KEEP_MS - 1).await;
    s.upsert_book(&middlemarch(), None).await.unwrap();
    let (count, min): (i64, i64) = sqlx::query_as("SELECT count(*), min(seq) FROM events")
        .fetch_one(s.pool())
        .await
        .unwrap();
    assert_eq!(
        (count, min),
        (PRUNE_EVERY * 40 - PRUNE_BATCH, PRUNE_BATCH + 1)
    );
}

#[tokio::test]
async fn the_remote_mark_is_copied_into_each_event() {
    let s = fresh().await;
    let mut conn = s.pool().acquire().await.unwrap();
    mark_remote(&mut conn, true).await.unwrap();
    drop(conn);
    s.upsert_book(&middlemarch(), None).await.unwrap();
    let mut conn = s.pool().acquire().await.unwrap();
    mark_remote(&mut conn, false).await.unwrap();
    drop(conn);
    s.upsert_book(&middlemarch(), None).await.unwrap();
    let remote: Vec<bool> = sqlx::query_scalar("SELECT remote FROM events WHERE entity = 'books'")
        .fetch_all(s.pool())
        .await
        .unwrap();
    assert_eq!(remote, [true, false]);
}

#[tokio::test]
async fn the_facet_carries_words_and_never_the_reader_s_text() {
    let s = fresh().await;
    let book = s.upsert_book(&middlemarch(), None).await.unwrap();
    let facets: Vec<Option<String>> = sqlx::query_scalar("SELECT facet FROM events")
        .fetch_all(s.pool())
        .await
        .unwrap();
    assert!(
        facets
            .iter()
            .flatten()
            .all(|f| !f.contains("Middlemarch") && !f.contains("Eliot")),
        "{facets:?}"
    );
    assert!(book > 0);
}

#[tokio::test]
async fn a_remote_mark_left_by_a_crash_is_cleared_when_the_library_opens() {
    let dir = tempfile::tempdir().unwrap();
    let s = file(dir.path()).await;
    run(&s, "UPDATE event_log SET remote = 1").await;
    s.pool().close().await;
    let s = file(dir.path()).await;
    s.upsert_book(&middlemarch(), None).await.unwrap();
    let remote: Vec<bool> = sqlx::query_scalar("SELECT remote FROM events")
        .fetch_all(s.pool())
        .await
        .unwrap();
    assert_eq!(remote, [false]);
}

/// A library whose tables would go uncaptured is not opened; one whose triggers are only out
/// of date is.
#[tokio::test]
async fn a_library_left_without_its_triggers_is_refused_rather_than_changed_unseen() {
    let dir = tempfile::tempdir().unwrap();
    let path = format!("sqlite://{}", dir.path().join("library.db").display());
    let s = file(dir.path()).await;
    run(&s, "ALTER TABLE books ADD COLUMN shelf_mark TEXT").await;
    s.pool().close().await;
    FAIL_INSTALL.set(true);
    let stale = Storage::open(&path).await;
    FAIL_INSTALL.set(false);
    let stale = stale.expect("triggers there, though out of date");
    let mut conn = stale.pool().acquire().await.unwrap();
    uninstall(&mut conn).await.unwrap();
    drop(conn);
    stale.pool().close().await;

    FAIL_INSTALL.set(true);
    let refused = Storage::open(&path).await;
    FAIL_INSTALL.set(false);
    assert!(
        matches!(refused, Err(crate::error::EngineError::EventLog(_))),
        "{refused:?}"
    );
    let s = Storage::open(&path).await.expect("installs once it can");
    assert!(
        trigger_names(&s)
            .await
            .contains(&format!("{PREFIX}books_ai"))
    );
}

/// A build leaves alone the triggers of a newer one sharing the library.
#[tokio::test]
async fn a_newer_build_s_triggers_are_left_as_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let s = file(dir.path()).await;
    run(
        &s,
        &format!(
            "UPDATE event_log SET triggers = {};
             DROP TRIGGER {PREFIX}books_au;
             CREATE TRIGGER {PREFIX}future AFTER INSERT ON books BEGIN SELECT 1; END;",
            TRIGGERS_VERSION + 1
        ),
    )
    .await;
    let before = trigger_names(&s).await;
    s.pool().close().await;
    let s = file(dir.path()).await;
    assert_eq!(trigger_names(&s).await, before);
    let mut conn = s.pool().acquire().await.unwrap();
    uninstall(&mut conn).await.unwrap();
    assert_eq!(installed(&mut conn).await.unwrap().len(), before.len());
    let version: i64 = sqlx::query_scalar("SELECT triggers FROM event_log")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(version, TRIGGERS_VERSION + 1);
}

/// What the log costs a large write, with its triggers and without, alternating so the machine's
/// drift falls on both. Not a CI case:
/// `cargo test --release -p bookmole --lib events_cost -- --ignored --nocapture --test-threads=1`.
mod cost {
    use super::*;
    use std::time::{Duration, Instant};

    const REPS: usize = 5;

    async fn library(dir: &std::path::Path, told: bool) -> Storage {
        let s = file(dir).await;
        if !told {
            let mut conn = s.pool().acquire().await.unwrap();
            uninstall(&mut conn).await.unwrap();
            assert!(installed(&mut conn).await.unwrap().is_empty());
        }
        s
    }

    fn median(mut d: Vec<Duration>) -> Duration {
        d.sort();
        d[d.len() / 2]
    }

    fn say(what: &str, with: Vec<Duration>, without: Vec<Duration>) {
        let (w, wo) = (median(with), median(without));
        eprintln!(
            "{what}: with events {w:.1?}, without {wo:.1?} ({:+.1}%), medians of {REPS}",
            (w.as_secs_f64() / wo.as_secs_f64() - 1.0) * 100.0
        );
    }

    /// The most a write pays for pruning: the write whose event prunes a full batch, behind a
    /// backlog of two million old events.
    #[tokio::test]
    #[ignore = "measurement; run explicitly"]
    async fn events_cost_of_a_write_that_prunes() {
        const BACKLOG: i64 = 1_954;
        let (mut pruning, mut plain) = (Vec::new(), Vec::new());
        for _ in 0..REPS {
            let dir = tempfile::tempdir().unwrap();
            let s = file(dir.path()).await;
            run(&s, &format!("DROP TRIGGER {PREFIX}prune")).await;
            let old = now_ms() - KEEP_MS - 1;
            run(
                &s,
                &format!(
                    "WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < {})
                     INSERT INTO events (at, entity, entity_id, change) SELECT {old}, 'books', i, 'added' FROM k",
                    PRUNE_EVERY * BACKLOG - 3
                ),
            )
            .await;
            let mut conn = s.pool().acquire().await.unwrap();
            install(&mut conn).await.unwrap();
            drop(conn);
            s.upsert_book(&middlemarch(), None).await.unwrap();
            for times in [&mut plain, &mut pruning] {
                let started = Instant::now();
                s.upsert_book(&middlemarch(), None).await.unwrap();
                times.push(started.elapsed());
            }
            let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
                .fetch_one(s.pool())
                .await
                .unwrap();
            assert_eq!(
                kept,
                PRUNE_EVERY * BACKLOG - PRUNE_BATCH,
                "one batch pruned"
            );
        }
        eprintln!(
            "a write that prunes 5,000 of 2,000,000 old events: {:.1?}, the write before it {:.1?}, medians of {REPS}",
            median(pruning),
            median(plain)
        );
    }

    #[tokio::test]
    #[ignore = "measurement; run explicitly"]
    async fn events_cost_of_a_5000_highlight_koreader_import() {
        const N: usize = 5_000;
        let mut lua = String::from("return {\n    [\"annotations\"] = {\n");
        for i in 1..=N {
            lua.push_str(&format!(
                "        [{i}] = {{ [\"text\"] = \"highlight number {i}\", \
                 [\"pos0\"] = \"/body/p[{i}]/text().0\", [\"pageno\"] = {i}, \
                 [\"datetime\"] = \"2026-01-01 00:00:00\" }},\n"
            ));
        }
        lua.push_str("    },\n    [\"doc_props\"] = { [\"title\"] = \"Enormous Book\" },\n}\n");
        let export = tempfile::tempdir().unwrap();
        let sdr = export.path().join("Enormous Book.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), &lua).unwrap();

        let (mut with, mut without) = (Vec::new(), Vec::new());
        for _ in 0..REPS {
            for told in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let s = library(dir.path(), told).await;
                s.upsert_book(
                    &Book {
                        title: Some("Enormous Book".into()),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
                let started = Instant::now();
                let report = crate::koreader::import(&s, export.path(), false)
                    .await
                    .unwrap();
                let took = started.elapsed();
                assert_eq!(report.imported[0].inserted, N);
                let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
                    .fetch_one(s.pool())
                    .await
                    .unwrap();
                assert_eq!(events > 1_000, told, "{events}");
                if told { &mut with } else { &mut without }.push(took);
            }
        }
        say("KOReader import of 5,000 highlights", with, without);
    }

    /// A library of `books` items: per item a copy with a place, a reading, ten passages, a note
    /// on the first citing it, a flashcard and a set-aside annotation; one item in ten in
    /// Recently deleted. One statement a table.
    fn seed(books: i64) -> Vec<String> {
        let n = format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {books})"
        );
        let h = format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})",
            books * 10
        );
        vec![
            format!(
                "{n} INSERT INTO books (id, title, created_at, last_modified)
                     SELECT i, 'Middlemarch ' || i, 1600000000 + i, 1600000000 + i FROM n"
            ),
            format!(
                "{n} INSERT INTO copies (id, book_id, form, tenure, learned_from, created_at, updated_at)
                     SELECT i, i, 'file', 'own', 'koreader', 0, 0 FROM n"
            ),
            format!(
                "{n} INSERT INTO copy_places (copy_id, kind, ref) SELECT i, 'reader', 'md5-' || i FROM n"
            ),
            format!(
                "{n} INSERT INTO readings (id, book_id, status, created_at, last_modified)
                     SELECT i, i, 'reading', 0, 0 FROM n"
            ),
            format!(
                "{h} INSERT INTO highlights (id, book_id, text, chapter, page, pos0, pos1, ko_datetime,
                                             source, origin, pos_kind, copy_id, reading_id,
                                             identity_hash, created_at)
                     SELECT i, (i - 1) / 10 + 1,
                            'To be a meaning which is not a meaning ' || i, 'Finale', i % 800,
                            '/body/DocFragment[' || (i % 90) || ']/p[1]/text().0',
                            '/body/DocFragment[' || (i % 90) || ']/p[1]/text().9',
                            '2024-03-0' || (i % 9 + 1) || ' 10:00:00',
                            'koreader', 'koreader', 'koreader_xpointer', (i - 1) / 10 + 1,
                            (i - 1) / 10 + 1, 'v2:' || i, 1600000000 + i
                       FROM n"
            ),
            format!(
                "{n} INSERT INTO notes (id, book_id, highlight_id, file_path, title, kind, created_at,
                                        last_modified)
                     SELECT i, i, (i - 1) * 10 + 1, 'notes/' || i || '.md', 'Note ' || i, 'note', 0, 0
                       FROM n"
            ),
            format!(
                "{n} INSERT INTO citations (note_id, highlight_id, created_at)
                     SELECT i, (i - 1) * 10 + 1, 0 FROM n"
            ),
            format!(
                "{n} INSERT INTO flashcards (book_id, highlight_id, word, created_at)
                     SELECT i, (i - 1) * 10 + 1, 'meaning', 0 FROM n"
            ),
            format!(
                "{n} INSERT INTO annotation_alternatives (highlight_id, text, set_aside_at)
                     SELECT (i - 1) * 10 + 1, 'an earlier thought ' || i, 0 FROM n"
            ),
            "UPDATE readings SET card_highlight_id = (id - 1) * 10 + 1".to_owned(),
            "UPDATE books SET removed_at = 1700000000 WHERE id % 10 = 0".to_owned(),
        ]
    }

    #[tokio::test]
    #[ignore = "measurement; run explicitly"]
    async fn events_cost_of_a_library_of_10000_items() {
        let steps = [
            (
                "seed of 10,000 items, 100,000 passages, 10,000 notes",
                seed(10_000).join(";\n"),
            ),
            (
                "every passage changed",
                "UPDATE highlights SET chapter = 'Prelude'".to_owned(),
            ),
            (
                "every item removed for good",
                "DELETE FROM books".to_owned(),
            ),
        ];
        let mut times: BTreeMap<(usize, bool), Vec<Duration>> = BTreeMap::new();
        for _ in 0..REPS {
            for told in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let s = library(dir.path(), told).await;
                for (i, (_, sql)) in steps.iter().enumerate() {
                    let started = Instant::now();
                    run(&s, &format!("BEGIN; {sql}; COMMIT;")).await;
                    times.entry((i, told)).or_default().push(started.elapsed());
                }
            }
        }
        for (i, (what, _)) in steps.iter().enumerate() {
            say(
                what,
                times.remove(&(i, true)).unwrap(),
                times.remove(&(i, false)).unwrap(),
            );
        }
    }
}

/// A tie between two items is told to both, while each stays; a value the reader set on an item
/// is told to that item.
#[tokio::test]
async fn a_tie_between_items_is_told_to_both() {
    let s = fresh().await;
    let whole = s.upsert_book(&middlemarch(), None).await.unwrap();
    let part = s
        .upsert_book(
            &Book {
                title: Some("Middlemarch, Book I: Miss Brooke".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    clear(&s).await;
    run(
        &s,
        &format!(
            "INSERT INTO item_relations (book_id, relation, other_id, position, source, created_at)
             VALUES ({part}, 'part_of', {whole}, 1, 'user', 0)"
        ),
    )
    .await;
    run(
        &s,
        &format!("UPDATE item_relations SET position = 2 WHERE book_id = {part}"),
    )
    .await;
    let changed = Some(r#"["position"]"#.to_owned());
    assert_eq!(
        rows(&s).await,
        [
            ("item_relations".into(), Some(part), "added".into(), None),
            ("item_relations".into(), Some(whole), "added".into(), None),
            (
                "item_relations".into(),
                Some(part),
                "changed".into(),
                changed.clone()
            ),
            (
                "item_relations".into(),
                Some(whole),
                "changed".into(),
                changed
            ),
        ]
    );
    clear(&s).await;
    run(&s, &format!("DELETE FROM books WHERE id = {whole}")).await;
    let told: Vec<_> = rows(&s)
        .await
        .into_iter()
        .map(|(table, id, change, _)| (table, id, change))
        .collect();
    assert_eq!(
        told,
        [
            ("books".to_owned(), Some(whole), "removed".to_owned()),
            (
                "item_relations".to_owned(),
                Some(part),
                "removed".to_owned()
            ),
        ]
    );

    clear(&s).await;
    run(
        &s,
        &format!(
            "INSERT INTO item_reader_values (book_id, field, value, set_at)
             VALUES ({part}, 'title', '\"Miss Brooke\"', 0)"
        ),
    )
    .await;
    assert_eq!(
        rows(&s).await,
        [(
            "item_reader_values".into(),
            Some(part),
            "added".into(),
            None
        )]
    );
}
