//! Applies migrations in two halves around `0005_readings.sql`, which drops the progress columns,
//! so its back-fill can be exercised against a pre-`0005` library.

use sqlx::migrate::{Migrate, Migrator};
use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection, Row};

static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

const READINGS: i64 = 5;
const REFLECTION: i64 = 7;
const NOTE_LINK_INDEX: i64 = 8;
const GOODREADS: i64 = 9;
const SORT_KEY_INDEXES: i64 = 16;
const MOMENTS: i64 = 17;

async fn migrated_below(version: i64) -> SqliteConnection {
    let mut conn = SqliteConnection::connect("sqlite::memory:")
        .await
        .expect("open in-memory db");
    conn.ensure_migrations_table()
        .await
        .expect("migrations table");
    for m in MIGRATIONS.iter().filter(|m| m.version < version) {
        conn.apply(m).await.expect("apply migration");
    }
    conn
}

async fn apply(conn: &mut SqliteConnection, version: i64) {
    for m in MIGRATIONS.iter().filter(|m| m.version == version) {
        conn.apply(m).await.expect("apply migration");
    }
}

async fn before_readings() -> SqliteConnection {
    migrated_below(READINGS).await
}

async fn apply_readings(conn: &mut SqliteConnection) {
    apply(conn, READINGS).await;
}

async fn old_book(
    conn: &mut SqliteConnection,
    title: &str,
    current_page: Option<i64>,
    finished: i64,
    date_started: Option<i64>,
    date_finished: Option<i64>,
) -> i64 {
    sqlx::query(
        "INSERT INTO books (title, current_page, finished, date_started, date_finished,
                            created_at, last_modified)
         VALUES (?, ?, ?, ?, ?, 0, 0) RETURNING id",
    )
    .bind(title)
    .bind(current_page)
    .bind(finished)
    .bind(date_started)
    .bind(date_finished)
    .fetch_one(&mut *conn)
    .await
    .expect("insert old book")
    .try_get("id")
    .unwrap()
}

/// Versions must be contiguous from one: a duplicate is not a git conflict, and a gap means an
/// unmerged branch holds a number. `sqlx::migrate!` is compile-time, so locally a new `.sql` may
/// not rebuild this binary.
#[test]
fn migration_versions_are_contiguous_from_one() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();

    assert!(
        !versions.is_empty(),
        "no migrations found — sqlx::migrate! resolved an empty directory"
    );

    let expected: Vec<i64> = (1..=versions.len() as i64).collect();
    assert_eq!(
        versions,
        expected,
        "migration versions must be contiguous 1..={}, got {versions:?}. \
         A duplicate means two branches claimed the same number; a gap means one \
         claimed a number and has not merged.",
        versions.len()
    );
}

#[tokio::test]
async fn the_backfill_round_trips_every_shape_of_progress() {
    let mut conn = before_readings().await;

    let part = old_book(&mut conn, "part read", Some(120), 0, Some(1_000), None).await;
    let done = old_book(&mut conn, "finished", Some(490), 1, Some(1), Some(2)).await;
    // A finished reading with no end date keeps `finished_at` NULL: inventing a date is worse.
    let dateless = old_book(&mut conn, "finished, undated", None, 1, None, None).await;
    let untouched = old_book(&mut conn, "never opened", None, 0, None, None).await;

    apply_readings(&mut conn).await;

    let rows = sqlx::query(
        "SELECT book_id, started_at, finished_at, status, source, current_page
         FROM readings ORDER BY book_id",
    )
    .fetch_all(&mut conn)
    .await
    .expect("select readings");

    assert_eq!(rows.len(), 3, "a book with no progress gets no reading");
    let by_book: Vec<i64> = rows.iter().map(|r| r.try_get("book_id").unwrap()).collect();
    assert_eq!(by_book, vec![part, done, dateless]);
    assert!(!by_book.contains(&untouched));

    assert_eq!(
        rows[0].try_get::<Option<i64>, _>("current_page").unwrap(),
        Some(120)
    );
    assert_eq!(
        rows[0].try_get::<Option<i64>, _>("started_at").unwrap(),
        Some(1_000)
    );
    assert_eq!(
        rows[0].try_get::<Option<i64>, _>("finished_at").unwrap(),
        None
    );
    assert_eq!(rows[0].try_get::<String, _>("status").unwrap(), "reading");
    assert_eq!(rows[0].try_get::<String, _>("source").unwrap(), "migrated");

    assert_eq!(
        rows[1].try_get::<Option<i64>, _>("current_page").unwrap(),
        Some(490)
    );
    assert_eq!(
        rows[1].try_get::<Option<i64>, _>("started_at").unwrap(),
        Some(1)
    );
    assert_eq!(
        rows[1].try_get::<Option<i64>, _>("finished_at").unwrap(),
        Some(2)
    );
    assert_eq!(rows[1].try_get::<String, _>("status").unwrap(), "finished");

    assert_eq!(rows[2].try_get::<String, _>("status").unwrap(), "finished");
    assert_eq!(
        rows[2].try_get::<Option<i64>, _>("finished_at").unwrap(),
        None
    );
}

#[tokio::test]
async fn the_progress_columns_leave_books() {
    let mut conn = before_readings().await;
    apply_readings(&mut conn).await;

    let names: Vec<String> = sqlx::query("SELECT name FROM pragma_table_info('books')")
        .fetch_all(&mut conn)
        .await
        .expect("pragma")
        .into_iter()
        .map(|r| r.try_get("name").unwrap())
        .collect();
    for gone in ["current_page", "finished", "date_started", "date_finished"] {
        assert!(!names.contains(&gone.to_string()), "books still has {gone}");
    }
}

#[tokio::test]
async fn the_one_open_reading_index_exists_after_the_backfill() {
    let mut conn = before_readings().await;
    let id = old_book(&mut conn, "part read", Some(10), 0, None, None).await;
    apply_readings(&mut conn).await;

    let err = sqlx::query(
        "INSERT INTO readings (book_id, status, source, created_at, last_modified)
         VALUES (?, 'reading', 'manual', 0, 0)",
    )
    .bind(id)
    .execute(&mut conn)
    .await
    .expect_err("a second open reading must be refused");
    assert!(
        matches!(&err, sqlx::Error::Database(db) if db.is_unique_violation()),
        "expected a unique violation, got {err}"
    );
}

/// The `final` rewrite must move the row and leave `file_path` alone, or the note's text vanishes.
#[tokio::test]
async fn old_final_notes_become_reflections_and_keep_their_files() {
    let mut conn = migrated_below(REFLECTION).await;
    for (path, title, kind) in [
        ("unsorted/a.md", "Last thoughts", "final"),
        ("unsorted/b.md", "A stray idea", "note"),
        ("unsorted/c.md", "Mid-book", "session"),
    ] {
        sqlx::query(
            "INSERT INTO notes (file_path, title, kind, created_at, last_modified)
             VALUES (?, ?, ?, 0, 0)",
        )
        .bind(path)
        .bind(title)
        .bind(kind)
        .execute(&mut conn)
        .await
        .expect("insert pre-0007 note");
    }

    apply(&mut conn, REFLECTION).await;

    let rows = sqlx::query("SELECT file_path, kind, reading_id FROM notes ORDER BY file_path")
        .fetch_all(&mut conn)
        .await
        .expect("select notes");
    assert_eq!(rows[0].try_get::<String, _>("kind").unwrap(), "reflection");
    assert_eq!(
        rows[0].try_get::<String, _>("file_path").unwrap(),
        "unsorted/a.md"
    );
    assert_eq!(
        rows[0].try_get::<Option<i64>, _>("reading_id").unwrap(),
        None
    );
    assert_eq!(rows[1].try_get::<String, _>("kind").unwrap(), "note");
    assert_eq!(rows[2].try_get::<String, _>("kind").unwrap(), "session");
}

#[tokio::test]
async fn the_rewrite_survives_a_library_full_of_final_notes() {
    let mut conn = migrated_below(REFLECTION).await;
    for i in 0..5 {
        sqlx::query(
            "INSERT INTO notes (file_path, title, kind, created_at, last_modified)
             VALUES (?, ?, 'final', 0, 0)",
        )
        .bind(format!("unsorted/{i}.md"))
        .bind(format!("Note {i}"))
        .execute(&mut conn)
        .await
        .expect("insert");
    }
    apply(&mut conn, REFLECTION).await;

    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE kind = 'reflection'")
        .fetch_one(&mut conn)
        .await
        .expect("count");
    assert_eq!(n, 5);
}

/// Asserted against raw SQL: the index must hold, and the engine's accretion path never reaches it.
#[tokio::test]
async fn a_reading_holds_one_reflection_and_one_review() {
    let mut conn = migrated_below(REFLECTION).await;
    apply(&mut conn, REFLECTION).await;

    let book: i64 = sqlx::query_scalar(
        "INSERT INTO books (title, created_at, last_modified) VALUES ('t', 0, 0) RETURNING id",
    )
    .fetch_one(&mut conn)
    .await
    .expect("book");
    let reading: i64 = sqlx::query_scalar(
        "INSERT INTO readings (book_id, status, source, created_at, last_modified)
         VALUES (?, 'reading', 'manual', 0, 0) RETURNING id",
    )
    .bind(book)
    .fetch_one(&mut conn)
    .await
    .expect("reading");

    let add = |path: &'static str, kind: &'static str| {
        sqlx::query(
            "INSERT INTO notes (reading_id, file_path, title, kind, created_at, last_modified)
             VALUES (?, ?, ?, ?, 0, 0)",
        )
        .bind(reading)
        .bind(path)
        .bind(path)
        .bind(kind)
    };

    add("a.md", "reflection")
        .execute(&mut conn)
        .await
        .expect("first reflection");
    add("b.md", "review")
        .execute(&mut conn)
        .await
        .expect("a review is a different kind, so it fits beside it");

    for (path, kind) in [("c.md", "reflection"), ("d.md", "review")] {
        let err = add(path, kind)
            .execute(&mut conn)
            .await
            .expect_err("a second one of the same kind must be refused");
        assert!(
            matches!(&err, sqlx::Error::Database(db) if db.is_unique_violation()),
            "expected a unique violation for a second {kind}, got {err}"
        );
    }

    for path in ["e.md", "f.md"] {
        add(path, "note")
            .execute(&mut conn)
            .await
            .expect("notes are unconstrained");
    }
}

