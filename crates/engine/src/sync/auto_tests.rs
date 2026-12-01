//! When an automatic sync is due, with real engines syncing through [`TestServer`] and the
//! schedule's clock set by the test, so nothing sleeps.

use std::time::Duration;

use super::super::Receiver;
use super::super::engine_tests::{
    Device, add_book, create, device, join, reopen, rows, sync_with, synced_pair,
};
use super::super::test_server::{RefusalCode, TestServer};
use super::{FIRST_BACKOFF, INTERVAL, MAX_BACKOFF, MAX_WAIT, SETTLE, SyncDue, SyncIfDue};
use crate::SyncError;
use crate::error::EngineError;

/// Far enough ahead of the real clock that no write this test makes for real looks newer than a
/// time it sets.
fn base() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(now.as_millis()).unwrap() + 3_600_000
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap()
}

fn set_clock(d: &Device, at: i64) {
    *d.engine.sync.auto.clock.lock().unwrap() = Some(at);
}

async fn if_due(d: &Device, server: &TestServer) -> crate::Result<SyncIfDue> {
    d.engine
        .sync_if_due_with(|_| Ok(server.clone()), Receiver::default())
        .await
}

async fn ran(d: &Device, server: &TestServer) -> bool {
    matches!(if_due(d, server).await.unwrap(), SyncIfDue::Ran(_))
}

async fn not_due(d: &Device, server: &TestServer) -> (Option<i64>, SyncDue) {
    match if_due(d, server).await.unwrap() {
        SyncIfDue::NotDue { next_at, why } => (next_at, why),
        other => panic!("expected not due, got {other:?}"),
    }
}

/// A local write the kernel marks as made at `at`, in unix milliseconds.
async fn write_at(d: &Device, title: &str, at: i64) {
    let pool = d.engine.storage().pool();
    let before: i64 = sqlx::query_scalar("SELECT COALESCE(max(seq), 0) FROM fongo_dirty")
        .fetch_one(pool)
        .await
        .unwrap();
    add_book(d, title).await;
    sqlx::query("UPDATE fongo_dirty SET at = ? WHERE seq > ?")
        .bind(at)
        .bind(before)
        .execute(pool)
        .await
        .unwrap();
}

/// A device that has synced once, automatically, at `at`.
async fn opened_and_synced(server: &TestServer, at: i64) -> Device {
    let d = device().await;
    add_book(&d, "Middlemarch").await;
    create(&d, server).await;
    set_clock(&d, at);
    assert!(ran(&d, server).await, "a sync is due at open");
    d
}

#[tokio::test]
async fn a_sync_is_due_at_open_and_not_again_while_nothing_waits() {
    let server = TestServer::default();
    let d = device().await;
    add_book(&d, "Middlemarch").await;
    create(&d, &server).await;
    let SyncIfDue::Ran(outcome) = if_due(&d, &server).await.unwrap() else {
        panic!("a sync is due at open");
    };
    assert!(outcome.sent);
    let (next, why) = not_due(&d, &server).await;
    assert_eq!(why, SyncDue::Idle, "the sync itself left nothing unsent");
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.next_at, next);
    assert!(schedule.automatic && !schedule.running);

    let d = reopen(d).await;
    assert!(ran(&d, &server).await, "due again at the next open");
    assert_eq!(not_due(&d, &server).await.1, SyncDue::Idle);
}

#[tokio::test]
async fn local_changes_are_due_once_they_settle() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;

    let edit = t + 1_000;
    write_at(&d, "Romola", edit).await;
    set_clock(&d, edit + ms(SETTLE) - 1_000);
    assert_eq!(
        not_due(&d, &server).await,
        (Some((edit + ms(SETTLE)) / 1000), SyncDue::LocalChanges)
    );
    set_clock(&d, edit + ms(SETTLE));
    let SyncIfDue::Ran(outcome) = if_due(&d, &server).await.unwrap() else {
        panic!("due once the edit settled");
    };
    assert!(outcome.sent);
    assert_eq!(not_due(&d, &server).await.1, SyncDue::Idle);
}

#[tokio::test]
async fn edits_that_go_on_are_sent_after_the_longest_wait() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;

    let first = t + 1_000;
    let mut at = first;
    let mut n = 0;
    while at < first + ms(MAX_WAIT) {
        write_at(&d, &format!("Romola, part {n}"), at).await;
        set_clock(&d, at + 10_000);
        assert_eq!(not_due(&d, &server).await.1, SyncDue::LocalChanges);
        at += 20_000;
        n += 1;
    }
    set_clock(&d, first + ms(MAX_WAIT));
    assert!(
        ran(&d, &server).await,
        "due at the longest wait though edits go on"
    );
}

