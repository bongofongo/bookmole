//! `idx_highlights_marked` (migration 0060) as SQLite uses it: the plans of the passage queries
//! that sort or filter by when a passage was marked, without the index and with it, over stamps
//! that are dates and stamps that are not.

use super::db_tests::{engine, exec, request};
use super::{QuerySort, Scope};
use crate::Engine;

async fn seed(e: &Engine) {
    for sql in [
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO books (id, title, kind, created_at, last_modified)
         SELECT i, 'Middlemarch ' || i, 'book', i, i FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
         INSERT INTO highlights (id, book_id, text, page, color, origin, source, ko_datetime,
                                 identity_hash, created_at)
         SELECT i, 1 + (i * 7) % 2000, 'passage ' || i, i % 400,
                CASE i % 3 WHEN 0 THEN 'yellow' WHEN 1 THEN 'red' END,
                'koreader', 'koreader',
                CASE WHEN i % 97 = 0 THEN 'now' WHEN i % 89 = 0 THEN 'NOW'
                     WHEN i % 83 = 0 THEN 'garbage' WHEN i % 79 = 0 THEN ''
                     WHEN i % 5 <> 0 THEN strftime('%Y-%m-%d %H:%M:%S',
                     1577836800 + (i * 1777) % 220000000, 'unixepoch') END,
                'h' || i, 1577836800 + (i * 1777) % 220000000
           FROM n",
        "ANALYZE",
    ] {
        exec(e, sql).await;
    }
}

async fn plan_of(e: &Engine, scope: Scope, text: &str, sort: Option<QuerySort>) -> Vec<String> {
    plan_at(e, scope, text, sort, 0).await
}

async fn plan_at(
    e: &Engine,
    scope: Scope,
    text: &str,
    sort: Option<QuerySort>,
    utc_offset_minutes: i32,
) -> Vec<String> {
    let mut r = request(scope, text);
    r.utc_offset_minutes = utc_offset_minutes;
    r.limit = 50;
    r.sort = sort;
    let (_, _, plan) = super::run::plan(&r).unwrap();
    e.storage().explain_query(scope, &plan).await.unwrap()
}

fn uses_index(plan: &[String]) -> bool {
    plan.iter().any(|l| l.contains("idx_highlights_marked"))
}

fn sorts_apart(plan: &[String]) -> bool {
    plan.iter().any(|l| l.contains("TEMP B-TREE FOR ORDER BY"))
}

/// The passage queries ordered by when a passage was marked (the default order, and with a
/// filter the index does not serve) read the index in order instead of sorting every match.
#[tokio::test]
async fn passages_in_marked_order_read_the_index_in_order() {
    let (_tmp, e) = engine().await;
    seed(&e).await;
    let cases: [(&str, Option<QuerySort>); 3] = [
        ("", None),
        ("", Some(QuerySort::Marked)),
        ("colour:yellow page:100..200", None),
    ];
    for (text, sort) in cases {
        let plan = plan_of(&e, Scope::Passages, text, sort).await;
        assert!(
            uses_index(&plan) && !sorts_apart(&plan),
            "{text:?}: {plan:#?}"
        );
    }
    exec(&e, "DROP INDEX idx_highlights_marked").await;
    for (text, sort) in cases {
        let plan = plan_of(&e, Scope::Passages, text, sort).await;
        assert!(
            !uses_index(&plan) && sorts_apart(&plan),
            "{text:?}: {plan:#?}"
        );
    }
}

/// `marked:` inside an items query is a range on the index, not a scan of every passage.
#[tokio::test]
async fn a_marked_range_inside_an_items_query_searches_the_index() {
    let (_tmp, e) = engine().await;
    seed(&e).await;
    let text = "passage:(marked:2024)";
    for minutes in [0, -660, 840] {
        let plan = plan_at(&e, Scope::Items, text, None, minutes).await;
        assert!(
            plan.iter()
                .any(|l| l.starts_with("SEARCH") && l.contains("idx_highlights_marked (<expr>>?")),
            "{minutes}: {plan:#?}"
        );
    }
    exec(&e, "DROP INDEX idx_highlights_marked").await;
    let plan = plan_of(&e, Scope::Items, text, None).await;
    assert!(
        !uses_index(&plan) && plan.iter().any(|l| l.starts_with("SCAN qh")),
        "{plan:#?}"
    );
}

/// The migration's expression is the one the engine writes; any other spelling is not used.
#[test]
fn the_index_expression_is_the_engines() {
    let migration = include_str!("../../migrations/0060_highlights_marked_index.sql");
    let unqualified = super::marked_sql("h").replace("h.", "");
    let flat: String = migration.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains(&format!("(({unqualified}), id)")), "{flat}");
}

/// A stamp that is no date (`now` from an earlier build, empty, anything else) is stored, and the
/// passage is marked when it was stored, by the index and by the query alike.
#[tokio::test]
async fn a_stamp_that_is_no_date_is_marked_when_it_was_stored() {
    let (_tmp, e) = engine().await;
    exec(
        &e,
        "INSERT INTO books (id, title, kind, created_at, last_modified)
         VALUES (1, 'Middlemarch', 'book', 0, 0)",
    )
    .await;
    for (id, stamp, stored) in [
        (1, "'2024-03-01 10:00:00'", 1_500_000_000),
        (2, "'now'", 1_400_000_004),
        (3, "'NOW'", 1_400_000_003),
        (4, "''", 1_400_000_002),
        (5, "'garbage'", 1_400_000_001),
        (6, "NULL", 1_400_000_000),
    ] {
        exec(
            &e,
            &format!(
                "INSERT INTO highlights (id, book_id, text, origin, source, ko_datetime,
                                         identity_hash, created_at)
                 VALUES ({id}, 1, 'passage {id}', 'koreader', 'koreader', {stamp}, 'h{id}',
                         {stored})"
            ),
        )
        .await;
    }
    let plan = plan_of(&e, Scope::Passages, "", Some(QuerySort::Marked)).await;
    assert!(uses_index(&plan) && !sorts_apart(&plan), "{plan:#?}");
    let mut r = request(Scope::Passages, "");
    r.sort = Some(QuerySort::Marked);
    let page = e.query(&r).await.unwrap();
    assert_eq!(super::db_tests::ids(&page), [1, 2, 3, 4, 5, 6]);
}
