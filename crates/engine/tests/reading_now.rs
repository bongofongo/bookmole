//! The open read of one book through the facade: finishing it on a named day, and setting the
//! edition's page count.

mod common;
use bookmole::{EngineError, Progress};
use common::{engine, seed_book};

fn today() -> String {
    time::OffsetDateTime::now_utc().date().to_string()
}

/// With no open read there is nothing to close, and finishing must not open one to close.
#[tokio::test]
async fn finishing_a_book_with_no_open_read_is_refused_and_writes_nothing() {
    let (_tmp, engine) = engine().await;
    let id = seed_book(&engine, "Kokoro").await;

    let refused = engine.finish_reading_on(id, None).await;
    assert!(
        matches!(refused, Err(EngineError::InvalidInput(_))),
        "{refused:?}"
    );
    assert!(
        engine.list_readings(id).await.unwrap().is_empty(),
        "a refused finish must not mint a read to finish"
    );
}

#[tokio::test]
async fn finishing_on_today_closes_the_open_read_and_reading_again_opens_a_new_one() {
    let (_tmp, engine) = engine().await;
    let id = seed_book(&engine, "Station Eleven").await;
    engine.update_progress(id, Some(120), None).await.unwrap();
    let first = engine.active_reading(id).await.unwrap().unwrap();

    let book = engine.finish_reading_on(id, Some(&today())).await.unwrap();
    assert!(book.finished, "the book projects its finished read");
    assert!(matches!(Progress::of_book(&book), Progress::Finished));
    assert!(engine.active_reading(id).await.unwrap().is_none());
    let closed = engine.get_reading(first.id).await.unwrap().unwrap();
    assert!(closed.finished_at.is_some());
    assert!(
        closed.finished_at >= first.started_at,
        "a read finished today, the day it began, finishes no earlier than it began"
    );

    let second = engine.reread(id).await.unwrap();
    assert_ne!(second, first.id);
    let readings = engine.list_readings(id).await.unwrap();
    assert_eq!(readings.len(), 2);
    assert!(
        readings
            .iter()
            .any(|r| r.id == first.id && r.finished_at.is_some())
    );
    let open = engine.active_reading(id).await.unwrap().unwrap();
    assert_eq!(open.id, second);
    assert_eq!(open.current_page, None, "a new read starts at its start");
}

#[tokio::test]
async fn a_day_before_the_read_began_is_refused_and_the_read_stays_open() {
    let (_tmp, engine) = engine().await;
    let id = seed_book(&engine, "Middlemarch").await;
    engine.update_progress(id, Some(3), None).await.unwrap();

    let refused = engine.finish_reading_on(id, Some("2001-01-01")).await;
    assert!(
        matches!(refused, Err(EngineError::InvalidInput(_))),
        "{refused:?}"
    );
    assert!(engine.active_reading(id).await.unwrap().is_some());

    let garbled = engine.finish_reading_on(id, Some("yesterday")).await;
    assert!(
        matches!(garbled, Err(EngineError::InvalidInput(_))),
        "{garbled:?}"
    );
}

/// The UTC day `n` days before today, and the unix bounds it runs between.
fn days_ago(n: i64) -> (String, std::ops::Range<i64>) {
    let day = time::OffsetDateTime::now_utc().date() - time::Duration::days(n);
    let start = day.midnight().assume_utc().unix_timestamp();
    (day.to_string(), start..start + 86_400)
}

