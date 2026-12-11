//! When an automatic sync is due, with real engines syncing through [`TestServer`] and the
//! schedule's clock set by the test, so nothing sleeps.

use std::time::Duration;

use super::super::Receiver;
use super::super::engine_tests::{
    Device, add_book, add_note, create, device, join, reopen, rows, sync_with, synced_pair,
    too_long,
};
use super::super::test_server::{RefusalCode, TestServer};
use super::{
    FIRST_BACKOFF, INTERVAL, Kept, MAX_BACKOFF, MAX_WAIT, SETTLE, Stop, SyncDue, SyncIfDue,
    VERSION, next,
};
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
    server.refuse_appends(Some(RefusalCode::DeviceRemoved));
    set_clock(&d, t + 1_000 + ms(SETTLE));
    assert!(matches!(
        if_due(&d, &server).await,
        Err(EngineError::Sync(SyncError::DeviceRemoved))
    ));
    set_clock(&d, t + 10 * ms(INTERVAL));
    assert_eq!(not_due(&d, &server).await, (None, SyncDue::Stopped));
    let d = reopen(d).await;
    set_clock(&d, t + 10 * ms(INTERVAL));
    assert_eq!(not_due(&d, &server).await, (None, SyncDue::Stopped));
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.stopped_by, Some(SyncError::DeviceRemoved));
    assert_eq!(schedule.next_at, None);

    server.refuse_appends(None);
    sync_with(&d, &server, Receiver::default()).await.unwrap();
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.stopped_by, None);
    assert_eq!(schedule.why, Some(SyncDue::Idle));
}

/// A server that says it deleted the library stops automatic sync for good, as one that holds no
/// such library does, but says which it was, across a restart; what this device holds stays.
#[tokio::test]
async fn a_library_the_server_deleted_stops_automatic_sync_and_keeps_what_is_here() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    write_at(&d, "Romola", t + 1_000).await;
    server.refuse_appends(Some(RefusalCode::LibraryDeleted));
    set_clock(&d, t + 1_000 + ms(SETTLE));
    assert!(matches!(
        if_due(&d, &server).await,
        Err(EngineError::Sync(SyncError::LibraryDeleted))
    ));
    let d = reopen(d).await;
    set_clock(&d, t + 10 * ms(INTERVAL));
    assert_eq!(not_due(&d, &server).await, (None, SyncDue::Stopped));
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.stopped_by, Some(SyncError::LibraryDeleted));
    assert_eq!(schedule.next_at, None);
    let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM books ORDER BY title")
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(titles, ["Middlemarch", "Romola"]);
}

/// A deletion kept from before names its library, so it stops nothing for another: a schedule
/// left over from a library this device left does not hold the one it syncs with now.
#[tokio::test]
async fn a_deletion_kept_for_another_library_stops_nothing() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    write_at(&d, "Romola", t + 1_000).await;
    let stop = |library: String| {
        let mut kept = super::read(d.engine.data_dir());
        kept.stopped = Some(Stop::LibraryDeleted { library });
        super::write(d.engine.data_dir(), &kept).unwrap();
    };
    let here = d.engine.library_here().unwrap();
    stop(here.clone());
    assert_eq!(
        d.engine.sync_schedule().await.unwrap().stopped_by,
        Some(SyncError::LibraryDeleted)
    );
    stop("0".repeat(here.len()));
    assert_eq!(d.engine.sync_schedule().await.unwrap().stopped_by, None);
    set_clock(&d, t + 1_000 + ms(SETTLE) + ms(MAX_WAIT));
    let SyncIfDue::Ran(outcome) = if_due(&d, &server).await.unwrap() else {
        panic!("another library's deletion stops nothing");
    };
    assert!(outcome.sent);
    assert_eq!(super::read(d.engine.data_dir()).stopped, None);
}

/// A server that serves nothing of a lapsed library says so, apart from the read-only lapse:
/// automatic sync tries again on the slow timer, so a renewal made elsewhere is found.
#[tokio::test]
async fn a_library_the_server_stopped_serving_for_a_lapse_is_tried_again_on_the_slow_timer() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    write_at(&d, "Romola", t + 1_000).await;
    server.refuse_appends(Some(RefusalCode::LibraryLapsed));
    set_clock(&d, t + 1_000 + ms(SETTLE));
    assert!(matches!(
        if_due(&d, &server).await,
        Err(EngineError::Sync(SyncError::LibraryLapsed))
    ));
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!(schedule.stopped_by, Some(SyncError::LibraryLapsed));
    assert!(schedule.next_at.is_some(), "{schedule:?}");
    server.refuse_appends(None);
    set_clock(&d, t + 1_000 + ms(SETTLE) + ms(INTERVAL) + 1_000);
    assert!(ran(&d, &server).await);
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

