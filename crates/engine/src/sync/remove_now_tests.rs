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
