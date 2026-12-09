//! Asking for a book to go for good now, and what ends that ask, between real engines through
//! [`TestServer`], each device with its own clock for removals.

use super::removed_for_good_tests::{
    DAY, Device, book_on, library, middlemarch, pass, scalar, sync,
};
use super::test_server::TestServer;
use crate::{EngineError, RemovedNow, SyncError};

/// Middlemarch, added on the first device and synced to every device; its id there.
async fn shared(server: &TestServer, devices: &[Device]) -> i64 {
    let id = devices[0]
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    for d in devices {
        sync(d, server).await;
    }
    id
}

/// Removes `d`'s Middlemarch and syncs, so every device that syncs next has it in Recently
/// deleted.
async fn removed_everywhere(server: &TestServer, devices: &[Device]) {
    let d = &devices[0];
    d.engine
        .remove_book(book_on(d).await.unwrap())
        .await
        .unwrap();
    for d in devices {
        sync(d, server).await;
    }
}

/// `d` asks for its Middlemarch to go for good now while the sync that has to come first
/// cannot be had: it waits, asked to go.
async fn asked_without_a_sync(d: &Device) {
    let done = d
        .engine
        .delete_book_via(book_on(d).await.unwrap(), |_| {
            Err::<TestServer, _>(EngineError::Sync(SyncError::Unreachable))
        })
        .await
        .unwrap();
    assert_eq!(done, RemovedNow::AfterSync);
    assert_eq!(asks(d).await, 1);
    let listed = d.engine.removed_books().await.unwrap();
    assert!(listed[0].now_asked, "{listed:?}");
    assert!(listed[0].goes_after <= d.engine.removal_now());
}

async fn asks(d: &Device) -> i64 {
    scalar(d, "SELECT count(*) FROM book_removals WHERE now_asked = 1").await
}

/// Middlemarch is in Recently deleted on `d`, asked to go by nobody, with its 30 days begun just
/// now on `d`'s clock.
async fn waits_thirty_days(d: &Device) {
    let id = book_on(d).await.expect("the book is still here");
    let removed = d
        .engine
        .book_removal(id)
        .await
        .unwrap()
        .expect("in Recently deleted");
    assert_eq!(asks(d).await, 0);
    assert!(!removed.now_asked);
    assert!(
        removed.goes_after >= d.engine.removal_now() + 30 * DAY - 60,
        "{removed:?}"
    );
}

/// Middlemarch is in the library on `d`, and nothing of a removal waits for it.
async fn simply_in_the_library(d: &Device) {
    let id = book_on(d).await.expect("the book is still here");
    assert!(d.engine.book_removal(id).await.unwrap().is_none());
    assert!(d.engine.removed_books().await.unwrap().is_empty());
    assert_eq!(scalar(d, "SELECT count(*) FROM book_removals").await, 0);
}

#[tokio::test]
async fn a_book_removed_again_after_a_restore_waits_thirty_days_with_no_ask() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    asked_without_a_sync(a).await;
    let id = book_on(a).await.unwrap();
    assert!(a.engine.restore_book(id).await.unwrap());
    a.engine.remove_book(id).await.unwrap();
    waits_thirty_days(a).await;

    assert!(sync(a, &server).await.removed_for_good.is_empty());
    sync(b, &server).await;
    for d in [a, b] {
        waits_thirty_days(d).await;
    }
    pass(a, 29);
    assert!(sync(a, &server).await.removed_for_good.is_empty());
    assert!(book_on(a).await.is_some());
    pass(a, 1);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
}

/// The ask is made on A; B restores the book and removes it again, syncing in between or not.
async fn restored_and_removed_elsewhere(synced_between: bool) {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    asked_without_a_sync(a).await;

    let on_b = book_on(b).await.unwrap();
    assert!(b.engine.restore_book(on_b).await.unwrap());
    if synced_between {
        sync(b, &server).await;
    }
    // Removed at another second than the first time, as a reader's second removal always is.
    pass(b, 1);
    b.engine.remove_book(on_b).await.unwrap();
    sync(b, &server).await;

    let outcome = sync(a, &server).await;
    assert!(outcome.removed_for_good.is_empty(), "{outcome:?}");
    waits_thirty_days(a).await;
    pass(a, 29);
    assert!(sync(a, &server).await.removed_for_good.is_empty());
    assert!(book_on(a).await.is_some());
    sync(b, &server).await;
    assert!(book_on(b).await.is_some());
}