async fn plan(conn: &mut SqliteConnection, sql: &str) -> String {
    sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
        .fetch_all(conn)
        .await
        .expect("query plan")
        .iter()
        .map(|r| r.try_get::<String, _>("detail").unwrap())
        .collect::<Vec<_>>()
        .join("; ")
}

/// A plain index is BINARY and SQLite ignores it for a `COLLATE NOCASE` comparison, so the
/// before plan is what makes the after plan evidence.
#[tokio::test]
async fn the_note_link_indexes_are_the_plan_the_planner_picks() {
    const BACKLINKS: &str = "SELECT from_note FROM note_links WHERE to_note = 1";
    const RESOLVE: &str = "UPDATE note_links SET to_note = 1 \
         WHERE to_note IS NULL AND target_title = 'x' COLLATE NOCASE";

    let mut conn = migrated_below(NOTE_LINK_INDEX).await;
    for sql in [BACKLINKS, RESOLVE] {
        let detail = plan(&mut conn, sql).await;
        assert!(
            detail.contains("SCAN"),
            "before 0008 this must be a scan, or the test proves nothing: {detail}"
        );
    }

    apply(&mut conn, NOTE_LINK_INDEX).await;

    for (sql, index) in [
        (BACKLINKS, "idx_note_links_to"),
        (RESOLVE, "idx_note_links_target"),
    ] {
        let detail = plan(&mut conn, sql).await;
        assert!(
            detail.contains(index),
            "expected {index} in the plan, got {detail}"
        );
    }
}

/// The `sort_author` clause is absent: the column does not exist below this migration, so a
/// "before" for it would be a syntax error rather than a scan.
#[tokio::test]
async fn the_sort_key_indexes_are_a_change_of_plan() {
    const BY_RECENCY: &str =
        "SELECT id FROM books ORDER BY books.last_modified DESC, books.id DESC LIMIT 20";
    const BY_TITLE: &str = "SELECT id FROM books \
         ORDER BY COALESCE(books.sort_title, books.title) COLLATE NOCASE ASC, books.id ASC \
         LIMIT 20";
    const BY_YEAR: &str =
        "SELECT id FROM books ORDER BY books.publish_year DESC NULLS LAST, books.id DESC LIMIT 20";

    let mut conn = migrated_below(SORT_KEY_INDEXES).await;
    for sql in [BY_RECENCY, BY_TITLE, BY_YEAR] {
        let detail = plan(&mut conn, sql).await;
        assert!(
            detail.contains("USE TEMP B-TREE FOR ORDER BY"),
            "before 0016 every sort key sorted the whole table, or this test \
             proves nothing: {detail}"
        );
    }

    apply(&mut conn, SORT_KEY_INDEXES).await;

    for (sql, index) in [
        (BY_RECENCY, "idx_books_last_modified"),
        (BY_TITLE, "idx_books_sort_title"),
        (BY_YEAR, "idx_books_publish_year"),
    ] {
        let detail = plan(&mut conn, sql).await;
        assert!(
            detail.contains(index),
            "expected {index} in the plan, got {detail}"
        );
        assert!(
            !detail.contains("USE TEMP B-TREE FOR ORDER BY"),
            "{index} was scanned and the rows were sorted anyway: {detail}"
        );
    }
}

/// The index collation and `COALESCE` expression matter: near misses exist but are never used.
#[tokio::test]
async fn a_sort_title_index_that_nearly_matches_is_not_used() {
    let mut conn = migrated_below(SORT_KEY_INDEXES).await;
    apply(&mut conn, SORT_KEY_INDEXES).await;

    for near_miss in [
        "SELECT id FROM books ORDER BY COALESCE(books.sort_title, books.title) ASC, books.id ASC",
        "SELECT id FROM books ORDER BY books.sort_title COLLATE NOCASE ASC, books.id ASC",
    ] {
        let detail = plan(&mut conn, near_miss).await;
        assert!(
            !detail.contains("idx_books_sort_title"),
            "a clause that differs from the index must not reach it, or the \
             index's declaration is not what makes the real one work: {detail}"
        );
    }
}

/// `is_default` back-fills to whichever scale the old ordering picked, not to `default` by name,
/// so seeding `goodreads` must not displace a user's own scale.
#[tokio::test]
async fn the_default_scale_survives_seeding_goodreads() {
    let mut conn = migrated_below(GOODREADS).await;
    sqlx::query(
        "INSERT INTO rating_scales (name, min, max, step, created_at)
         VALUES ('mine', 0.0, 10.0, 1.0, strftime('%s','now') + 10)",
    )
    .execute(&mut conn)
    .await
    .expect("insert scale");

    apply(&mut conn, GOODREADS).await;

    let default: String = sqlx::query_scalar("SELECT name FROM rating_scales WHERE is_default = 1")
        .fetch_one(&mut conn)
        .await
        .expect("exactly one default");
    assert_eq!(default, "mine");

    let goodreads: i64 =
        sqlx::query_scalar("SELECT is_default FROM rating_scales WHERE name = 'goodreads'")
            .fetch_one(&mut conn)
            .await
            .expect("0009 seeds it");
    assert_eq!(goodreads, 0, "the newest scale is not the default any more");

    let mapped: Vec<(f64, i64)> = sqlx::query_as(
        "SELECT value, goodreads FROM rating_map
          WHERE scale_id = (SELECT id FROM rating_scales WHERE name = 'goodreads')
          ORDER BY value",
    )
    .fetch_all(&mut conn)
    .await
    .expect("map");
    assert_eq!(mapped.len(), 6);
    assert!(mapped.iter().all(|(v, g)| *v as i64 == *g));
}

#[tokio::test]
async fn a_second_default_scale_is_refused() {
    let mut conn = migrated_below(GOODREADS).await;
    apply(&mut conn, GOODREADS).await;

    let err = sqlx::query("UPDATE rating_scales SET is_default = 1 WHERE name = 'goodreads'")
        .execute(&mut conn)
        .await
        .expect_err("two defaults must be refused");
    assert!(
        matches!(&err, sqlx::Error::Database(db) if db.is_unique_violation()),
        "expected a unique violation, got {err}"
    );
}

/// The moments epoch is a singleton the migration itself writes; a missing or second row has no
/// answer to "news or history".
#[tokio::test]
async fn the_moments_epoch_is_one_row_and_the_migration_wrote_it() {
    let mut conn = migrated_below(MOMENTS).await;
    apply(&mut conn, MOMENTS).await;

    let began: i64 = sqlx::query_scalar("SELECT began_at FROM moment_epoch")
        .fetch_one(&mut conn)
        .await
        .expect("the migration writes its own epoch");
    assert!(
        began > 1_700_000_000,
        "the epoch is the instant the schema learned about moments, not zero: {began}"
    );

    let err = sqlx::query("INSERT INTO moment_epoch (id, began_at) VALUES (2, 0)")
        .execute(&mut conn)
        .await
        .expect_err("a second epoch must be refused");
    assert!(
        matches!(&err, sqlx::Error::Database(db) if db.message().contains("CHECK")),
        "expected the CHECK to refuse it, got {err}"
    );
}

mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn every_pre_migration_book_round_trips(
            page in proptest::option::of(0i64..2000),
            finished in 0i64..2,
            started in proptest::option::of(0i64..2_000_000_000),
            ended in proptest::option::of(0i64..2_000_000_000),
        ) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all().build().unwrap();
            rt.block_on(async {
                let mut conn = before_readings().await;
                let id = old_book(&mut conn, "t", page, finished, started, ended).await;
                apply_readings(&mut conn).await;

                let rows = sqlx::query(
                    "SELECT started_at, finished_at, status, current_page
                     FROM readings WHERE book_id = ?")
                    .bind(id)
                    .fetch_all(&mut conn)
                    .await
                    .expect("select");

                let has_progress = page.is_some() || finished == 1
                    || started.is_some() || ended.is_some();
                if !has_progress {
                    prop_assert!(rows.is_empty(), "nothing to record, nothing recorded");
                    return Ok(());
                }
                prop_assert_eq!(rows.len(), 1, "exactly one reading per book");
                prop_assert_eq!(rows[0].try_get::<Option<i64>, _>("current_page").unwrap(), page);
                prop_assert_eq!(rows[0].try_get::<Option<i64>, _>("started_at").unwrap(), started);
                prop_assert_eq!(rows[0].try_get::<Option<i64>, _>("finished_at").unwrap(), ended);
                prop_assert_eq!(
                    rows[0].try_get::<String, _>("status").unwrap(),
                    if finished == 1 { "finished" } else { "reading" }
                );
                Ok(())
            })?;
        }
    }
}

const NOTE_PARTS: i64 = 23;

