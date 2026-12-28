//! The indexes of `note_links` and `folded_refs` (migrations 0062 and 0063) as SQLite uses them: the plans of the queries
//! that follow links by title, by reference and by the note they are written in, and of the
//! backlinks a row is shown with.

use super::Scope;
use super::db_tests::{engine, exec, request};
use crate::Engine;
use crate::refs::RefKind;

async fn seed(e: &Engine) {
    for sql in [
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO notes (id, file_path, title, kind, created_at, last_modified)
         SELECT i, 'n' || i || '.md', 'Note' || i, 'note', i, i FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO note_refs (ref, note_id, created_at) SELECT printf('1%025d', i), i, 0 FROM n",
        "INSERT INTO books (id, title, kind, created_at, last_modified)
         VALUES (1, 'Middlemarch', 'book', 0, 0)",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
         INSERT INTO highlights (id, book_id, text, origin, source, identity_hash, created_at)
         SELECT i, 1, 'passage ' || i, 'koreader', 'koreader', 'h' || i, i FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
         INSERT INTO passage_refs (ref, highlight_id, created_at)
         SELECT printf('%026d', i), i, 0 FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 19999)
         INSERT INTO note_links (from_note, ordinal, form, target_title, to_note, target_kind,
                                 target_ref, note_ref, span_start, span_end)
         SELECT 1 + i % 2000, i / 2000,
                CASE i % 3 WHEN 0 THEN 'wikilink' ELSE 'uri' END,
                CASE i % 3 WHEN 0 THEN 'Note' || (1 + (i * 7) % 2000) END,
                CASE i % 3 WHEN 0 THEN 1 + (i * 7) % 2000 END,
                CASE i % 3 WHEN 1 THEN 'passage' WHEN 2 THEN 'note' END,
                CASE i % 3 WHEN 1 THEN printf('%026d', 1 + (i * 11) % 5000)
                           WHEN 2 THEN printf('1%025d', 1 + (i * 13) % 2000) END,
                CASE WHEN i % 6 = 1 THEN printf('1%025d', 1 + (i * 17) % 2000) END,
                0, 10
           FROM n",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
         INSERT INTO folded_refs (ref, into_ref, created_at)
         SELECT printf('2%025d', i), printf('1%025d', 1 + i % 2000), 0 FROM n",
        "ANALYZE",
    ] {
        exec(e, sql).await;
    }
}

async fn plan_of(e: &Engine, scope: Scope, text: &str) -> Vec<String> {
    let mut r = request(scope, text);
    r.limit = 50;
    let (_, _, plan) = super::run::plan(&r).unwrap();
    e.storage().explain_query(scope, &plan).await.unwrap()
}

async fn plan_of_backlinks(e: &Engine, kind: RefKind) -> Vec<String> {
    use sqlx::Row as _;
    sqlx::query(&format!(
        "EXPLAIN QUERY PLAN {}",
        crate::storage::backlinks_sql(kind)
    ))
    .bind(7)
    // A plan kept from before an index was dropped is not made again.
    .persistent(false)
    .fetch_all(e.storage().pool())
    .await
    .unwrap()
    .iter()
    .map(|r| r.try_get::<String, _>("detail").unwrap())
    .collect()
}

/// A scan of every link, or of every fold: what their indexes are there to prevent. An automatic
/// index is one too, since building it reads them all.
fn scans_links(plan: &[String]) -> bool {
    plan.iter().any(|l| {
        l.starts_with("SCAN l")
            || l.starts_with("SCAN note_links")
            || l.starts_with("SCAN f")
            || l.contains("AUTOMATIC")
    })
}

const PASSAGE_URI: &str = "bookmole://passage/00000000000000000000000042";
const NOTE_REF: &str = "10000000000000000000000042";

#[tokio::test]
async fn following_links_searches_an_index_of_note_links() {
    let (_tmp, e) = engine().await;
    seed(&e).await;
    let title = "links-to:Note42".to_string();
    let cases = [
        (Scope::Notes, title.clone(), "idx_note_links_target"),
        (Scope::Notes, title.clone(), "idx_note_links_note_ref"),
        (Scope::Notes, title.clone(), "idx_notes_title"),
        (
            Scope::Notes,
            format!("links-to:{PASSAGE_URI}"),
            "idx_note_links_ref",
        ),
        (
            Scope::Notes,
            format!("links-to:{NOTE_REF}"),
            "idx_note_links_to",
        ),
        (
            Scope::Notes,
            format!("links-to:{NOTE_REF}"),
            "idx_note_links_note_ref",
        ),
        (
            Scope::Notes,
            "links-to:(Note42)".to_string(),
            "idx_note_links_to",
        ),
        (
            Scope::Notes,
            "links-to:(Note42)".to_string(),
            "idx_folded_refs_into",
        ),
        (
            Scope::Notes,
            "links-to:\"Note42#Prelude\"".to_string(),
            "idx_note_links_target",
        ),
        (
            Scope::Notes,
            title.replace("to", "from"),
            "sqlite_autoindex_note_links_1",
        ),
        (
            Scope::Passages,
            title.replace("to", "from"),
            "sqlite_autoindex_note_links_1",
        ),
        (
            Scope::Items,
            title.replace("to", "from"),
            "sqlite_autoindex_note_links_1",
        ),
    ];
    for (scope, text, index) in &cases {
        let plan = plan_of(&e, *scope, text).await;
        assert!(
            plan.iter().any(|l| l.contains(index)) && !scans_links(&plan),
            "{scope:?} {text:?}: {plan:#?}"
        );
    }
    for kind in RefKind::ALL {
        let plan = plan_of_backlinks(&e, kind).await;
        assert!(
            plan.iter().any(|l| l.contains("idx_note_links_ref")) && !scans_links(&plan),
            "backlinks to a {kind}: {plan:#?}"
        );
        assert!(
            plan.iter().any(|l| l.contains("idx_folded_refs_into")),
            "backlinks to a {kind}: {plan:#?}"
        );
    }
    let plan = plan_of_backlinks(&e, RefKind::Note).await;
    assert!(
        plan.iter().any(|l| l.contains("idx_note_links_note_ref")),
        "{plan:#?}"
    );

    for index in [
        "idx_note_links_to",
        "idx_note_links_target",
        "idx_note_links_ref",
        "idx_note_links_note_ref",
        "idx_notes_title",
        "idx_folded_refs_into",
    ] {
        exec(&e, &format!("DROP INDEX {index}")).await;
    }
    for (scope, text, index) in &cases[..9] {
        let plan = plan_of(&e, *scope, text).await;
        assert!(
            !plan.iter().any(|l| l.contains(index)),
            "{scope:?} {text:?}: {plan:#?}"
        );
    }
    let plan = plan_of_backlinks(&e, RefKind::Passage).await;
    assert!(scans_links(&plan), "{plan:#?}");
}