#[tokio::test]
async fn an_idle_library_syncs_on_the_interval() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    set_clock(&d, t + ms(INTERVAL) - 1_000);
    assert_eq!(
        not_due(&d, &server).await,
        (Some((t + ms(INTERVAL)) / 1000), SyncDue::Idle)
    );
    set_clock(&d, t + ms(INTERVAL));
    assert!(ran(&d, &server).await);
}

async fn unreachable(d: &Device) -> crate::Result<SyncIfDue> {
    d.engine
        .sync_if_due_with(
            |_| -> crate::Result<TestServer> { Err(SyncError::Unreachable.into()) },
            Receiver::default(),
        )
        .await
}

#[tokio::test]
async fn failures_back_off_doubling_to_a_cap_and_a_success_resets() {
    let server = TestServer::default();
    let t = base();
    let d = device().await;
    create(&d, &server).await;
    set_clock(&d, t);
    let mut now = t;
    let mut waits = Vec::new();
    for _ in 0..8 {
        let failed = unreachable(&d).await;
        assert!(
            matches!(failed, Err(EngineError::Sync(SyncError::Unreachable))),
            "{failed:?}"
        );
        let schedule = d.engine.sync_schedule().await.unwrap();
        let backoff = schedule.backoff.expect("backing off");
        assert_eq!(schedule.why, Some(SyncDue::Retry));
        assert_eq!(schedule.next_at, Some((now + ms(backoff.delay)) / 1000));
        waits.push(backoff.delay.as_secs());
        set_clock(&d, now + ms(backoff.delay) - 1_000);
        assert_eq!(not_due(&d, &server).await.1, SyncDue::Retry);
        now += ms(backoff.delay);
        set_clock(&d, now);
    }
    assert_eq!(waits[0], FIRST_BACKOFF.as_secs());
    assert_eq!(waits, [30, 60, 120, 240, 480, 960, 1800, 1800]);
    assert_eq!(*waits.last().unwrap(), MAX_BACKOFF.as_secs());

    let d = reopen(d).await;
    set_clock(&d, now - 1_000);
    assert_eq!(
        not_due(&d, &server).await.1,
        SyncDue::Retry,
        "the back-off outlives a restart"
    );
    set_clock(&d, now);
    assert!(ran(&d, &server).await);
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.backoff, None);
    assert_eq!(schedule.why, Some(SyncDue::Idle));
}

#[tokio::test]
async fn a_temporary_refusal_backs_off() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    write_at(&d, "Romola", t + 1_000).await;
    server.refuse_appends(Some(RefusalCode::RateLimited));
    set_clock(&d, t + 1_000 + ms(SETTLE));
    assert!(if_due(&d, &server).await.is_err());
    assert_eq!(not_due(&d, &server).await.1, SyncDue::Retry);
    server.refuse_appends(None);
    set_clock(&d, t + 1_000 + ms(SETTLE) + ms(FIRST_BACKOFF));
    assert!(ran(&d, &server).await);
}

#[tokio::test]
async fn a_refusal_of_standing_stops_automatic_sync_until_one_asked_for_succeeds() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    write_at(&d, "Romola", t + 1_000).await;
    server.refuse_appends(Some(RefusalCode::NotEntitled));
    set_clock(&d, t + 1_000 + ms(SETTLE));
    assert!(matches!(
        if_due(&d, &server).await,
        Err(EngineError::Sync(SyncError::Lapsed))
    ));
    set_clock(&d, t + 10 * ms(INTERVAL));
    assert_eq!(not_due(&d, &server).await, (None, SyncDue::Stopped));
    let d = reopen(d).await;
    set_clock(&d, t + 10 * ms(INTERVAL));
    assert_eq!(not_due(&d, &server).await, (None, SyncDue::Stopped));
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.stopped_by, Some(SyncError::Lapsed));
    assert_eq!(schedule.next_at, None);

    server.refuse_appends(None);
    sync_with(&d, &server, Receiver::default()).await.unwrap();
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.stopped_by, None);
    assert_eq!(schedule.why, Some(SyncDue::Idle));
}