#[tokio::test]
async fn note_parts_back_fill_and_the_list_order_is_indexed() {
    let mut conn = migrated_below(NOTE_PARTS).await;
    sqlx::query(
        "INSERT INTO notes (file_path, title, kind, created_at, last_modified)
         VALUES ('a.md', 'A', 'note', 1000, 5000), ('b.md', 'B', 'note', 2000, 2000)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    apply(&mut conn, NOTE_PARTS).await;

    let rows: Vec<(i64, i64, i64)> =
        sqlx::query_as("SELECT created_at, parts, latest_part_at FROM notes ORDER BY id")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![(1000, 1, 1000), (2000, 1, 2000)],
        "created_at, never last_modified"
    );

    let plan: Vec<String> = sqlx::query(
        "EXPLAIN QUERY PLAN SELECT id FROM notes ORDER BY latest_part_at DESC, id DESC LIMIT 20",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap()
    .iter()
    .map(|r| r.try_get::<String, _>("detail").unwrap())
    .collect();
    let plan = plan.join(" | ");
    assert!(plan.contains("idx_notes_latest_part"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
}

const PUT_DOWN_AT: i64 = 25;

/// A reading abandoned before `0025` keeps `put_down_at` NULL rather than borrowing
/// `last_modified`, which is only an upper bound.
#[tokio::test]
async fn put_down_at_is_not_back_filled_and_settings_start_empty() {
    let mut conn = migrated_below(PUT_DOWN_AT).await;
    sqlx::query("INSERT INTO books (title, created_at, last_modified) VALUES ('B', 1, 1)")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO readings (book_id, started_at, status, created_at, last_modified)
         VALUES (1, 100, 'abandoned', 100, 9000)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    apply(&mut conn, PUT_DOWN_AT).await;
    let put_down: Option<i64> = sqlx::query_scalar("SELECT put_down_at FROM readings")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(put_down, None);
    let settings: i64 = sqlx::query_scalar("SELECT count(*) FROM settings")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(settings, 0);
}

const QUARTER_RATINGS: i64 = 26;

/// `0026` only adds: old half-star ratings and hand-made mappings survive, and the map column is
/// REAL for every row.
#[tokio::test]
async fn quarter_ratings_keep_every_rating_and_every_hand_made_mapping() {
    let mut conn = migrated_below(QUARTER_RATINGS).await;
    let step: f64 = sqlx::query_scalar("SELECT step FROM rating_scales WHERE name = 'default'")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        step, 0.5,
        "the old grid, so the migration has something to do"
    );

    sqlx::query(
        "INSERT INTO notes (file_path, title, kind, created_at, last_modified)
         VALUES ('r.md', 'Review', 'review', 1, 1)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO review_ratings (note_id, scale_id, value)
         SELECT 1, id, 4.5 FROM rating_scales WHERE name = 'default'",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO rating_map (scale_id, value, goodreads)
         SELECT id, 4.5, 5 FROM rating_scales WHERE name = 'default'",
    )
    .execute(&mut conn)
    .await
    .unwrap();

    apply(&mut conn, QUARTER_RATINGS).await;

    let scales: Vec<(String, f64, f64, f64)> =
        sqlx::query_as("SELECT name, min, max, step FROM rating_scales ORDER BY id")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    assert_eq!(
        scales,
        vec![
            ("default".to_string(), 0.0, 5.0, 0.25),
            ("goodreads".to_string(), 0.0, 5.0, 0.25),
        ]
    );

    for name in ["default", "goodreads"] {
        let map: Vec<(f64, f64, String)> = sqlx::query_as(
            "SELECT value, goodreads, typeof(goodreads) FROM rating_map
              WHERE scale_id = (SELECT id FROM rating_scales WHERE name = ?)
              ORDER BY value",
        )
        .bind(name)
        .fetch_all(&mut conn)
        .await
        .unwrap();
        assert_eq!(map.len(), 21, "every quarter from 0 to 5 on {name}");
        for (i, (value, goodreads, ty)) in map.iter().enumerate() {
            assert_eq!(*value, i as f64 * 0.25);
            assert_eq!(ty, "real", "{name} {value}");
            if name == "default" && *value == 4.5 {
                assert_eq!(*goodreads, 5.0, "the hand-made mapping is kept");
            } else {
                assert_eq!(goodreads, value, "{name} maps one-to-one");
            }
        }
    }

    let kept: f64 = sqlx::query_scalar("SELECT value FROM review_ratings WHERE note_id = 1")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(kept, 4.5);

    let err = sqlx::query(
        "INSERT INTO rating_map (scale_id, value, goodreads)
         SELECT id, 9.0, 6.0 FROM rating_scales WHERE name = 'default'",
    )
    .execute(&mut conn)
    .await;
    assert!(err.is_err());
}

/// `0026` moves only the seeded range; a redefined scale keeps its step and gets no identity rows.
#[tokio::test]
async fn quarter_ratings_leave_a_redefined_scale_alone() {
    let mut conn = migrated_below(QUARTER_RATINGS).await;
    sqlx::query("UPDATE rating_scales SET max = 10.0, step = 1.0 WHERE name = 'default'")
        .execute(&mut conn)
        .await
        .unwrap();
    apply(&mut conn, QUARTER_RATINGS).await;

    let (max, step): (f64, f64) =
        sqlx::query_as("SELECT max, step FROM rating_scales WHERE name = 'default'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!((max, step), (10.0, 1.0));
    let mapped: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM rating_map
          WHERE scale_id = (SELECT id FROM rating_scales WHERE name = 'default')",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(mapped, 6, "the seeded whole stars, and nothing added");
}

const COPIES: i64 = 27;

async fn plain_book(conn: &mut SqliteConnection, title: &str) -> i64 {
    sqlx::query(
        "INSERT INTO books (title, created_at, last_modified) VALUES (?, 0, 0) RETURNING id",
    )
    .bind(title)
    .fetch_one(&mut *conn)
    .await
    .unwrap()
    .try_get("id")
    .unwrap()
}

/// A candidate last tried before waits were kept has none, and is asked about at once, as it
/// was before.
#[tokio::test]
async fn a_candidate_tried_before_waits_were_kept_is_asked_about_at_once() {
    let waits = MIGRATIONS
        .iter()
        .find(|m| m.description == "item candidate waits")
        .expect("the migration that keeps waits")
        .version;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.path().join("app.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    conn.ensure_migrations_table().await.unwrap();
    for m in MIGRATIONS.iter().filter(|m| m.version < waits) {
        conn.apply(m).await.expect("apply migration");
    }
    let book = plain_book(&mut conn, "Middlemarch").await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    sqlx::query(
        "INSERT INTO item_candidates (book_id, scheme, value, found_in, titles, tried_at)
         VALUES (?, 'doi', '10.5555/own.1', 'info', '[\"Middlemarch\"]', ?)",
    )
    .bind(book)
    .bind(i64::try_from(now).unwrap())
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();

    let storage = bookmole::Storage::connect(&url).await.unwrap();
    assert_eq!(
        storage
            .item_candidate_wait(book, "doi", "10.5555/own.1")
            .await
            .unwrap(),
        None
    );
    let pending = storage.pending_items(16).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].book_id, book);
    assert_eq!(pending[0].candidates[0].value, "10.5555/own.1");
}

/// What the reader said before the reader's layer, written over the providers' values, is
/// back-filled into it: a detail's value or clearing, and a kind said or cleared, dated when the
/// reader acted, in milliseconds. A book shows them; given back, a detail shows the next value a
/// provider gives, the reader's old value passed over.
#[tokio::test]
async fn the_readers_layer_back_fills_what_the_reader_said() {
    let layer = MIGRATIONS
        .iter()
        .find(|m| m.description == "item reader values")
        .expect("the migration that adds the reader's layer")
        .version;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.path().join("app.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    conn.ensure_migrations_table().await.unwrap();
    for m in MIGRATIONS.iter().filter(|m| m.version < layer) {
        conn.apply(m).await.expect("apply migration");
    }
    let said = plain_book(&mut conn, "Middlemarch").await;
    let cleared = plain_book(&mut conn, "Romola").await;
    let providers = plain_book(&mut conn, "Daniel Deronda").await;
    for (book, field, value, source, at) in [
        (said, "volume", "2", "user", 1000),
        (said, "page", "98-118", "crossref", 1000),
        (said, "issue", "", "user", 1500),
        (providers, "volume", "7", "crossref", 1000),
    ] {
        sqlx::query(
            "INSERT INTO item_fields (book_id, field, value, source, fetched_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(book)
        .bind(field)
        .bind(value)
        .bind(source)
        .bind(at)
        .execute(&mut conn)
        .await
        .unwrap();
    }
    for (book, kind, source, at) in [
        (said, Some("essay"), "user", 1200),
        (cleared, None, "user", 1300),
        (providers, Some("book"), "epub", 1400),
    ] {
        sqlx::query("UPDATE books SET kind = ? WHERE id = ?")
            .bind(kind)
            .bind(book)
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO field_provenance (book_id, field, source, fetched_at)
             VALUES (?, 'kind', ?, ?)",
        )
        .bind(book)
        .bind(source)
        .bind(at)
        .execute(&mut conn)
        .await
        .unwrap();
    }
    apply(&mut conn, layer).await;
    let rows: Vec<(i64, String, Option<String>, i64)> = sqlx::query_as(
        "SELECT book_id, field, value, set_at FROM item_reader_values ORDER BY book_id, field",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (said, "issue".into(), Some(String::new()), 1_500_000),
            (said, "kind".into(), Some("essay".into()), 1_200_000),
            (said, "volume".into(), Some("2".into()), 1_000_000),
            (cleared, "kind".into(), Some(String::new()), 1_300_000),
        ]
    );
    conn.close().await.unwrap();

    let storage = bookmole::Storage::connect(&url).await.unwrap();
    let details = |fields: Vec<bookmole::storage::ItemField>| -> Vec<String> {
        fields
            .into_iter()
            .map(|f| format!("{}={} {}", f.field, f.value, f.source))
            .collect()
    };
    assert_eq!(
        details(storage.item_fields(said).await.unwrap()),
        ["page=98-118 crossref", "volume=2 user"]
    );
    let kinds = async |id| {
        let book = storage.get_book(id).await.unwrap().unwrap();
        (book.shown_kind().map(str::to_string), book.kind)
    };
    assert_eq!(kinds(said).await, (Some("essay".into()), None));
    assert_eq!(kinds(cleared).await, (None, None));
    assert_eq!(
        kinds(providers).await,
        (Some("book".into()), Some("book".into()))
    );

    assert!(storage.reset_item_field(said, "volume").await.unwrap());
    assert_eq!(storage.item_field(said, "volume").await.unwrap(), None);
    storage
        .set_item_field(said, "volume", "3", bookmole::Source::Crossref)
        .await
        .unwrap();
    assert_eq!(
        details(storage.item_fields(said).await.unwrap()),
        ["page=98-118 crossref", "volume=3 crossref"]
    );
}

type CopyShape = (Option<String>, String, String, Vec<String>);

async fn copy_shape(conn: &mut SqliteConnection, book_id: i64) -> CopyShape {
    let copies = sqlx::query(
        "SELECT id, form, tenure, have_now, learned_from FROM copies WHERE book_id = ?",
    )
    .bind(book_id)
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    assert_eq!(
        copies.len(),
        1,
        "book {book_id}: exactly one back-filled copy"
    );
    let c = &copies[0];
    let have_now: Option<i64> = c.try_get("have_now").unwrap();
    assert_eq!(
        have_now, None,
        "the migration says nothing the user must say"
    );
    let places: Vec<String> = sqlx::query_scalar(
        "SELECT kind || ':' || ref FROM copy_places WHERE copy_id = ? ORDER BY kind, ref",
    )
    .bind(c.try_get::<i64, _>("id").unwrap())
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    (
        c.try_get("form").unwrap(),
        c.try_get("tenure").unwrap(),
        c.try_get("learned_from").unwrap(),
        places,
    )
}

#[tokio::test]
async fn copies_back_fill_puts_every_book_in_the_library() {
    let mut conn = migrated_below(COPIES).await;
    let calibre = plain_book(&mut conn, "Calibre only").await;
    let reader = plain_book(&mut conn, "Reader only").await;
    let stored = plain_book(&mut conn, "Stored only").await;
    let all_three = plain_book(&mut conn, "All three").await;
    let none = plain_book(&mut conn, "No evidence").await;

    for (book_id, uuid) in [
        (calibre, "uuid-c"),
        (all_three, "uuid-a"),
        (all_three, "uuid-b"),
    ] {
        sqlx::query(
            "INSERT INTO external_ids (source, external_id, book_id, created_at)
             VALUES ('calibre', ?, ?, 7)",
        )
        .bind(uuid)
        .bind(book_id)
        .execute(&mut conn)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO external_ids (source, external_id, book_id, created_at)
         VALUES ('goodreads', '99', ?, 7)",
    )
    .bind(none)
    .execute(&mut conn)
    .await
    .unwrap();
    for (book_id, md5) in [(reader, "md5-r"), (all_three, "md5-a")] {
        sqlx::query(
            "INSERT INTO device_books (partial_md5, book_id, linked_by, first_seen, last_seen)
             VALUES (?, ?, 'auto', 1, 9)",
        )
        .bind(md5)
        .bind(book_id)
        .execute(&mut conn)
        .await
        .unwrap();
    }
    for (book_id, sha) in [(stored, "sha-s"), (all_three, "sha-a")] {
        sqlx::query(
            "INSERT INTO book_files (sha256, book_id, format, size, added_at)
             VALUES (?, ?, 'epub', 1, 3)",
        )
        .bind(sha)
        .bind(book_id)
        .execute(&mut conn)
        .await
        .unwrap();
    }

    apply(&mut conn, COPIES).await;

    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let file = Some("file".to_string());
    assert_eq!(
        copy_shape(&mut conn, calibre).await,
        (
            file.clone(),
            "own".into(),
            "calibre".into(),
            s(&["calibre:uuid-c"])
        )
    );
    assert_eq!(
        copy_shape(&mut conn, reader).await,
        (
            file.clone(),
            "own".into(),
            "koreader".into(),
            s(&["reader:md5-r"])
        )
    );
    assert_eq!(
        copy_shape(&mut conn, stored).await,
        (
            file.clone(),
            "own".into(),
            "file_import".into(),
            s(&["store:sha-s"])
        )
    );
    assert_eq!(
        copy_shape(&mut conn, all_three).await,
        (
            file,
            "own".into(),
            "calibre".into(),
            s(&[
                "calibre:uuid-a",
                "calibre:uuid-b",
                "reader:md5-a",
                "store:sha-a"
            ])
        )
    );
    assert_eq!(
        copy_shape(&mut conn, none).await,
        (None, "unrecorded".into(), "migration".into(), s(&[]))
    );

    let dup =
        sqlx::query("INSERT INTO copy_places (copy_id, kind, ref) VALUES (1, 'calibre', 'uuid-c')")
            .execute(&mut conn)
            .await;
    assert!(dup.is_err());

    // The library's rule reads columns later versions add.
    for m in MIGRATIONS.iter().filter(|m| m.version > COPIES) {
        conn.apply(m).await.expect("apply migration");
    }
    let sql = format!(
        "SELECT count(*) FROM books b WHERE {}",
        bookmole::storage::in_library_sql("b.id")
    );
    let n: i64 = sqlx::query_scalar(&sql).fetch_one(&mut conn).await.unwrap();
    assert_eq!(n, 5, "every book is in the library after the back-fill");
}

const HIGHLIGHT_ORIGIN: i64 = 30;

async fn old_highlight(
    conn: &mut SqliteConnection,
    book_id: i64,
    text: &str,
    pos0: Option<&str>,
    note: Option<&str>,
    source: &str,
) -> i64 {
    sqlx::query(
        "INSERT INTO highlights (book_id, text, pos0, ko_note, last_seen_ko_note, source,
                                 identity_hash, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, 0) RETURNING id",
    )
    .bind(book_id)
    .bind(text)
    .bind(pos0)
    .bind(note)
    .bind(note)
    .bind(source)
    .bind(format!("{book_id}-{text}"))
    .fetch_one(&mut *conn)
    .await
    .unwrap()
    .try_get("id")
    .unwrap()
}

async fn reader_copy_of(conn: &mut SqliteConnection, book_id: i64, md5: &str) -> i64 {
    let id: i64 = sqlx::query(
        "INSERT INTO copies (book_id, form, tenure, learned_from, created_at, updated_at)
         VALUES (?, 'file', 'own', 'koreader', 0, 0) RETURNING id",
    )
    .bind(book_id)
    .fetch_one(&mut *conn)
    .await
    .unwrap()
    .try_get("id")
    .unwrap();
    sqlx::query("INSERT INTO copy_places (copy_id, kind, ref) VALUES (?, 'reader', ?)")
        .bind(id)
        .bind(md5)
        .execute(&mut *conn)
        .await
        .unwrap();
    id
}

type OriginRow = (
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn origin_row(conn: &mut SqliteConnection, id: i64) -> OriginRow {
    sqlx::query_as(
        "SELECT origin, copy_id, origin_note, last_seen_origin_note, pos_kind
           FROM highlights WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await
    .unwrap()
}

async fn fts_hits(conn: &mut SqliteConnection, word: &str) -> Vec<i64> {
    sqlx::query_scalar("SELECT rowid FROM highlights_fts WHERE highlights_fts MATCH ?")
        .bind(word)
        .fetch_all(&mut *conn)
        .await
        .unwrap()
}

#[tokio::test]
async fn highlight_origin_back_fills_origin_copy_note_and_position() {
    let mut conn = migrated_below(HIGHLIGHT_ORIGIN).await;
    let one = plain_book(&mut conn, "One reader copy").await;
    let none = plain_book(&mut conn, "No copy").await;
    let two = plain_book(&mut conn, "Two reader copies").await;
    let copy = reader_copy_of(&mut conn, one, "md5-one").await;
    reader_copy_of(&mut conn, two, "md5-two-a").await;
    reader_copy_of(&mut conn, two, "md5-two-b").await;

    let note = Some("zebra marginalia");
    let ko = old_highlight(&mut conn, one, "a", Some("/body/p[1]"), note, "koreader").await;
    let typed = old_highlight(&mut conn, one, "b", None, None, "user").await;
    let no_pos = old_highlight(&mut conn, one, "c", None, None, "koreader").await;
    let orphan = old_highlight(&mut conn, none, "d", Some("/body/p[2]"), None, "koreader").await;
    let ambiguous = old_highlight(&mut conn, two, "e", Some("/body/p[3]"), None, "koreader").await;

    apply(&mut conn, HIGHLIGHT_ORIGIN).await;

    assert_eq!(
        origin_row(&mut conn, ko).await,
        (
            "koreader".into(),
            Some(copy),
            Some("zebra marginalia".into()),
            Some("zebra marginalia".into()),
            Some("koreader_xpointer".into())
        )
    );
    assert_eq!(
        origin_row(&mut conn, typed).await,
        ("user".into(), None, None, None, None)
    );
    assert_eq!(origin_row(&mut conn, no_pos).await.4, None);
    assert_eq!(origin_row(&mut conn, orphan).await.1, None);
    assert_eq!(origin_row(&mut conn, ambiguous).await.1, None);

    assert_eq!(fts_hits(&mut conn, "zebra").await, vec![ko]);
    sqlx::query("UPDATE highlights SET origin_note = 'giraffe' WHERE id = ?")
        .bind(ko)
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(fts_hits(&mut conn, "zebra").await.is_empty());
    assert_eq!(fts_hits(&mut conn, "giraffe").await, vec![ko]);

    sqlx::query("DELETE FROM copies WHERE id = ?")
        .bind(copy)
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(origin_row(&mut conn, ko).await.1, None);
}

const SEARCH_CACHE: i64 = 32;

async fn index_hits(conn: &mut SqliteConnection, word: &str) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT rowid FROM provider_record_index WHERE provider_record_index MATCH ? ORDER BY rowid",
    )
    .bind(format!("\"{word}\""))
    .fetch_all(&mut *conn)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_search_cache_arrives_empty_and_its_index_follows_its_table() {
    let mut conn = migrated_below(SEARCH_CACHE).await;
    let book = plain_book(&mut conn, "Dune").await;
    apply(&mut conn, SEARCH_CACHE).await;

    for table in ["provider_records", "search_cache", "provider_settings"] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(n, 0, "{table} is seeded");
    }
    let title: String = sqlx::query_scalar("SELECT title FROM books WHERE id = ?")
        .bind(book)
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(title, "Dune");

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO provider_records
             (provider, key, kind, form, title, authors, body, fetched_at, expires_at)
         VALUES ('openlibrary', '/works/OL1W', 'work', 'doc', 'The Dispossessed',
                 'Ursula K. Le Guin', '{}', 0, 1) RETURNING id",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(index_hits(&mut conn, "possess").await, vec![id], "infix");
    assert_eq!(index_hits(&mut conn, "guin").await, vec![id], "authors");
    sqlx::query(
        "INSERT INTO provider_records
             (provider, key, kind, form, title, authors, body, fetched_at, expires_at)
         VALUES ('openlibrary', '/works/OL1W', 'work', 'doc', 'Café Society', NULL, '{}', 0, 1)
         ON CONFLICT (provider, key) DO UPDATE SET title = excluded.title,
             authors = excluded.authors",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    assert!(index_hits(&mut conn, "possess").await.is_empty());
    assert_eq!(
        index_hits(&mut conn, "cafe").await,
        vec![id],
        "diacritics removed"
    );
    sqlx::query("DELETE FROM provider_records")
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(index_hits(&mut conn, "cafe").await.is_empty());

    for bad in [
        "INSERT INTO provider_records (provider, key, kind, form, body, fetched_at, expires_at)
         VALUES ('openlibrary', 'k', 'author', 'doc', '{}', 0, 1)",
        "INSERT INTO provider_settings VALUES ('openlibrary', 2, 0)",
    ] {
        assert!(sqlx::query(bad).execute(&mut conn).await.is_err(), "{bad}");
    }
    sqlx::query("INSERT INTO provider_settings VALUES ('inventaire', 1, 0)")
        .execute(&mut conn)
        .await
        .unwrap();
    let provenance: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'field_provenance'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(
        !provenance.to_uppercase().contains("CHECK"),
        "field_provenance.source grew a CHECK; 0032's note that no widening was needed is stale"
    );
}

const BOOKS_SEARCH_INDEX: i64 = 33;

async fn book_hits(conn: &mut SqliteConnection, text: &str) -> Vec<i64> {
    sqlx::query_scalar("SELECT rowid FROM books_search WHERE books_search MATCH ? ORDER BY rowid")
        .bind(format!("\"{text}\""))
        .fetch_all(&mut *conn)
        .await
        .unwrap()
}

async fn books_index_is_true(conn: &mut SqliteConnection) {
    sqlx::query("INSERT INTO books_search (books_search, rank) VALUES ('integrity-check', 1)")
        .execute(&mut *conn)
        .await
        .expect("books_search agrees with books");
}

#[tokio::test]
async fn the_books_index_back_fills_and_follows_its_table() {
    let mut conn = migrated_below(BOOKS_SEARCH_INDEX).await;
    let old = plain_book(&mut conn, "The Dispossessed").await;
    sqlx::query(
        "UPDATE books SET authors = '[\"Ursula K. Le Guin\"]', series = 'Hainish Cycle',
                          isbn_13 = '9780060512750' WHERE id = ?",
    )
    .bind(old)
    .execute(&mut conn)
    .await
    .unwrap();
    apply(&mut conn, BOOKS_SEARCH_INDEX).await;
    books_index_is_true(&mut conn).await;

    assert_eq!(
        book_hits(&mut conn, "possess").await,
        vec![old],
        "back-filled, infix"
    );
    assert_eq!(book_hits(&mut conn, "guin").await, vec![old], "authors");
    assert_eq!(book_hits(&mut conn, "hainish").await, vec![old], "series");
    assert_eq!(
        book_hits(&mut conn, "9780060512750").await,
        vec![old],
        "isbn"
    );

    let new = plain_book(&mut conn, "Brontë Country").await;
    assert_eq!(
        book_hits(&mut conn, "bronte").await,
        vec![new],
        "diacritics removed"
    );
    sqlx::query("UPDATE books SET title = 'Anarres' WHERE id = ?")
        .bind(old)
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(book_hits(&mut conn, "possess").await.is_empty());
    assert_eq!(book_hits(&mut conn, "anarres").await, vec![old]);
    sqlx::query("UPDATE books SET last_modified = 99, sort_title = 'x' WHERE id = ?")
        .bind(old)
        .execute(&mut conn)
        .await
        .unwrap();
    books_index_is_true(&mut conn).await;
    sqlx::query("DELETE FROM books WHERE id = ?")
        .bind(new)
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(book_hits(&mut conn, "bronte").await.is_empty());
    books_index_is_true(&mut conn).await;
}

const NOTE_BODIES: i64 = 34;

#[tokio::test]
async fn note_bodies_back_fill_from_the_index_and_only_for_indexed_notes() {
    let mut conn = migrated_below(NOTE_BODIES).await;
    sqlx::query(
        "INSERT INTO notes (id, file_path, title, kind, created_at, last_modified)
         VALUES (1, 'a.md', 'A', 'note', 1, 1), (2, 'b.md', 'B', 'note', 1, 1),
                (3, 'c.md', 'C', 'note', 1, 1)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes_fts (rowid, title, body) VALUES
             (1, 'A', 'Dorothea''s dignity under pressure.'),
             (2, 'B', NULL),
             (99, 'Orphan', 'an index row with no note')",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    apply(&mut conn, NOTE_BODIES).await;

    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT note_id, body FROM note_bodies ORDER BY note_id")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![(1, "Dorothea's dignity under pressure.".to_string())],
        "only a note with an indexed body gets a row; no guessed empty body, no orphan"
    );

    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM notes WHERE id = 1")
        .execute(&mut conn)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM note_bodies")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(left, 0, "a body row goes with its note");
}

const LIST_POSITIONS: i64 = 35;

/// The list queries that used the unique index use the plain one, and a duplicate is accepted.
/// The order is the one lists are read in: by position, then by what every device holds alike
/// of the entry and its book.
#[tokio::test]
async fn list_positions_keep_their_index_and_stop_refusing_duplicates() {
    const ORDER: &str = "SELECT e.book_id FROM book_list_entries e \
         JOIN books ON books.id = e.book_id WHERE e.list_id = 1 \
         ORDER BY e.position, e.added_at, books.created_at, books.title, books.authors, e.book_id";
    const FACES: &str = "SELECT books.id FROM books \
         JOIN book_list_entries e ON e.book_id = books.id WHERE e.list_id = 1 \
         ORDER BY e.position, e.added_at, books.created_at, books.title, books.authors, e.book_id \
         LIMIT 4";
    const NEXT: &str = "SELECT count(*) FROM book_list_entries WHERE list_id = 1";

    let mut conn = migrated_below(LIST_POSITIONS).await;
    let mut before = Vec::new();
    for sql in [ORDER, FACES, NEXT] {
        let detail = plan(&mut conn, sql).await;
        assert!(
            detail.contains("idx_book_list_entries_pos"),
            "before 0035 the unique index serves this, or the test proves nothing: {detail}"
        );
        before.push(detail);
    }

    apply(&mut conn, LIST_POSITIONS).await;

    // A whole list is read by the index and only entries tied on `position` are sorted. The
    // first few faces are read by the primary key and the list sorted whole: a list is short.
    let after = [
        "SEARCH e USING INDEX idx_book_list_entries_pos (list_id=?); \
         SEARCH books USING INTEGER PRIMARY KEY (rowid=?); \
         USE TEMP B-TREE FOR LAST 5 TERMS OF ORDER BY",
        "SEARCH e USING INDEX sqlite_autoindex_book_list_entries_1 (list_id=?); \
         SEARCH books USING INTEGER PRIMARY KEY (rowid=?); \
         USE TEMP B-TREE FOR ORDER BY",
        "SEARCH book_list_entries USING COVERING INDEX idx_book_list_entries_pos (list_id=?)",
    ];
    for ((sql, was), expected) in [ORDER, FACES, NEXT].into_iter().zip(before).zip(after) {
        let detail = plan(&mut conn, sql).await;
        assert_eq!(detail, expected, "(was {was})");
    }

    let a = plain_book(&mut conn, "Middlemarch").await;
    let b = plain_book(&mut conn, "Silas Marner").await;
    sqlx::query("INSERT INTO book_lists (id, name, created_at, updated_at) VALUES (1, 'L', 0, 0)")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO book_list_entries (list_id, book_id, position, added_at)
         VALUES (1, ?, 0, 0), (1, ?, 0, 0)",
    )
    .bind(a)
    .bind(b)
    .execute(&mut conn)
    .await
    .expect("two entries at one position are allowed");
}

const ANNOTATION_ALTERNATIVES: i64 = 36;

#[tokio::test]
async fn annotation_alternatives_hold_each_text_once_and_go_with_their_highlight() {
    let mut conn = migrated_below(ANNOTATION_ALTERNATIVES).await;
    let book = plain_book(&mut conn, "Middlemarch").await;
    apply(&mut conn, ANNOTATION_ALTERNATIVES).await;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut conn)
        .await
        .unwrap();
    let highlight: i64 = sqlx::query_scalar(
        "INSERT INTO highlights (book_id, text, identity_hash, created_at)
         VALUES (?, 'a passage', 'h', 0) RETURNING id",
    )
    .bind(book)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    let empty: i64 = sqlx::query_scalar("SELECT count(*) FROM annotation_alternatives")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(empty, 0, "nothing is back-filled");

    let put = "INSERT INTO annotation_alternatives (highlight_id, text, set_aside_at)
               VALUES (?, 'what I first thought', 0)";
    sqlx::query(put)
        .bind(highlight)
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(
        sqlx::query(put)
            .bind(highlight)
            .execute(&mut conn)
            .await
            .is_err(),
        "the same text twice is refused"
    );

    sqlx::query("DELETE FROM highlights WHERE id = ?")
        .bind(highlight)
        .execute(&mut conn)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM annotation_alternatives")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

const PROVIDER_ID_INDEXES: i64 = 37;

/// The books alike to a few by a provider id are found by a lookup once the indexes exist, and by
/// reading every book before.
#[tokio::test]
async fn the_provider_id_indexes_are_the_plan_the_planner_picks() {
    let mut conn = migrated_below(PROVIDER_ID_INDEXES).await;
    let sql = "SELECT b.id FROM books n JOIN books b ON b.openlibrary_key = n.openlibrary_key
                WHERE n.id = 1
               UNION
               SELECT b.id FROM books n JOIN books b ON b.googlebooks_id = n.googlebooks_id
                WHERE n.id = 1";
    let before = plan(&mut conn, sql).await;
    assert!(before.contains("SCAN b"), "{before}");
    apply(&mut conn, PROVIDER_ID_INDEXES).await;
    let after = plan(&mut conn, sql).await;
    assert!(!after.contains("SCAN b"), "{after}");
    assert!(after.contains("idx_books_openlibrary_key"), "{after}");
    assert!(after.contains("idx_books_googlebooks_id"), "{after}");
}

const ITEM_KINDS: i64 = 48;

/// Only a row whose ISBN says it is a book becomes one. A title alone, an EPUB or a PDF is not
/// known to be a book and stays NULL: files are each device's own, and a back-fill that read
/// them would leave devices disagreeing about one synced row.
#[tokio::test]
async fn kinds_back_fill_book_only_where_an_isbn_says_so() {
    let mut conn = migrated_below(ITEM_KINDS).await;
    let with_isbn = plain_book(&mut conn, "Middlemarch").await;
    sqlx::query("UPDATE books SET isbn_13 = '9780141439549' WHERE id = ?")
        .bind(with_isbn)
        .execute(&mut conn)
        .await
        .unwrap();
    let with_epub = plain_book(&mut conn, "Felix Holt").await;
    let with_pdf = plain_book(&mut conn, "On the Study of Novels").await;
    for (sha, book, format) in [("e", with_epub, "epub"), ("p", with_pdf, "pdf")] {
        sqlx::query(
            "INSERT INTO book_files (sha256, book_id, format, size, added_at)
             VALUES (?, ?, ?, 1, 0)",
        )
        .bind(sha)
        .bind(book)
        .bind(format)
        .execute(&mut conn)
        .await
        .unwrap();
    }
    apply(&mut conn, ITEM_KINDS).await;
    let mut kinds = Vec::new();
    for id in [with_isbn, with_epub, with_pdf] {
        let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM books WHERE id = ?")
            .bind(id)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        kinds.push(kind);
    }
    assert_eq!(kinds, [Some("book".into()), None, None]);

    for table in ["item_identifiers", "item_fields", "item_suggestions"] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(n, 0, "{table} starts empty");
    }
    for book in [with_isbn, with_epub] {
        sqlx::query(
            "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at)
             VALUES (?, 'doi', '10.5555/one', 'user', 0)",
        )
        .bind(book)
        .execute(&mut conn)
        .await
        .expect("one identifier on two items is allowed");
    }
}

