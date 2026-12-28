use futures::StreamExt;

use super::*;
use crate::config::EngineConfig;
use crate::{Book, Engine};

async fn engine_at(root: &std::path::Path) -> Engine {
    Engine::open(EngineConfig::rooted_at(root)).await.unwrap()
}

async fn add(engine: &Engine, title: &str) -> i64 {
    engine
        .storage
        .upsert_book(
            &Book {
                title: Some(title.into()),
                authors: vec!["George Eliot".into()],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
}

fn seq_of(cursor: &str) -> i64 {
    parse_cursor(cursor).unwrap().seq
}

#[tokio::test]
async fn events_survive_a_restart_and_a_cursor_carries_on_where_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let start = engine.event_cursor_now().await.unwrap();
    let middlemarch = add(&engine, "Middlemarch").await;
    let page = engine.events_after(Some(&start), 100).await.unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].kind, EventKind::ItemAdded);
    assert_eq!(page.events[0].id, Some(middlemarch));
    assert!(!page.events[0].remote);
    let cursor = page.next.clone();
    assert_eq!(seq_of(&cursor), page.events[0].seq);
    engine.storage.pool().close().await;
    drop(engine);

    let engine = engine_at(dir.path()).await;
    let empty = engine.events_after(Some(&cursor), 100).await.unwrap();
    assert!(empty.events.is_empty());
    assert_eq!(empty.next, cursor);
    let romola = add(&engine, "Romola").await;
    let page = engine.events_after(Some(&cursor), 100).await.unwrap();
    let ids: Vec<Option<i64>> = page.events.iter().map(|e| e.id).collect();
    assert_eq!(ids, [Some(romola)]);
    assert!(page.events[0].seq > seq_of(&cursor));

    // From the start, everything kept.
    let all = engine.events_after(None, 100).await.unwrap();
    let ids: Vec<Option<i64>> = all.events.iter().map(|e| e.id).collect();
    assert_eq!(ids, [Some(middlemarch), Some(romola)]);
}

#[tokio::test]
async fn a_page_stops_at_its_limit_and_the_next_carries_on() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let start = engine.event_cursor_now().await.unwrap();
    for title in ["Middlemarch", "Romola", "Adam Bede"] {
        add(&engine, title).await;
    }
    let first = engine.events_after(Some(&start), 2).await.unwrap();
    assert_eq!(first.events.len(), 2);
    let second = engine.events_after(Some(&first.next), 2).await.unwrap();
    assert_eq!(second.events.len(), 1);
    assert!(second.events[0].seq > first.events[1].seq);
    assert!(matches!(
        engine.events_after(Some(&start), 0).await,
        Err(EngineError::InvalidInput(_))
    ));
    assert!(matches!(
        engine.events_after(Some("not a cursor"), 10).await,
        Err(EngineError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn a_cursor_older_than_what_is_kept_or_from_another_library_has_expired() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let start = engine.event_cursor_now().await.unwrap();
    let old = crate::storage::events::now_ms() - crate::storage::events::KEEP_MS - 1;
    sqlx::raw_sql(&format!(
        "WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < 1200)
         INSERT INTO events (at, entity, entity_id, change) SELECT {old}, 'books', i, 'added' FROM k"
    ))
    .execute(engine.storage.pool())
    .await
    .unwrap();
    let mut conn = engine.storage.pool().acquire().await.unwrap();
    crate::storage::events::prune(&mut conn, crate::storage::events::now_ms())
        .await
        .unwrap();
    drop(conn);

    let Err(EngineError::CursorExpired { oldest }) = engine.events_after(Some(&start), 10).await
    else {
        panic!("a pruned cursor was read");
    };
    let page = engine.events_after(Some(&oldest), 1_000).await.unwrap();
    assert_eq!(page.events.len(), 1_000);

    let Cursor { epoch, seq, .. } = parse_cursor(&oldest).unwrap();
    let elsewhere = format!("{}ff.{seq}", &epoch[..epoch.len() - 2]);
    assert!(matches!(
        engine.events_after(Some(&elsewhere), 10).await,
        Err(EngineError::CursorExpired { .. })
    ));
    let ahead = format!("{epoch}.{}", seq + 5_000);
    assert!(matches!(
        engine.events_after(Some(&ahead), 10).await,
        Err(EngineError::CursorExpired { .. })
    ));
}

#[tokio::test]
async fn a_wait_ends_with_the_first_write_or_its_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let engine = std::sync::Arc::new(engine_at(dir.path()).await);
    let start = engine.event_cursor_now().await.unwrap();

    let nothing = engine
        .wait_for_events(Some(&start), 10, Duration::from_millis(300))
        .await
        .unwrap();
    assert!(nothing.events.is_empty());
    assert_eq!(nothing.next, start);

    let writer = engine.clone();
    let write = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        add(&writer, "Middlemarch").await
    });
    let page = engine
        .wait_for_events(Some(&start), 10, Duration::from_secs(20))
        .await
        .unwrap();
    let id = write.await.unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].id, Some(id));
}