#[tokio::test]
async fn a_restore_and_a_new_removal_from_another_device_end_the_ask_made_here() {
    restored_and_removed_elsewhere(false).await;
}

#[tokio::test]
async fn the_same_when_the_restore_and_the_new_removal_arrive_in_separate_syncs() {
    restored_and_removed_elsewhere(true).await;
}

/// As [`restored_and_removed_elsewhere`], with B's second removal stamped with the very second
/// of the first: A sees no time change, only another removal's token.
async fn restored_and_removed_elsewhere_in_the_same_second(synced_between: bool) {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    asked_without_a_sync(a).await;
    let first: i64 = scalar(a, "SELECT removed_at FROM books").await;

    let on_b = book_on(b).await.unwrap();
    assert!(b.engine.restore_book(on_b).await.unwrap());
    if synced_between {
        sync(b, &server).await;
    }
    b.engine.remove_book(on_b).await.unwrap();
    sqlx::query("UPDATE books SET removed_at = ? WHERE id = ?")
        .bind(first)
        .bind(on_b)
        .execute(b.engine.storage().pool())
        .await
        .unwrap();
    sync(b, &server).await;

    let outcome = sync(a, &server).await;
    assert!(outcome.removed_for_good.is_empty(), "{outcome:?}");
    assert_eq!(scalar(a, "SELECT removed_at FROM books").await, first);
    waits_thirty_days(a).await;
    pass(a, 29);
    assert!(sync(a, &server).await.removed_for_good.is_empty());
    assert!(book_on(a).await.is_some());
    sync(b, &server).await;
    assert!(book_on(b).await.is_some());
}

#[tokio::test]
async fn a_new_removal_in_the_same_second_as_the_first_ends_the_ask_made_here() {
    restored_and_removed_elsewhere_in_the_same_second(false).await;
}

#[tokio::test]
async fn the_same_when_the_restore_was_synced_before_the_removal_in_that_second() {
    restored_and_removed_elsewhere_in_the_same_second(true).await;
}

#[tokio::test]
async fn an_ask_made_on_another_device_ends_with_a_restore_made_here() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    asked_without_a_sync(b).await;

    let on_a = book_on(a).await.unwrap();
    assert!(a.engine.restore_book(on_a).await.unwrap());
    sync(a, &server).await;
    assert!(sync(b, &server).await.removed_for_good.is_empty());
    simply_in_the_library(b).await;
    // The reader on B removes it again, expecting 30 days.
    b.engine
        .remove_book(book_on(b).await.unwrap())
        .await
        .unwrap();
    waits_thirty_days(b).await;
    assert!(sync(b, &server).await.removed_for_good.is_empty());
    sync(a, &server).await;
    for d in [a, b] {
        waits_thirty_days(d).await;
    }
}

#[tokio::test]
async fn a_book_restored_after_an_ask_is_simply_in_the_library() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    asked_without_a_sync(a).await;
    assert!(
        a.engine
            .restore_book(book_on(a).await.unwrap())
            .await
            .unwrap()
    );
    simply_in_the_library(a).await;
    for d in [a, b, a] {
        assert!(sync(d, &server).await.removed_for_good.is_empty());
        simply_in_the_library(d).await;
    }
    pass(a, 31);
    pass(b, 31);
    for d in [a, b] {
        assert!(sync(d, &server).await.removed_for_good.is_empty());
        simply_in_the_library(d).await;
    }
}

#[tokio::test]
async fn a_book_restored_elsewhere_after_an_ask_is_simply_in_the_library() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    asked_without_a_sync(a).await;
    assert!(
        b.engine
            .restore_book(book_on(b).await.unwrap())
            .await
            .unwrap()
    );
    sync(b, &server).await;
    assert!(sync(a, &server).await.removed_for_good.is_empty());
    simply_in_the_library(a).await;
    pass(a, 31);
    assert!(sync(a, &server).await.removed_for_good.is_empty());
    simply_in_the_library(a).await;
}