const ANNOTATION_PLACES: i64 = 50;

async fn marked(
    conn: &mut SqliteConnection,
    book_id: i64,
    text: &str,
    origin: &str,
    pos_kind: Option<&str>,
    pos0: Option<&str>,
) -> i64 {
    sqlx::query(
        "INSERT INTO highlights (book_id, text, source, origin, pos_kind, pos0, page,
                                 identity_hash, created_at)
         VALUES (?, ?, ?, ?, ?, ?, 3, ?, 0) RETURNING id",
    )
    .bind(book_id)
    .bind(text)
    .bind(origin)
    .bind(origin)
    .bind(pos_kind)
    .bind(pos0)
    .bind(format!("{book_id}-{text}"))
    .fetch_one(&mut *conn)
    .await
    .unwrap()
    .try_get("id")
    .unwrap()
}

/// The kind of mark is back-filled only from a position that records it; the page label, which
/// no row recorded, is not guessed from the page's position in the file.
#[tokio::test]
async fn marks_back_fill_from_a_pdf_position_and_page_labels_stay_unknown() {
    let mut conn = migrated_below(ANNOTATION_PLACES).await;
    let book = plain_book(&mut conn, "Middlemarch").await;
    let rect = Some("pdf_rect");
    let mut rows = Vec::new();
    for (text, origin, kind, pos0) in [
        (
            "a",
            "preview",
            rect,
            Some("p3:h:72,700,300,700,72,688,300,688"),
        ),
        ("b", "preview", rect, Some("p3:u:72,600,300,612")),
        ("c", "preview", rect, Some("p12:s:72,500,300,512")),
        ("d", "preview", rect, Some("p3:t:72,400,90,418")),
        ("e", "preview", rect, Some("p3:f:72,300,200,340")),
        ("f", "preview", rect, Some("p3:x:72,300,200,340")),
        ("g", "preview", rect, Some("3:h:1,2,3,4")),
        ("h", "preview", rect, None),
        (
            "i",
            "koreader",
            Some("koreader_xpointer"),
            Some("/body/p[1]:h:"),
        ),
        ("j", "kindle", Some("kindle_location"), Some("p3:h:1")),
        ("k", "user", None, None),
    ] {
        rows.push(marked(&mut conn, book, text, origin, kind, pos0).await);
    }

    apply(&mut conn, ANNOTATION_PLACES).await;

    let mut marks: Vec<Option<String>> = Vec::new();
    for id in &rows {
        let (mark, label): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT mark, page_label FROM highlights WHERE id = ?")
                .bind(id)
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(label, None);
        marks.push(mark);
    }
    let some = |s: &str| Some(s.to_string());
    assert_eq!(
        marks,
        [
            some("highlight"),
            some("underline"),
            some("strikeout"),
            some("note"),
            some("text"),
            None,
            None,
            None,
            None,
            None,
            None,
        ]
    );
}