#[test]
fn the_defaults_are_as_decided() {
    assert_eq!(SETTLE, Duration::from_secs(30));
    assert_eq!(MAX_WAIT, Duration::from_secs(300));
    assert_eq!(INTERVAL, Duration::from_secs(900));
    assert_eq!(FIRST_BACKOFF, Duration::from_secs(30));
    assert_eq!(MAX_BACKOFF, Duration::from_secs(1800));
}

/// No clock is set: the write is a real one, timed by the kernel's capture.
#[tokio::test]
async fn a_real_write_is_due_once_it_settles() {
    let server = TestServer::default();
    let d = device().await;
    create(&d, &server).await;
    assert!(ran(&d, &server).await);
    add_book(&d, "Romola").await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let now = i64::try_from(now).unwrap();
    let (next_at, why) = not_due(&d, &server).await;
    assert_eq!(why, SyncDue::LocalChanges);
    let next_at = next_at.unwrap();
    assert!(
        (now + 28..=now + 31).contains(&next_at),
        "{next_at} vs {now}"
    );
}

#[tokio::test]
async fn a_sync_in_another_process_answers_running() {
    let server = TestServer::default();
    let d = device().await;
    create(&d, &server).await;
    let other = super::super::session::SyncLock::take(d.engine.data_dir()).unwrap();
    assert_eq!(if_due(&d, &server).await.unwrap(), SyncIfDue::Running);
    drop(other);
    assert!(ran(&d, &server).await);
}

#[tokio::test]
async fn a_clock_set_back_neither_delays_the_next_sync_nor_hides_edits() {
    let server = TestServer::default();
    let t = base();
    let d = opened_and_synced(&server, t).await;
    let back = t - 2 * 3_600_000;
    set_clock(&d, back);
    let (next_at, why) = not_due(&d, &server).await;
    assert_eq!(
        (next_at, why),
        (Some((back + ms(INTERVAL)) / 1000), SyncDue::Idle)
    );
    write_at(&d, "Romola", back + 1_000).await;
    set_clock(&d, back + 1_000);
    assert_eq!(
        not_due(&d, &server).await,
        (
            Some((back + 1_000 + ms(SETTLE)) / 1000),
            SyncDue::LocalChanges
        )
    );
    set_clock(&d, back + 1_000 + ms(SETTLE));
    assert!(ran(&d, &server).await);
}

/// A lapse, then a sync asked for that fails another way, then a renewal: automatic syncs start
/// again at once and stay on schedule, also after a restart.
#[tokio::test]
async fn a_renewal_after_other_failures_leaves_no_back_off_behind() {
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
    let failed = d
        .engine
        .sync_now_with(
            |_| -> crate::Result<TestServer> { Err(SyncError::Unreachable.into()) },
            Receiver::default(),
        )
        .await;
    assert!(failed.is_err());
    let identity = d.engine.syncing().await.unwrap();
    d.engine
        .present_sync_entitlement_via(&identity, "bme1.renewal", &server)
        .await
        .unwrap();
    let schedule = d.engine.sync_schedule().await.unwrap();
    assert_eq!((schedule.stopped_by, schedule.backoff), (None, None));
    set_clock(&d, t + 3_600_000);
    assert!(ran(&d, &server).await);
    set_clock(&d, t + 5 * 3_600_000);
    assert!(ran(&d, &server).await, "idle syncs follow");
    let d = reopen(d).await;
    set_clock(&d, t + 100 * 3_600_000);
    assert!(ran(&d, &server).await);
    set_clock(&d, t + 100 * 3_600_000 + ms(INTERVAL));
    assert!(ran(&d, &server).await);
}

/// A failure counted with no time it ended, as a file written by hand might hold, is due now.
#[test]
fn a_back_off_with_no_end_is_due_now() {
    let kept = Kept {
        failures: 3,
        ..Kept::default()
    };
    let n = next(&kept, true, None, 1_000);
    assert_eq!((n.at, n.why), (Some(1_000), SyncDue::Retry));
}