/// What `d`'s confirm of "remove now" on its Middlemarch in Recently deleted did.
async fn confirmed(d: &Device, server: &TestServer) -> crate::Result<RemovedNow> {
    d.engine
        .remove_for_good_via(book_on(d).await.unwrap(), |_| Ok(server.clone()))
        .await
}

#[tokio::test]
async fn remove_for_good_refuses_a_book_never_removed_and_changes_nothing() {
    let (server, devices) = library(2).await;
    let a = &devices[0];
    let id = shared(&server, &devices).await;
    let log = server.log_len();
    let requests = server.requests();
    let refused = confirmed(a, &server).await;
    assert!(
        matches!(refused, Err(EngineError::InLibrary { book_id }) if book_id == id),
        "{refused:?}"
    );
    assert_eq!(server.requests(), requests, "no sync was run");
    assert_eq!(server.log_len(), log);
    simply_in_the_library(a).await;
    assert!(a.engine.removal_notices().await.unwrap().is_empty());
    assert!(matches!(
        a.engine
            .remove_for_good_via(id + 100, |_| Ok(server.clone()))
            .await,
        Err(EngineError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_restore_that_arrived_before_the_confirm_is_refused_and_kept() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    // A shows Middlemarch in Recently deleted; B restores it, and a sync in the background
    // brings the restore to A before the reader there confirms.
    assert!(
        b.engine
            .restore_book(book_on(b).await.unwrap())
            .await
            .unwrap()
    );
    sync(b, &server).await;
    sync(a, &server).await;
    let refused = confirmed(a, &server).await;
    assert!(
        matches!(refused, Err(EngineError::InLibrary { .. })),
        "{refused:?}"
    );
    simply_in_the_library(a).await;
    for d in [a, b] {
        sync(d, &server).await;
        simply_in_the_library(d).await;
    }
}

#[tokio::test]
async fn a_restore_made_after_the_confirm_loses_to_the_removal() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    assert_eq!(confirmed(a, &server).await.unwrap(), RemovedNow::Removed);
    assert!(book_on(a).await.is_none());
    // B restores the book before it hears of the removal; the removal reached the server first.
    assert!(
        b.engine
            .restore_book(book_on(b).await.unwrap())
            .await
            .unwrap()
    );
    let outcome = sync(b, &server).await;
    assert_eq!(outcome.removed_elsewhere.len(), 1, "{outcome:?}");
    assert!(book_on(b).await.is_none());
}

#[tokio::test]
async fn a_restore_arriving_in_the_sync_before_the_removal_keeps_the_book() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    // B's restore is on the server, but A has not synced since.
    assert!(
        b.engine
            .restore_book(book_on(b).await.unwrap())
            .await
            .unwrap()
    );
    sync(b, &server).await;
    assert_eq!(
        confirmed(a, &server).await.unwrap(),
        RemovedNow::RestoredElsewhere
    );
    simply_in_the_library(a).await;
    pass(a, 31);
    for d in [a, b] {
        assert!(sync(d, &server).await.removed_for_good.is_empty());
        simply_in_the_library(d).await;
    }
}

#[tokio::test]
async fn remove_for_good_removes_a_book_in_recently_deleted_on_every_device() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    shared(&server, &devices).await;
    removed_everywhere(&server, &devices).await;
    assert_eq!(confirmed(a, &server).await.unwrap(), RemovedNow::Removed);
    sync(b, &server).await;
    for d in [a, b] {
        assert!(book_on(d).await.is_none());
    }
}

#[tokio::test]
async fn in_a_library_that_does_not_sync_only_a_book_in_recently_deleted_goes() {
    let d = super::removed_for_good_tests::device().await;
    let id = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    assert!(matches!(
        d.engine.remove_for_good(id).await,
        Err(EngineError::InLibrary { .. })
    ));
    simply_in_the_library(&d).await;
    d.engine.remove_book(id).await.unwrap();
    assert_eq!(
        d.engine.remove_for_good(id).await.unwrap(),
        RemovedNow::Removed
    );
    assert!(book_on(&d).await.is_none());
}