/// A note, a citation, a flashcard and a reading's card passage made from the highlight `h`;
/// returns the note and the reading.
async fn hang_off(conn: &mut SqliteConnection, book: i64, h: i64) -> (i64, i64) {
    let note: i64 = sqlx::query_scalar(
        "INSERT INTO notes (book_id, highlight_id, file_path, title, kind, created_at,
                            last_modified)
         VALUES (?, ?, 'middlemarch/candle.md', 'Candle', 'note', 0, 0) RETURNING id",
    )
    .bind(book)
    .bind(h)
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    sqlx::query("INSERT INTO citations (note_id, highlight_id, created_at) VALUES (?, ?, 0)")
        .bind(note)
        .bind(h)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO flashcards (book_id, highlight_id, word, created_at)
         VALUES (?, ?, 'candle', 0)",
    )
    .bind(book)
    .bind(h)
    .execute(&mut *conn)
    .await
    .unwrap();
    let reading: i64 = sqlx::query_scalar(
        "INSERT INTO readings (book_id, status, source, card_highlight_id, created_at,
                               last_modified)
         VALUES (?, 'reading', 'user', ?, 0, 0) RETURNING id",
    )
    .bind(book)
    .bind(h)
    .fetch_one(&mut *conn)
    .await
    .unwrap();

    (note, reading)
}