#[tokio::test]
async fn a_renewal_starts_automatic_sync_again() {
    let server = TestServer::default();
    server.offer_files(true);
    server.require_entitlement("bme1.renewal");
    let t = base();
    let d = device().await;
    d.engine
        .create_entitled_via(
            super::super::engine_tests::origin(),
            "Study",
            Some("bme1.renewal"),
            &server,
        )
        .await
        .unwrap();
    set_clock(&d, t);
    assert!(ran(&d, &server).await);
    server.lapse();
    write_at(&d, "Romola", t + 1_000).await;
    set_clock(&d, t + 1_000 + ms(SETTLE));
    assert!(if_due(&d, &server).await.is_err());
    assert_eq!(not_due(&d, &server).await.1, SyncDue::Stopped);
    let identity = d.engine.syncing().await.unwrap();
    d.engine
        .present_sync_entitlement_via(&identity, "bme1.renewal", &server)
        .await
        .unwrap();
    assert!(ran(&d, &server).await, "the local change waits no longer");
}

#[tokio::test]
async fn never_two_at_once() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    add_book(&a, "Romola").await;
    let a = reopen(a).await;
    server.hold_on("append");
    let running = async {
        server.held().await;
        let answer = if_due(&a, &server).await.unwrap();
        assert!(a.engine.sync_schedule().await.unwrap().running);
        server.release();
        answer
    };
    let manual = async { sync_with(&a, &server, Receiver::default()).await.unwrap() };
    let (sent, answer) = tokio::join!(manual, running);
    assert!(sent.sent);
    assert_eq!(answer, SyncIfDue::Running);
    sync_with(&b, &server, Receiver::default()).await.unwrap();
    assert_eq!(
        rows(&b, "SELECT title FROM books ORDER BY title").await,
        ["Middlemarch", "Romola"]
    );
}

#[tokio::test]
async fn off_means_never_due_and_the_setting_outlives_a_restart_but_not_leaving() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    d.engine.set_automatic_sync(false).await.unwrap();
    write_at(&d, "Romola", t + 1_000).await;
    set_clock(&d, t + 10 * ms(INTERVAL));
    assert_eq!(if_due(&d, &server).await.unwrap(), SyncIfDue::Off);
    let d = reopen(d).await;
    set_clock(&d, t + 10 * ms(INTERVAL));
    assert_eq!(if_due(&d, &server).await.unwrap(), SyncIfDue::Off);
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert!(!schedule.automatic);
    assert_eq!(schedule.next_at, None);
    assert!(
        sync_with(&d, &server, Receiver::default())
            .await
            .unwrap()
            .sent,
        "a sync asked for still runs"
    );

    d.engine.leave_sync_library().await.unwrap();
    assert!(!d.root.join(super::FILE_NAME).exists());
    assert!(matches!(
        d.engine.set_automatic_sync(true).await,
        Err(EngineError::Sync(SyncError::Off))
    ));
    assert_eq!(if_due(&d, &server).await.unwrap(), SyncIfDue::Off);
    let code = create(&d, &server).await;
    assert!(d.engine.sync_schedule().await.unwrap().automatic);
    let other = device().await;
    join(&other, &server, &code).await;
    assert!(other.engine.sync_schedule().await.unwrap().automatic);
}

/// A run dropped part-way, as a host that stops would drop it, leaves what was written here to
/// be sent by the next.
#[tokio::test]
async fn a_run_dropped_part_way_loses_nothing() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    add_book(&a, "Romola").await;
    let a = reopen(a).await;
    server.hold_on("append");
    tokio::select! {
        answer = if_due(&a, &server) => panic!("the held run finished: {answer:?}"),
        () = server.held() => {}
    }
    server.release();
    assert!(
        ran(&a, &server).await,
        "still due: the dropped run recorded nothing"
    );
    sync_with(&b, &server, Receiver::default()).await.unwrap();
    assert_eq!(
        rows(&b, "SELECT title FROM books ORDER BY title").await,
        ["Middlemarch", "Romola"]
    );
}

#[tokio::test]
async fn what_arrives_from_another_device_leaves_nothing_due() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    add_book(&b, "Romola").await;
    add_book(&b, "Silas Marner").await;
    sync_with(&b, &server, Receiver::default()).await.unwrap();
    let a = reopen(a).await;
    let SyncIfDue::Ran(outcome) = if_due(&a, &server).await.unwrap() else {
        panic!("due at open");
    };
    assert!(outcome.received);
    assert_eq!(not_due(&a, &server).await.1, SyncDue::Idle);
}