#[tokio::test]
async fn another_process_s_writes_wake_a_wait() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let start = engine.event_cursor_now().await.unwrap();
    let path = dir.path().join("database/app.db");
    let other = Storage::open(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let write = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        sqlx::query(
            "INSERT INTO books (title, authors, created_at, last_modified)
             VALUES ('Romola', '[]', 0, 0)",
        )
        .execute(other.pool())
        .await
        .unwrap();
    });
    let page = engine
        .wait_for_events(Some(&start), 10, Duration::from_secs(20))
        .await
        .unwrap();
    write.await.unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].kind, EventKind::ItemAdded);
}

#[tokio::test]
async fn a_stream_hands_over_each_event_as_it_is_written_and_stops_when_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let mut stream = engine.events(None).await.unwrap();
    let middlemarch = add(&engine, "Middlemarch").await;
    let romola = add(&engine, "Romola").await;
    let mut ids = Vec::new();
    for _ in 0..2 {
        let event = tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        ids.push(event.id);
    }
    assert_eq!(ids, [Some(middlemarch), Some(romola)]);
    let task = stream.task.abort_handle();
    drop(stream);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn kinds_follow_what_the_write_did() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let book = add(&engine, "Middlemarch").await;
    let start = engine.event_cursor_now().await.unwrap();
    let s = engine.storage.pool();
    for sql in [
        format!("UPDATE books SET removed_at = 1 WHERE id = {book}"),
        format!("UPDATE books SET removed_at = NULL WHERE id = {book}"),
        format!(
            "INSERT INTO readings (book_id, status, source, created_at, last_modified)
             VALUES ({book}, 'reading', 'manual', 0, 0)"
        ),
        "UPDATE readings SET status = 'abandoned', put_down_at = 5".into(),
        "UPDATE readings SET status = 'reading', put_down_at = NULL".into(),
        "UPDATE readings SET current_page = 40".into(),
        "UPDATE readings SET status = 'finished', finished_at = 9".into(),
        "DELETE FROM readings".into(),
    ] {
        sqlx::query(&sql).execute(s).await.unwrap();
    }
    let kinds: Vec<EventKind> = engine
        .events_after(Some(&start), 100)
        .await
        .unwrap()
        .events
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            EventKind::ItemRemoved,
            EventKind::ItemChanged,
            EventKind::ItemRestored,
            EventKind::ItemChanged,
            EventKind::ReadingStarted,
            EventKind::ReadingPutDown,
            EventKind::ReadingPickedUp,
            EventKind::ReadingChanged,
            EventKind::ReadingFinished,
            EventKind::ReadingRemoved,
        ]
    );
}

/// A library restored from a backup has given its `seq`s again, to other events: a cursor kept
/// from before the restore names an event that is not there, and has expired.
#[tokio::test]
async fn a_cursor_from_before_a_backup_was_restored_has_expired() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("database/app.db");
    let engine = engine_at(dir.path()).await;
    for title in ["Middlemarch", "Romola"] {
        add(&engine, title).await;
    }
    let backup = dir.path().join("backup.db");
    sqlx::query("VACUUM INTO ?")
        .bind(backup.to_str().unwrap())
        .execute(engine.storage.pool())
        .await
        .unwrap();
    for title in ["Adam Bede", "Silas Marner", "Felix Holt"] {
        add(&engine, title).await;
    }
    let kept = engine.event_cursor_now().await.unwrap();
    assert_eq!(seq_of(&kept), 5);
    engine.storage.pool().close().await;
    drop(engine);

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
    std::fs::copy(&backup, &db).unwrap();
    let engine = engine_at(dir.path()).await;
    for title in [
        "Daniel Deronda",
        "Scenes of Clerical Life",
        "Brother Jacob",
        "The Lifted Veil",
    ] {
        add(&engine, title).await;
    }
    assert!(seq_of(&engine.event_cursor_now().await.unwrap()) > 5);
    let Err(EngineError::CursorExpired { oldest }) = engine.events_after(Some(&kept), 10).await
    else {
        panic!("a cursor from before the restore was read");
    };
    let all = engine.events_after(Some(&oldest), 100).await.unwrap();
    assert_eq!(all.events.len(), 6);
}