/// The table is not rebuilt: every row keeps its id and everything made from a highlight
/// (a flashcard, a citation, a note's link, a reading's card passage, the search index) stays.
/// A word neither list held is then accepted, on this connection and on one that was already
/// open; the 0-or-1 check is kept.
#[tokio::test]
async fn highlight_vocabularies_open_without_losing_what_hangs_off_a_highlight() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.path().join("app.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    conn.ensure_migrations_table().await.unwrap();
    for m in MIGRATIONS.iter().filter(|m| m.version < ANNOTATION_PLACES) {
        conn.apply(m).await.unwrap();
    }
    let book = plain_book(&mut conn, "Middlemarch").await;
    let h = marked(
        &mut conn,
        book,
        "a candle in the dark",
        "preview",
        Some("pdf_rect"),
        Some("p3:h:72,700,300,712"),
    )
    .await;
    let refused = sqlx::query("UPDATE highlights SET origin = 'zotero' WHERE id = ?")
        .bind(h)
        .execute(&mut conn)
        .await;
    assert!(refused.is_err(), "the list is closed before the migration");

    let (note, reading) = hang_off(&mut conn, book, h).await;

    let mut other = SqliteConnection::connect(&url).await.unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM highlights")
        .fetch_one(&mut other)
        .await
        .unwrap();
    assert_eq!(seen, 1);

    apply(&mut conn, ANNOTATION_PLACES).await;

    let hung: (i64, i64, i64, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM highlights WHERE id = ?1),
                (SELECT count(*) FROM citations WHERE highlight_id = ?1),
                (SELECT count(*) FROM flashcards WHERE highlight_id = ?1),
                (SELECT highlight_id FROM notes WHERE id = ?2),
                (SELECT card_highlight_id FROM readings WHERE id = ?3)",
    )
    .bind(h)
    .bind(note)
    .bind(reading)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(hung, (1, 1, 1, Some(h), Some(h)));
    assert_eq!(fts_hits(&mut conn, "candle").await, vec![h]);

    sqlx::query(
        "UPDATE highlights SET origin = 'zotero', pos_kind = 'zotero_position' WHERE id = ?",
    )
    .bind(h)
    .execute(&mut conn)
    .await
    .expect("a word the lists did not hold");
    sqlx::query(
        "INSERT INTO highlights (book_id, text, origin, pos_kind, identity_hash, created_at)
         VALUES (?, 'the other connection', 'another_app', 'another_unit', 'other', 0)",
    )
    .bind(book)
    .execute(&mut other)
    .await
    .expect("a connection open before the migration reads the new definition");
    let not_a_flag = sqlx::query("UPDATE highlights SET text_unavailable = 2 WHERE id = ?")
        .bind(h)
        .execute(&mut conn)
        .await;
    assert!(not_a_flag.is_err());

    let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = 'highlights'")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(
        !sql.contains("CHECK (origin") && !sql.contains("CHECK (pos_kind"),
        "{sql}"
    );
    assert!(sql.contains("CHECK (text_unavailable IN (0, 1))"), "{sql}");
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert!(broken.is_empty());
    let leftover: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE name = 'highlight_vocabularies_opened'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(leftover, 0);

    sqlx::query("DELETE FROM highlights WHERE id = ?")
        .bind(h)
        .execute(&mut conn)
        .await
        .unwrap();
    let after: (i64, i64, Option<i64>) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM citations), (SELECT count(*) FROM flashcards),
                (SELECT highlight_id FROM notes WHERE id = ?)",
    )
    .bind(note)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(after, (0, 0, None), "the foreign keys still act");
}

