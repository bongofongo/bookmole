//! The event log over sync: what arrives from another device is told once, marked remote.

use super::Receiver;
use super::engine_tests::{add_book, create, device, join, sync, sync_with};
use super::test_server::TestServer;
use crate::error::EngineError;
use crate::events::{Event, EventKind};
use crate::storage::NewHighlight;

async fn after(d: &super::engine_tests::Device, cursor: &str) -> Vec<Event> {
    d.engine
        .events_after(Some(cursor), 1_000)
        .await
        .unwrap()
        .events
}

fn told(events: &[Event], kind: &EventKind, id: i64) -> Vec<bool> {
    events
        .iter()
        .filter(|e| &e.kind == kind && e.id == Some(id))
        .map(|e| e.remote)
        .collect()
}

async fn id_of(d: &super::engine_tests::Device, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn what_arrives_by_sync_is_told_once_marked_remote_even_when_an_apply_is_tried_again() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    sync(&a, &server).await;
    sync(&b, &server).await;

    let from = b.engine.event_cursor_now().await.unwrap();
    let middlemarch = add_book(&a, "Middlemarch").await;
    a.engine
        .storage()
        .insert_highlight(
            middlemarch,
            &NewHighlight {
                text: "Who can quit young lives after being long in company with them?".into(),
                chapter: Some("Finale".into()),
                page: Some(838),
                pos0: None,
                pos1: None,
                ko_datetime: None,
                ko_datetime_updated: None,
                color: None,
                note: None,
                source: "koreader".into(),
            },
        )
        .await
        .unwrap()
        .unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;

    let events = after(&b, &from).await;
    let here = id_of(&b, "Middlemarch").await;
    assert_eq!(told(&events, &EventKind::ItemAdded, here), [true]);
    let passages: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == EventKind::PassageAdded)
        .collect();
    assert_eq!(passages.len(), 1, "{events:#?}");
    assert!(passages[0].remote);
    assert!(events.iter().all(|e| e.remote), "{events:#?}");
    let applied: Vec<&Event> = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::SyncApplied { .. }))
        .collect();
    assert!(!applied.is_empty());
    for marker in &applied {
        let EventKind::SyncApplied {
            first_seq,
            last_seq,
            entities,
            uncertain: false,
        } = &marker.kind
        else {
            unreachable!()
        };
        assert!(first_seq <= last_seq && *last_seq < marker.seq);
        assert!(!entities.is_empty());
    }
    let carried: Vec<String> = applied
        .iter()
        .flat_map(|m| match &m.kind {
            EventKind::SyncApplied { entities, .. } => entities.clone(),
            _ => Vec::new(),
        })
        .collect();
    assert!(carried.iter().any(|e| e == "item"), "{carried:?}");
    assert!(carried.iter().any(|e| e == "passage"), "{carried:?}");

    // Lagged reads make the next pull apply one page twice: the first try fails after its writes.
    let from = b.engine.event_cursor_now().await.unwrap();
    let lagging = server.log_len();
    add_book(&a, "Romola").await;
    sync(&a, &server).await;
    server.lag_reads(Some(lagging));
    add_book(&b, "Daniel Deronda").await;
    assert!(sync(&b, &server).await.sent);
    server.lag_reads(None);
    let mut once = Receiver::default();
    once.faults.fail_applies = 1;
    let timings = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    once.faults.timings = Some(timings.clone());
    let failed = sync_with(&b, &server, once).await;
    assert!(matches!(failed, Err(EngineError::Other(_))), "{failed:?}");
    let given: Vec<usize> = timings
        .lock()
        .unwrap()
        .iter()
        .map(|t| t.changes)
        .filter(|c| *c > 0)
        .collect();
    assert!(
        given.len() >= 2,
        "the page was not applied again: {given:?}"
    );
    let romola = id_of(&b, "Romola").await;
    let events = after(&b, &from).await;
    assert_eq!(told(&events, &EventKind::ItemAdded, romola), [true]);
    sync(&b, &server).await;
    let events = after(&b, &from).await;
    assert_eq!(told(&events, &EventKind::ItemAdded, romola), [true]);

    // A write made here afterwards is not another device's.
    let from = b.engine.event_cursor_now().await.unwrap();
    let adam_bede = add_book(&b, "Adam Bede").await;
    let events = after(&b, &from).await;
    assert_eq!(told(&events, &EventKind::ItemAdded, adam_bede), [false]);

    // Nor are a's own writes, once they come back from the server.
    let from = a.engine.event_cursor_now().await.unwrap();
    sync(&b, &server).await;
    sync(&a, &server).await;
    let events = after(&a, &from).await;
    let adam_bede = id_of(&a, "Adam Bede").await;
    assert_eq!(told(&events, &EventKind::ItemAdded, adam_bede), [true]);
    assert!(
        !events
            .iter()
            .any(|e| e.id == Some(middlemarch) && e.kind == EventKind::ItemAdded),
        "{events:#?}"
    );
}

#[tokio::test]
async fn an_apply_that_never_commits_leaves_no_event() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    sync(&a, &server).await;
    sync(&b, &server).await;

    let from = b.engine.event_cursor_now().await.unwrap();
    add_book(&a, "Middlemarch").await;
    sync(&a, &server).await;
    let mut failing = Receiver::default();
    failing.faults.fail_applies = usize::MAX;
    let failed = sync_with(&b, &server, failing).await;
    assert!(failed.is_err());
    let events = after(&b, &from).await;
    assert!(
        !events.iter().any(|e| e.kind == EventKind::ItemAdded),
        "{events:#?}"
    );
    let remote: i64 = sqlx::query_scalar("SELECT remote FROM event_log")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(remote, 0);
}

/// A step that ends its transaction leaves writes others make after it unmarked, and says so.
#[tokio::test]
async fn an_apply_whose_transaction_ends_marks_no_local_write_remote() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let storage = crate::storage::Storage::open(&url).await.unwrap();
    let pool = storage.pool().clone();
    let insert =
        "INSERT INTO books (title, authors, created_at, last_modified) VALUES (?, '[]', 0, 0)";
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .unwrap();
    let ended = super::as_remote(&mut conn, async |conn| {
        sqlx::query(insert)
            .bind("Romola")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("ROLLBACK").execute(&mut *conn).await.unwrap();
        sqlx::query(insert)
            .bind("Silas Marner")
            .execute(&pool)
            .await
            .unwrap();
        Ok(())
    })
    .await;
    assert!(
        matches!(ended, Err(super::ClientError::TransactionEnded)),
        "{ended:?}"
    );
    drop(conn);

    let rows: Vec<(String, Option<i64>, bool, Option<String>)> =
        sqlx::query_as("SELECT change, entity_id, remote, facet FROM events ORDER BY seq")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].0.as_str(), rows[0].2),
        ("added", false),
        "{rows:?}"
    );
    let facet: serde_json::Value = serde_json::from_str(rows[1].3.as_deref().unwrap()).unwrap();
    assert_eq!(rows[1].0, "applied");
    assert_eq!(facet["uncertain"], true);
    assert_eq!(facet["first"], facet["last"]);
}