/// An id given again after its item was removed for good: what was told of the first item never
/// carries the second's reference.
#[tokio::test]
async fn a_reference_is_never_that_of_a_later_entity_given_the_same_id() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let start = engine.event_cursor_now().await.unwrap();
    let romola = add(&engine, "Romola").await;
    let pool = engine.storage.pool();
    sqlx::query("INSERT INTO book_tags (book_id, tag, source) VALUES (?, 'florence', 'user')")
        .bind(romola)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM books WHERE id = ?")
        .bind(romola)
        .execute(pool)
        .await
        .unwrap();
    let silas = add(&engine, "Silas Marner").await;
    assert_eq!(silas, romola, "the id is given again");
    sqlx::query("INSERT INTO item_refs (ref, book_id, created_at) VALUES ('slsmrnr', ?, 0)")
        .bind(silas)
        .execute(pool)
        .await
        .unwrap();

    let told: Vec<(EventKind, String, Option<String>)> = engine
        .events_after(Some(&start), 100)
        .await
        .unwrap()
        .events
        .into_iter()
        .map(|e| (e.kind, e.table, e.reference))
        .collect();
    assert_eq!(
        told,
        [
            (EventKind::ItemAdded, "books".into(), None),
            (EventKind::TagChanged, "book_tags".into(), None),
            (EventKind::ItemRemoved, "books".into(), None),
            (EventKind::ItemAdded, "books".into(), Some("slsmrnr".into())),
            (
                EventKind::RefChanged,
                "item_refs".into(),
                Some("slsmrnr".into())
            ),
        ]
    );
}

/// Migrations tell nothing and may free ids, so an event from before an update keeps only the
/// reference it was written with.
#[tokio::test]
async fn an_event_from_before_an_update_takes_no_later_reference() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_at(dir.path()).await;
    let start = engine.event_cursor_now().await.unwrap();
    let romola = add(&engine, "Romola").await;
    let pool = engine.storage.pool();
    crate::storage::events::mark_upgraded(&mut pool.acquire().await.unwrap(), 52, 53)
        .await
        .unwrap();
    sqlx::query("INSERT INTO item_refs (ref, book_id, created_at) VALUES ('rmla', ?, 0)")
        .bind(romola)
        .execute(pool)
        .await
        .unwrap();

    let told: Vec<(EventKind, String, Option<String>)> = engine
        .events_after(Some(&start), 100)
        .await
        .unwrap()
        .events
        .into_iter()
        .map(|e| (e.kind, e.entity, e.reference))
        .collect();
    assert_eq!(
        told,
        [
            (EventKind::ItemAdded, "item".into(), None),
            (
                EventKind::LibraryUpgraded {
                    from_version: 52,
                    to_version: 53
                },
                "library".into(),
                None
            ),
            (EventKind::RefChanged, "item".into(), Some("rmla".into())),
        ]
    );
}

/// How soon a wait wakes for a write: of this process, through the commit hook; of another,
/// through `PRAGMA data_version`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_wakes_soon_after_a_write_of_this_process_or_another() {
    let dir = tempfile::tempdir().unwrap();
    let engine = std::sync::Arc::new(engine_at(dir.path()).await);
    let other = Storage::open(&format!(
        "sqlite://{}",
        dir.path().join("database/app.db").display()
    ))
    .await
    .unwrap();
    let mut own = Vec::new();
    let mut elsewhere = Vec::new();
    for round in 0..5 {
        for (here, times) in [(true, &mut own), (false, &mut elsewhere)] {
            let start = engine.event_cursor_now().await.unwrap();
            let writer = engine.clone();
            let pool = other.pool().clone();
            let write = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let at = std::time::Instant::now();
                let title = format!("Middlemarch {round} {here}");
                if here {
                    add(&writer, &title).await;
                } else {
                    sqlx::query(
                        "INSERT INTO books (title, authors, created_at, last_modified)
                         VALUES (?, '[]', 0, 0)",
                    )
                    .bind(&title)
                    .execute(&pool)
                    .await
                    .unwrap();
                }
                at
            });
            let page = engine
                .wait_for_events(Some(&start), 10, Duration::from_secs(20))
                .await
                .unwrap();
            let woke = std::time::Instant::now();
            let at = write.await.unwrap();
            assert_eq!(page.events.len(), 1);
            times.push(woke - at);
        }
    }
    own.sort();
    elsewhere.sort();
    eprintln!(
        "wake after a write: this process {:?} (median of 5), another {:?}",
        own[2], elsewhere[2]
    );
    assert!(own[2] < Duration::from_millis(100), "{own:?}");
    assert!(elsewhere[2] < POLL * 3, "{elsewhere:?}");
}