/// A table whose definition spells a list another way keeps it, and the migration then
/// refuses to finish rather than leave a list half open: nothing of it stays.
#[tokio::test]
async fn a_highlights_table_that_keeps_a_list_refuses_the_migration() {
    for (written, respelled) in [
        ("CHECK (origin IN", "CHECK (origin  IN"),
        ("CHECK (origin IN", "CHECK(origin IN"),
        ("CHECK (origin IN", "check (origin IN"),
        ("CHECK (origin IN", "CHECK (\"origin\" IN"),
        ("CHECK (pos_kind IN", "CHECK\n(pos_kind IN"),
    ] {
        let mut conn = migrated_below(ANNOTATION_PLACES).await;
        sqlx::raw_sql(&format!(
            "PRAGMA writable_schema = ON;
             UPDATE sqlite_master SET sql = replace(sql, '{written}', '{respelled}')
              WHERE name = 'highlights';
             PRAGMA writable_schema = RESET;"
        ))
        .execute(&mut conn)
        .await
        .unwrap();
        let stored: String =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = 'highlights'")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert!(stored.contains(respelled), "{respelled:?} was written");

        let migration = MIGRATIONS
            .iter()
            .find(|m| m.version == ANNOTATION_PLACES)
            .unwrap();
        assert!(conn.apply(migration).await.is_err(), "{respelled:?}");
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('highlights')")
                .fetch_all(&mut conn)
                .await
                .unwrap();
        assert!(
            !columns.iter().any(|c| c == "mark" || c == "page_label"),
            "{respelled:?}: a refused migration leaves nothing behind"
        );
        let after: String =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = 'highlights'")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(after, stored, "{respelled:?}");
        let writable: i64 = sqlx::query_scalar("PRAGMA writable_schema")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(writable, 0, "{respelled:?}");
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE name = 'highlight_vocabularies_opened'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(left, 0, "{respelled:?}");
    }
}

/// The index is NOCASE and partial, so only a comparison written the same way searches it.
#[tokio::test]
async fn a_citation_key_is_found_through_its_index() {
    const FIND: &str = "SELECT book_id FROM item_fields
                         WHERE field = 'citation-key' AND value = 'eliot1871' COLLATE NOCASE";
    let mut conn = migrated_below(ANNOTATION_PLACES).await;
    let before = plan(&mut conn, FIND).await;
    assert!(!before.contains("idx_item_fields_citation_key"), "{before}");
    apply(&mut conn, ANNOTATION_PLACES).await;
    let after = plan(&mut conn, FIND).await;
    assert!(
        after.contains("SEARCH item_fields USING INDEX idx_item_fields_citation_key (value=?)"),
        "{after}"
    );
    let binary = plan(
        &mut conn,
        "SELECT book_id FROM item_fields WHERE field = 'citation-key' AND value = 'eliot1871'",
    )
    .await;
    assert!(
        !binary.contains("SEARCH item_fields USING INDEX idx_item_fields_citation_key"),
        "{binary}"
    );
}

const ITEM_RELATIONS: i64 = 51;

/// The tables arrive empty and change nothing already stored. A part's ties and a whole's parts
/// are each found through an index, and either book deleted takes the tie.
#[tokio::test]
async fn ties_between_items_arrive_empty_and_go_with_either_item() {
    let mut conn = migrated_below(ITEM_RELATIONS).await;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut conn)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for title in [
        "The Cambridge Companion to George Eliot",
        "George Eliot and Science",
        "George Eliot and Politics",
    ] {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, created_at, last_modified) VALUES (?, 0, 0) RETURNING id",
        )
        .bind(title)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        ids.push(id);
    }
    sqlx::query(
        "INSERT INTO item_fields (book_id, field, value, source, fetched_at)
         VALUES (?, 'container-title', 'The Cambridge Companion to George Eliot', 'crossref', 0)",
    )
    .bind(ids[1])
    .execute(&mut conn)
    .await
    .unwrap();

    apply(&mut conn, ITEM_RELATIONS).await;
    for table in ["item_relations", "zotero_libraries", "zotero_items"] {
        let rows: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(
            rows, 0,
            "{table}: nothing stored says what is a part of what"
        );
    }
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM item_fields")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(kept, 1);

    for part in [ids[1], ids[2]] {
        sqlx::query(
            "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
             VALUES (?, 'part-of', ?, 'user', 0)",
        )
        .bind(part)
        .bind(ids[0])
        .execute(&mut conn)
        .await
        .unwrap();
    }
    // Each source states its own row for a pair.
    sqlx::query(
        "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
         VALUES (?, 'part-of', ?, 'crossref', 0)",
    )
    .bind(ids[1])
    .bind(ids[0])
    .execute(&mut conn)
    .await
    .unwrap();
    // A word no build writes yet is stored as given.
    sqlx::query(
        "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
         VALUES (?, 'a-later-word', ?, 'a-later-source', 0)",
    )
    .bind(ids[1])
    .bind(ids[2])
    .execute(&mut conn)
    .await
    .unwrap();

    let wholes = plan(
        &mut conn,
        "SELECT other_id FROM item_relations WHERE book_id = 1 AND relation = 'part-of'",
    )
    .await;
    assert!(
        wholes.contains("USING COVERING INDEX sqlite_autoindex_item_relations_1")
            || wholes.contains("USING PRIMARY KEY"),
        "{wholes}"
    );
    let parts = plan(
        &mut conn,
        "SELECT book_id FROM item_relations WHERE other_id = 1 AND relation = 'part-of'",
    )
    .await;
    assert!(
        parts.contains("USING COVERING INDEX idx_item_relations_other")
            || parts.contains("USING INDEX idx_item_relations_other"),
        "{parts}"
    );

    sqlx::query("DELETE FROM books WHERE id = ?")
        .bind(ids[2])
        .execute(&mut conn)
        .await
        .unwrap();
    let left: Vec<(i64, i64)> =
        sqlx::query_as("SELECT book_id, other_id FROM item_relations ORDER BY book_id")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    assert_eq!(left, [(ids[1], ids[0]), (ids[1], ids[0])]);
    sqlx::query("DELETE FROM books WHERE id = ?")
        .bind(ids[0])
        .execute(&mut conn)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item_relations")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

const OPEN_VOCABULARIES: i64 = 58;
const REFS: i64 = 59;
const MARKED_INDEX: i64 = 60;
const EVENTS: i64 = 61;
const NOTE_LINKS: i64 = 62;

/// A library of `books` items as the schema stood before `0058`: per item a copy with a place, a
/// reading, ten highlights (in its copy and reading), a note anchored on the first, citing it,
/// a flashcard on it and an alternative annotation; the reading's card passage is the first; and
/// one item in ten is in Recently deleted.
async fn seed_library(conn: &mut SqliteConnection, books: i64) {
    let n = format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {books})"
    );
    let h = format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})",
        books * 10
    );
    for sql in [
        format!(
            "{n} INSERT INTO books (id, title, created_at, last_modified)
                 SELECT i, 'Middlemarch ' || i, 1600000000 + i, 1600000000 + i FROM n"
        ),
        format!(
            "{n} INSERT INTO copies (id, book_id, form, tenure, learned_from, created_at, updated_at)
                 SELECT i, i, 'file', 'own', 'koreader', 0, 0 FROM n"
        ),
        format!(
            "{n} INSERT INTO copy_places (copy_id, kind, ref)
                 SELECT i, 'reader', 'md5-' || i FROM n"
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
        "UPDATE readings SET card_highlight_id = (id - 1) * 10 + 1".to_string(),
        "UPDATE books SET removed_at = 1700000000 WHERE id % 10 = 0".to_string(),
    ] {
        sqlx::query(&sql).execute(&mut *conn).await.unwrap();
    }
}

/// Every row of every table, quoted, by table. The full-text index's own tables included.
async fn every_row(conn: &mut SqliteConnection) -> std::collections::BTreeMap<String, Vec<String>> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema
          WHERE type = 'table' AND name NOT LIKE 'sqlite!_%' ESCAPE '!'
            AND name <> '_sqlx_migrations' ORDER BY name",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    let mut out = std::collections::BTreeMap::new();
    for t in tables {
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
            .bind(&t)
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        if columns.is_empty() {
            continue;
        }
        let quoted: Vec<String> = columns.iter().map(|c| format!("quote(\"{c}\")")).collect();
        let rows: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT {} FROM \"{t}\" ORDER BY 1",
            quoted.join(" || '|' || ")
        ))
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        out.insert(t, rows);
    }
    out
}

/// Every index, trigger and view, and every table's text but the two the migration edits.
async fn schema_but(conn: &mut SqliteConnection, edited: &[&str]) -> Vec<(String, String, String)> {
    let all: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    all.into_iter()
        .filter(|(_, name, _)| !edited.contains(&name.as_str()))
        .map(|(t, n, s)| (t, n, s.unwrap_or_default()))
        .collect()
}

async fn sound(conn: &mut SqliteConnection) {
    let fks: bool = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert!(
        fks,
        "the upgrade is tested as it runs, with foreign keys on"
    );
    let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    assert_eq!(integrity, ["ok"]);
    let broken: Vec<(String,)> = sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    assert!(broken.is_empty(), "{broken:?}");
}

async fn table_sql(conn: &mut SqliteConnection, name: &str) -> String {
    sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?")
        .bind(name)
        .fetch_one(&mut *conn)
        .await
        .unwrap()
}

/// The tables `0058` changes: the one whose vocabularies it opens, and the scan cache.
const EDITED: [&str; 2] = ["copies", "sidecar_seen"];