/// A finished read that began ten days ago and ended five days ago.
async fn finished_read(engine: &bookmole::Engine, title: &str) -> (i64, i64) {
    let id = seed_book(engine, title).await;
    let read = engine
        .storage()
        .record_reading(
            id,
            Some(days_ago(10).1.start + 3_600),
            Some(days_ago(5).1.start + 43_200),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    (id, read)
}

#[tokio::test]
async fn a_finish_moves_to_another_day_and_nothing_else_of_the_read_changes() {
    let (_tmp, engine) = engine().await;
    let (id, read) = finished_read(&engine, "Middlemarch").await;
    let before = engine.get_reading(read).await.unwrap().unwrap();

    let (day, bounds) = days_ago(7);
    let book = engine.set_finished_on(read, &day).await.unwrap();
    assert_eq!(book.id, Some(id));
    assert!(book.finished);
    assert!(book.date_finished.is_some_and(|at| bounds.contains(&at)));

    let after = engine.get_reading(read).await.unwrap().unwrap();
    assert_eq!(after.finished_at, book.date_finished);
    assert_eq!(
        (after.started_at, after.current_page, &after.status),
        (before.started_at, before.current_page, &before.status)
    );
    assert_eq!(engine.list_readings(id).await.unwrap().len(), 1);
    assert!(engine.active_reading(id).await.unwrap().is_none());
}

/// Finished early in one UTC day, a read shows the day before to a reader west of Greenwich. Naming
/// the UTC day must still move it to that day's noon, which both agree on.
#[tokio::test]
async fn naming_the_utc_day_a_read_ended_on_still_moves_it_to_noon() {
    let (_tmp, engine) = engine().await;
    let id = seed_book(&engine, "Middlemarch").await;
    let (day, bounds) = days_ago(5);
    let read = engine
        .storage()
        .record_reading(
            id,
            Some(days_ago(10).1.start),
            Some(bounds.start + 60),
            "finished",
            "manual",
        )
        .await
        .unwrap();

    let book = engine.set_finished_on(read, &day).await.unwrap();
    assert_eq!(book.date_finished, Some(bounds.start + 43_200));
}

#[tokio::test]
async fn an_earlier_reads_day_changes_while_a_later_one_is_open() {
    let (_tmp, engine) = engine().await;
    let (id, first) = finished_read(&engine, "Middlemarch").await;
    let second = engine.reread(id).await.unwrap();

    let (day, bounds) = days_ago(6);
    let book = engine.set_finished_on(first, &day).await.unwrap();
    assert!(!book.finished, "the book still projects its open read");
    let moved = engine.get_reading(first).await.unwrap().unwrap();
    assert!(moved.finished_at.is_some_and(|at| bounds.contains(&at)));
    assert_eq!(engine.active_reading(id).await.unwrap().unwrap().id, second);
}

#[tokio::test]
async fn a_finish_day_out_of_range_is_refused_and_the_read_keeps_the_one_it_had() {
    let (_tmp, engine) = engine().await;
    let (_, read) = finished_read(&engine, "Middlemarch").await;
    let before = engine.get_reading(read).await.unwrap().unwrap();

    for bad in [
        days_ago(11).0.as_str(),
        days_ago(-3).0.as_str(),
        "yesterday",
        "",
    ] {
        let refused = engine.set_finished_on(read, bad).await;
        assert!(
            matches!(refused, Err(EngineError::InvalidInput(_))),
            "{bad:?}: {refused:?}"
        );
    }
    let after = engine.get_reading(read).await.unwrap().unwrap();
    assert_eq!(after.finished_at, before.finished_at);
    assert_eq!(after.last_modified, before.last_modified);

    let began = engine.set_finished_on(read, &days_ago(10).0).await.unwrap();
    assert!(began.date_finished >= before.started_at);
}

#[tokio::test]
async fn only_a_finished_read_has_a_finish_day_to_change() {
    let (_tmp, engine) = engine().await;
    let id = seed_book(&engine, "Middlemarch").await;
    engine.update_progress(id, Some(3), None).await.unwrap();
    let read = engine.active_reading(id).await.unwrap().unwrap().id;

    let refused = engine.set_finished_on(read, &today()).await;
    assert!(
        matches!(refused, Err(EngineError::InvalidInput(_))),
        "open: {refused:?}"
    );
    engine.put_down(id).await.unwrap();
    let refused = engine.set_finished_on(read, &today()).await;
    assert!(
        matches!(refused, Err(EngineError::InvalidInput(_))),
        "put down: {refused:?}"
    );
    engine.reread(id).await.unwrap();
    let closed = engine.get_reading(read).await.unwrap().unwrap();
    assert!(closed.finished_at.is_some(), "closed as put down");
    let refused = engine.set_finished_on(read, &today()).await;
    assert!(
        matches!(refused, Err(EngineError::InvalidInput(_))),
        "closed as put down: {refused:?}"
    );
    assert_eq!(
        engine.get_reading(read).await.unwrap().unwrap().finished_at,
        closed.finished_at
    );

    let missing = engine.set_finished_on(9_999, &today()).await;
    assert!(
        matches!(missing, Err(EngineError::NotFound(_))),
        "{missing:?}"
    );
}

#[tokio::test]
async fn a_page_count_the_reader_sets_is_theirs_and_gives_progress_a_length() {
    let (_tmp, engine) = engine().await;
    let id = seed_book(&engine, "The Dispossessed").await;
    engine.update_progress(id, Some(80), None).await.unwrap();

    let book = engine.set_page_count(id, 320).await.unwrap();
    assert_eq!(book.page_count, Some(320));
    match Progress::of_book(&book) {
        Progress::Started { page, of, fraction } => {
            assert_eq!((page, of), (Some(80), Some(320)));
            assert!(fraction.is_some());
        }
        other => panic!("expected a started book, got {other:?}"),
    }
    let claims = engine.field_provenance(id).await.unwrap();
    assert!(
        claims
            .iter()
            .any(|c| c.field == "page_count" && c.source == "user"),
        "{claims:?}"
    );
    assert!(
        !claims
            .iter()
            .any(|c| c.field == "title" && c.source == "user"),
        "setting one number claims one field"
    );

    for bad in [0, -4] {
        let refused = engine.set_page_count(id, bad).await;
        assert!(
            matches!(refused, Err(EngineError::InvalidInput(_))),
            "{bad}: {refused:?}"
        );
    }
    assert_eq!(
        engine.get_book(id).await.unwrap().unwrap().page_count,
        Some(320)
    );

    let missing = engine.set_page_count(9_999, 10).await;
    assert!(
        matches!(missing, Err(EngineError::NotFound(_))),
        "{missing:?}"
    );
}