/// A lapse stops every device, and any one may renew: the others check again on the interval,
/// and the stop goes once a check succeeds.
#[tokio::test]
async fn a_lapse_renewed_on_another_device_ends_here_within_the_interval() {
    let server = TestServer::default();
    server.offer_files(true);
    server.require_entitlement("bme1.renewal");
    let t = base();
    let (a, b) = (device().await, device().await);
    let code = a
        .engine
        .create_entitled_via(
            super::super::engine_tests::origin(),
            "Study",
            Some("bme1.renewal"),
            &server,
        )
        .await
        .unwrap();
    join(&b, &server, &code).await;
    for d in [&a, &b] {
        set_clock(d, t);
        assert!(ran(d, &server).await);
    }
    server.lapse();
    write_at(&a, "Romola", t + 1_000).await;
    write_at(&b, "Silas Marner", t + 1_000).await;
    let refused = t + 1_000 + ms(SETTLE);
    for d in [&a, &b] {
        set_clock(d, refused);
        assert!(matches!(
            if_due(d, &server).await,
            Err(EngineError::Sync(SyncError::Lapsed))
        ));
        assert_eq!(
            d.engine.sync_schedule().await.unwrap().stopped_by,
            Some(SyncError::Lapsed)
        );
    }
    let identity = a.engine.syncing().await.unwrap();
    a.engine
        .present_sync_entitlement_via(&identity, "bme1.renewal", &server)
        .await
        .unwrap();

    set_clock(&b, refused + ms(INTERVAL) - 1_000);
    assert_eq!(
        not_due(&b, &server).await,
        (Some((refused + ms(INTERVAL)) / 1000), SyncDue::Stopped)
    );
    set_clock(&b, refused + ms(INTERVAL));
    let SyncIfDue::Ran(outcome) = if_due(&b, &server).await.unwrap() else {
        panic!("the check after the interval runs");
    };
    assert!(outcome.sent);
    assert_eq!(b.engine.sync_schedule().await.unwrap().stopped_by, None);
}

/// A device that needed an update is stopped until it runs another version.
#[test]
fn a_stop_for_an_update_ends_with_the_update() {
    let stopped = |version: &str| Kept {
        ended_at: Some(0),
        stopped: Some(Stop::NeedsUpdate {
            version: version.into(),
        }),
        ..Kept::default()
    };
    let n = next(&stopped(VERSION), true, None, 1_000);
    assert_eq!((n.at, n.why), (None, SyncDue::Stopped));
    assert!(stopped(VERSION).stop().is_some());
    let n = next(&stopped("0.0.0-earlier"), false, None, 1_000);
    assert_eq!((n.at, n.why), (Some(1_000), SyncDue::Open));
    assert!(stopped("0.0.0-earlier").stop().is_none());
}

/// A row held back for its size stays unsent, and is no local change waiting: after the sync
/// that held it, the next is due on the interval alone, and so after the sync due at the next
/// open, which holds it again.
#[tokio::test]
async fn a_row_held_for_its_size_keeps_no_sync_due() {
    let server = TestServer::default();
    server.max_batch_bytes(8 << 10);
    let t = base();
    let d = opened_and_synced(&server, t).await;
    let pool = d.engine.storage().pool();
    let before: i64 = sqlx::query_scalar("SELECT COALESCE(max(seq), 0) FROM fongo_dirty")
        .fetch_one(pool)
        .await
        .unwrap();
    let book = add_book(&d, "Romola").await;
    add_note(&d, Some(book), "Romola/proem.md", &too_long()).await;
    sqlx::query("UPDATE fongo_dirty SET at = ? WHERE seq > ?")
        .bind(t + 1_000)
        .bind(before)
        .execute(pool)
        .await
        .unwrap();
    let ran_at = t + 1_000 + ms(SETTLE);
    set_clock(&d, ran_at);
    let SyncIfDue::Ran(outcome) = if_due(&d, &server).await.unwrap() else {
        panic!("the local changes are due");
    };
    assert!(outcome.sent);
    assert_eq!(outcome.too_large.len(), 1, "{outcome:?}");
    let idle = (Some((ran_at + ms(INTERVAL)) / 1000), SyncDue::Idle);
    set_clock(&d, ran_at + ms(SETTLE) + ms(MAX_WAIT));
    assert_eq!(not_due(&d, &server).await, idle);
    let d = reopen(d).await;
    let opened_at = ran_at + ms(SETTLE) + ms(MAX_WAIT);
    set_clock(&d, opened_at);
    let SyncIfDue::Ran(outcome) = if_due(&d, &server).await.unwrap() else {
        panic!("a sync is due at open");
    };
    assert_eq!(outcome.too_large.len(), 1, "{outcome:?}");
    set_clock(&d, opened_at + ms(SETTLE) + ms(MAX_WAIT));
    assert_eq!(
        not_due(&d, &server).await,
        (Some((opened_at + ms(INTERVAL)) / 1000), SyncDue::Idle)
    );
    assert_eq!(d.engine.sync_rows_too_large().await.unwrap().len(), 1);
}