#[tokio::test]
async fn open_vocabularies_keep_every_row_key_trigger_and_index() {
    let mut conn = migrated_below(OPEN_VOCABULARIES).await;
    seed_library(&mut conn, 20).await;
    let rows = every_row(&mut conn).await;
    let schema = schema_but(&mut conn, &EDITED).await;
    let copies = table_sql(&mut conn, "copies").await;

    apply(&mut conn, OPEN_VOCABULARIES).await;

    sound(&mut conn).await;
    assert_eq!(every_row(&mut conn).await, rows);
    assert_eq!(schema_but(&mut conn, &EDITED).await, schema);
    let cut = |before: &str, clause: &str| before.replacen(clause, "", 1);
    let after = table_sql(&mut conn, "copies").await;
    assert_eq!(
        after,
        cut(
            &cut(&copies, "CHECK (form IN ('file', 'print', 'app'))"),
            "CHECK (tenure IN ('own', 'borrowed', 'rented', 'subscription', 'unrecorded'))"
        )
    );
    assert!(
        after.contains("CHECK (learned_from IN"),
        "only the two vocabularies go"
    );
    assert!(after.contains("CHECK (have_now IN (0, 1))"));
    assert!(
        table_sql(&mut conn, "sidecar_seen")
            .await
            .contains("parsed_by")
    );

    // Keys out of the edited tables and into them still act.
    sqlx::query("DELETE FROM highlights WHERE id = 1")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM copies WHERE id = 2")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM books WHERE id = 3")
        .execute(&mut conn)
        .await
        .unwrap();
    for (sql, want) in [
        ("SELECT count(*) FROM citations WHERE highlight_id = 1", 0),
        ("SELECT count(*) FROM flashcards WHERE highlight_id = 1", 0),
        (
            "SELECT count(*) FROM annotation_alternatives WHERE highlight_id = 1",
            0,
        ),
        (
            "SELECT count(*) FROM notes WHERE id = 1 AND highlight_id IS NULL",
            1,
        ),
        (
            "SELECT count(*) FROM readings WHERE id = 1 AND card_highlight_id IS NULL",
            1,
        ),
        ("SELECT count(*) FROM copy_places WHERE copy_id = 2", 0),
        (
            "SELECT count(*) FROM highlights WHERE book_id = 2 AND copy_id IS NOT NULL",
            0,
        ),
        (
            "SELECT (SELECT count(*) FROM highlights WHERE book_id = 3)
                  + (SELECT count(*) FROM copies WHERE book_id = 3)",
            0,
        ),
    ] {
        let got: i64 = sqlx::query_scalar(sql).fetch_one(&mut conn).await.unwrap();
        assert_eq!(got, want, "{sql}");
    }
    sound(&mut conn).await;
}

/// After `0058` a newer build's words are stored, the other checks still hold, and the
/// full-text index and Recently deleted's trigger still follow their tables.
#[tokio::test]
async fn open_vocabularies_store_a_newer_builds_words() {
    let mut conn = migrated_below(OPEN_VOCABULARIES).await;
    seed_library(&mut conn, 20).await;
    apply(&mut conn, OPEN_VOCABULARIES).await;

    sqlx::query(
        "INSERT INTO highlights (book_id, text, source, origin, pos_kind, identity_hash, created_at)
         VALUES (1, 'Who can quit young lives', 'scanned_margin', 'scanned_margin', 'pdf_quad',
                 'newer', 0)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO copies (book_id, form, tenure, learned_from, created_at, updated_at)
         VALUES (1, 'audio', 'library_loan', 'user', 0, 0)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    for refused in [
        "UPDATE copies SET learned_from = 'nowhere' WHERE id = 1",
        "UPDATE highlights SET text_unavailable = 2 WHERE id = 1",
    ] {
        assert!(
            sqlx::query(refused).execute(&mut conn).await.is_err(),
            "{refused}"
        );
    }

    assert_eq!(fts_hits(&mut conn, "quit").await.len(), 1);
    sqlx::query("UPDATE highlights SET text = 'zebra' WHERE id = 2")
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(fts_hits(&mut conn, "zebra").await, vec![2]);
    let meaning: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM highlights_fts WHERE highlights_fts MATCH 'meaning'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(meaning, 199);

    sqlx::query("UPDATE books SET removed_at = 1700000001 WHERE id = 4")
        .execute(&mut conn)
        .await
        .unwrap();
    let removals: i64 = sqlx::query_scalar("SELECT count(*) FROM book_removals WHERE book_id = 4")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(removals, 1);
    sound(&mut conn).await;
}

/// A library whose stored text holds a vocabulary in another form than the earlier migrations
/// wrote: the edit cannot cut it, and the update fails rather than leave it enforced.
#[tokio::test]
async fn a_vocabulary_written_another_way_fails_the_update() {
    for (table, from, to) in [
        ("copies", "CHECK (form IN (", "CHECK  (form IN ("),
        ("copies", "CHECK (tenure IN (", "check (tenure in ("),
    ] {
        let mut conn = migrated_below(OPEN_VOCABULARIES).await;
        for sql in [
            "PRAGMA writable_schema = ON",
            &format!(
                "UPDATE sqlite_schema SET sql = replace(sql, '{from}', '{to}')
                  WHERE type = 'table' AND name = '{table}'"
            ),
            "PRAGMA writable_schema = RESET",
        ] {
            sqlx::query(sql).execute(&mut conn).await.unwrap();
        }
        assert!(table_sql(&mut conn, table).await.contains(to));
        let update = MIGRATIONS
            .iter()
            .find(|m| m.version == OPEN_VOCABULARIES)
            .unwrap();
        let err = conn.apply(update).await.unwrap_err().to_string();
        assert!(
            err.contains("a CHECK vocabulary on copies is still in the schema"),
            "{table}: {err}"
        );
    }
}

/// Another connection to the file read the schema before the upgrade: it takes the edited one
/// before its next statement.
#[tokio::test]
async fn another_connection_takes_the_open_vocabularies() {
    let (_dir, opts, mut conn) = file_migrated_below(OPEN_VOCABULARIES).await;
    seed_library(&mut conn, 2).await;
    let mut other = SqliteConnection::connect_with(&opts).await.unwrap();
    let newer = "INSERT INTO copies (book_id, form, tenure, learned_from, created_at, updated_at)
                 VALUES (1, 'audio', 'own', 'user', 0, 0)";
    assert!(sqlx::query(newer).execute(&mut other).await.is_err());

    apply(&mut conn, OPEN_VOCABULARIES).await;

    sqlx::query(newer).execute(&mut other).await.unwrap();
}

/// [`migrated_below`] in a file, as a library is, with the options to open it again.
async fn file_migrated_below(
    version: i64,
) -> (
    tempfile::TempDir,
    sqlx::sqlite::SqliteConnectOptions,
    SqliteConnection,
) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let opts = <sqlx::sqlite::SqliteConnectOptions as std::str::FromStr>::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    conn.ensure_migrations_table().await.unwrap();
    for m in MIGRATIONS.iter().filter(|m| m.version < version) {
        conn.apply(m).await.unwrap();
    }
    (dir, opts, conn)
}

/// The migrations of this update, in order.
const UPDATE: [i64; 5] = [OPEN_VOCABULARIES, REFS, MARKED_INDEX, EVENTS, NOTE_LINKS];

/// The upgrade over a large library, timed: what a reader waits for when the update opens it.
#[tokio::test]
async fn the_upgrade_takes_a_large_library_whole() {
    let (_dir, _, mut conn) = file_migrated_below(OPEN_VOCABULARIES).await;
    seed_library(&mut conn, 10_000).await;
    let counts = |rows: std::collections::BTreeMap<String, Vec<String>>| -> Vec<(String, usize)> {
        rows.into_iter().map(|(t, r)| (t, r.len())).collect()
    };
    let before = counts(every_row(&mut conn).await);
    let started = std::time::Instant::now();
    for version in UPDATE {
        apply(&mut conn, version).await;
    }
    eprintln!(
        "the update over 10,000 items and 100,000 highlights: {:?}",
        started.elapsed()
    );
    let had: std::collections::BTreeSet<&String> = before.iter().map(|(t, _)| t).collect();
    let after: Vec<(String, usize)> = counts(every_row(&mut conn).await)
        .into_iter()
        .filter(|(t, _)| had.contains(t))
        .collect();
    assert_eq!(after, before);
    let highlights: i64 = sqlx::query_scalar("SELECT count(*) FROM highlights")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(highlights, 100_000);
    for index in ["highlights_fts", "notes_fts"] {
        sqlx::query(&format!(
            "INSERT INTO {index} ({index}) VALUES ('integrity-check')"
        ))
        .execute(&mut conn)
        .await
        .unwrap_or_else(|e| panic!("{index}: {e}"));
    }
    sound(&mut conn).await;
}

/// `0060` indexes every stamp a library holds, `now` from an earlier build among them: the index
/// is built, used, and orders a stamp that is no date by when its row was stored.
#[tokio::test]
async fn the_marked_index_is_built_over_stamps_that_are_no_date() {
    let mut conn = migrated_below(MARKED_INDEX).await;
    sqlx::query(
        "INSERT INTO books (id, title, created_at, last_modified) VALUES (1, 'Middlemarch', 0, 0)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    for (id, stamp, stored) in [
        (1, Some("2024-03-01 10:00:00"), 1_500_000_000),
        (2, Some("now"), 1_400_000_004),
        (3, Some("NOW"), 1_400_000_003),
        (4, Some(""), 1_400_000_002),
        (5, Some("garbage"), 1_400_000_001),
        (6, None, 1_400_000_000),
    ] {
        sqlx::query(
            "INSERT INTO highlights (id, book_id, text, source, ko_datetime, identity_hash,
                                     created_at)
             VALUES (?1, 1, 'passage ' || ?1, 'koreader', ?2, 'h' || ?1, ?3)",
        )
        .bind(id)
        .bind(stamp)
        .bind(stored)
        .execute(&mut conn)
        .await
        .unwrap();
    }
    apply(&mut conn, MARKED_INDEX).await;
    let marked = "COALESCE(CASE WHEN ko_datetime GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*'
                  THEN CAST(strftime('%s', ko_datetime) AS INTEGER) END, created_at)";
    let order = format!("SELECT id FROM highlights ORDER BY {marked} DESC, id DESC");
    let plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {order}"))
        .fetch_all(&mut conn)
        .await
        .unwrap()
        .iter()
        .map(|r| r.try_get::<String, _>("detail").unwrap())
        .collect();
    assert!(
        plan.iter().any(|l| l.contains("idx_highlights_marked"))
            && !plan.iter().any(|l| l.contains("TEMP B-TREE")),
        "{plan:#?}"
    );
    let ids: Vec<i64> = sqlx::query_scalar(&order)
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(ids, [1, 2, 3, 4, 5, 6]);
    sqlx::query(
        "INSERT INTO highlights (book_id, text, source, ko_datetime, identity_hash,
                                         created_at)
                 VALUES (1, 'later', 'koreader', 'now', 'h7', 0)",
    )
    .execute(&mut conn)
    .await
    .expect("a stamp that is no date is still written once the index is there");
}
