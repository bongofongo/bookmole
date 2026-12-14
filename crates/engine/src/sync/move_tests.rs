//! Moving to a synced library made anew, with real engines syncing through [`TestServer`]: the
//! server deletes the library the devices synced with, one device remakes it, the others follow.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use fongo_sync_client::Credentials;
use fongo_sync_client::protocol::LibraryId;

use super::engine_tests::{
    Device, add_book, add_note, converge, create, device, highlight, join, origin, reopen, rows,
    sync, sync_with,
};
use super::identity::{Identity, NEXT_FILE_NAME, Purpose, Registration, Stored};
use super::keychain::{KeychainError, MemoryKeychain};
use super::moving::MoveStop;
use super::test_server::{RefusalCode, TestServer};
use super::{Receiver, SyncError};
use crate::error::EngineError;
use crate::{Engine, EngineConfig, RecoveryCode};

const TITLES: &str = "SELECT title FROM books ORDER BY title";
const PASSAGES: &str = "SELECT b.title FROM highlights h JOIN books b ON b.id = h.book_id \
                        ORDER BY b.title";
const NOTES: &str = "SELECT body FROM note_bodies ORDER BY body";

fn library(d: &Device) -> LibraryId {
    let hex = d.engine.library_here().expect("the device syncs");
    LibraryId::from_hex(&hex).unwrap()
}

/// The library a move stopped part-way stored for the device to go to.
async fn next_library(d: &Device) -> LibraryId {
    match d.engine.next_identities().read().await.unwrap() {
        Stored::Found(identity) => identity.credentials.library_id(),
        _ => panic!("no library is stored to move to"),
    }
}

/// The server deletes the library `d` syncs with.
fn delete_library(server: &TestServer, d: &Device) {
    server.refuse_library(Some((library(d), RefusalCode::LibraryDeleted)));
}

/// The library `d` syncs with as its status names it, or nothing.
fn seen(d: &Device) -> String {
    d.engine.library_here().unwrap_or_default()
}

async fn remade(d: &Device, server: &TestServer) -> crate::Result<RecoveryCode> {
    d.engine
        .remake_sync_library_via(origin(), "Study", &seen(d), None, server)
        .await
}

async fn remake(d: &Device, server: &TestServer) -> RecoveryCode {
    remade(d, server).await.unwrap()
}

async fn followed(d: &Device, server: &TestServer, code: &str) -> crate::Result<()> {
    d.engine
        .follow_sync_library_via(origin(), code, "Reading chair", &seen(d), server)
        .await
}

async fn follow(d: &Device, server: &TestServer, code: &RecoveryCode) {
    followed(d, server, code.as_str()).await.unwrap();
}

/// Drives `asked` until the server holds `libraries` libraries, then drops it: the create was
/// carried out, and its answer, lost, never comes.
pub(super) async fn until_made<T: std::fmt::Debug>(
    asked: impl std::future::Future<Output = T>,
    server: &TestServer,
    libraries: usize,
) {
    let made = async {
        while server.libraries().len() < libraries {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        got = asked => panic!("ended before the create was carried out: {got:?}"),
        () = made => {}
    }
}

async fn stopped_at(d: &Device, server: &TestServer, stop: MoveStop) {
    d.engine.sync.held.lock().await.stop_move = Some(stop);
    let stopped = remade(d, server).await;
    assert!(
        matches!(stopped, Err(EngineError::Sync(SyncError::Interrupted))),
        "{stopped:?}"
    );
    d.engine.sync.held.lock().await.stop_move = None;
}

fn deleted(got: crate::Result<crate::SyncOutcome>) {
    assert!(
        matches!(got, Err(EngineError::Sync(SyncError::LibraryDeleted))),
        "{got:?}"
    );
}

fn refused_with(got: &crate::Result<impl std::fmt::Debug>, want: &SyncError) {
    assert!(
        matches!(got, Err(EngineError::Sync(e)) if e == want),
        "{got:?}, not {want:?}"
    );
}

/// Two devices syncing one book, with `a`'s secrets in a keychain in memory.
async fn keyed_pair(server: &TestServer) -> (Device, Device, Arc<MemoryKeychain>) {
    let (a, b) = (device().await, device().await);
    let keychain = Arc::new(MemoryKeychain::default());
    *a.engine.sync.keychain.write().unwrap() = Some(keychain.clone());
    add_book(&a, "Middlemarch").await;
    let code = create(&a, server).await;
    join(&b, server, &code).await;
    converge(&[&a, &b], server).await;
    (a, b, keychain)
}

async fn synced_pair(server: &TestServer) -> (Device, Device) {
    let (a, b) = (device().await, device().await);
    let middlemarch = add_book(&a, "Middlemarch").await;
    highlight(&a, middlemarch).await;
    let code = create(&a, server).await;
    join(&b, server, &code).await;
    converge(&[&a, &b], server).await;
    (a, b)
}

#[tokio::test]
async fn devices_that_move_to_a_library_made_anew_keep_one_copy_of_each_row() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let from = library(&a);
    delete_library(&server, &a);
    // Neither reaches the deleted library: each holds a book the other lacks.
    add_book(&a, "Felix Holt").await;
    deleted(sync_with(&a, &server, Receiver::default()).await);
    add_book(&b, "Romola").await;
    deleted(sync_with(&b, &server, Receiver::default()).await);

    let code = remake(&a, &server).await;
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;

    for d in [&a, &b] {
        assert_ne!(library(d), from);
        assert_eq!(library(d), library(&a));
        assert_eq!(
            rows(d, TITLES).await,
            ["Felix Holt", "Middlemarch", "Romola"]
        );
        assert_eq!(rows(d, PASSAGES).await, ["Middlemarch"]);
    }
    assert!(!a.root.join(super::identity::NEXT_FILE_NAME).exists());
    assert!(!b.root.join(super::identity::NEXT_FILE_NAME).exists());
}

#[tokio::test]
async fn three_devices_that_move_with_delivery_repeated_and_late_keep_one_copy_of_each_row() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    add_book(&a, "Middlemarch").await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    // a's book reaches the old library, which c never reads; b's and c's own never leave.
    add_book(&a, "Adam Bede").await;
    assert!(sync(&a, &server).await.sent);
    add_book(&b, "Romola").await;
    add_note(
        &c,
        None,
        "Daniel Deronda.md",
        "Gwendolen at the roulette table",
    )
    .await;
    delete_library(&server, &a);

    let code = remake(&a, &server).await;
    assert!(sync(&a, &server).await.sent);
    server.repeat_last(3);
    // b's reads stop at a's first envelope, so its own lands after ones it has not read.
    server.lag_reads(Some(1));
    follow(&b, &server, &code).await;
    assert!(sync(&b, &server).await.sent);
    server.lag_reads(None);
    server.repeat_last(2);
    follow(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;

    for d in [&a, &b, &c] {
        assert_eq!(library(d), library(&a));
        assert_eq!(
            rows(d, TITLES).await,
            ["Adam Bede", "Middlemarch", "Romola"]
        );
        assert_eq!(rows(d, NOTES).await, ["Gwendolen at the roulette table"]);
    }
}

/// A move that stops before it commits leaves the device syncing with the library it moves from,
/// so nothing reaches the new one; making it again finishes it with the same library, and the
/// rows the old library took reach the device that follows.
#[tokio::test]
async fn a_move_stopped_before_it_commits_syncs_nothing_with_the_new_library() {
    for stop in [MoveStop::Registered, MoveStop::InsideMove] {
        let server = TestServer::default();
        let (a, b) = synced_pair(&server).await;
        let from = library(&a);
        // The old library took this book from a, and b never read it.
        add_book(&a, "Felix Holt").await;
        assert!(sync(&a, &server).await.sent);
        delete_library(&server, &a);

        stopped_at(&a, &server, stop).await;
        let to = next_library(&a).await;
        let log = server.log_len();
        let a = reopen(a).await;
        assert_eq!(library(&a), from, "{stop:?}");
        deleted(sync_with(&a, &server, Receiver::default()).await);
        assert_eq!(
            server.log_len(),
            log,
            "{stop:?}: the new library was synced"
        );

        let code = remake(&a, &server).await;
        assert_eq!(library(&a), to, "{stop:?}");
        follow(&b, &server, &code).await;
        converge(&[&a, &b], &server).await;
        for d in [&a, &b] {
            assert_eq!(
                rows(d, TITLES).await,
                ["Felix Holt", "Middlemarch"],
                "{stop:?}"
            );
            assert_eq!(rows(d, PASSAGES).await, ["Middlemarch"], "{stop:?}");
        }
    }
}

/// A move that committed and stopped before the switch leaves the old library refused by the
/// kernel; the next sync, after a restart, finishes the switch and syncs the new library.
#[tokio::test]
async fn a_move_that_stopped_after_it_committed_is_finished_by_the_next_sync() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let from = library(&a);
    add_book(&a, "Felix Holt").await;
    assert!(sync(&a, &server).await.sent);
    delete_library(&server, &a);

    stopped_at(&a, &server, MoveStop::Moved).await;
    let to = next_library(&a).await;
    let a = reopen(a).await;
    assert_eq!(library(&a), from);
    assert!(sync(&a, &server).await.sent);
    assert_eq!(library(&a), to);
    assert!(!a.root.join(super::identity::NEXT_FILE_NAME).exists());

    let code = a.engine.sync_recovery_code().await.unwrap();
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(rows(d, TITLES).await, ["Felix Holt", "Middlemarch"]);
        assert_eq!(rows(d, PASSAGES).await, ["Middlemarch"]);
    }
}

#[tokio::test]
async fn following_the_library_a_device_syncs_with_moves_nothing() {
    let server = TestServer::default();
    let a = device().await;
    let code = create(&a, &server).await;
    let got = followed(&a, &server, code.as_str()).await;
    assert!(
        matches!(got, Err(EngineError::Sync(SyncError::AlreadyOn))),
        "{got:?}"
    );

    let off = device().await;
    let got = remade(&off, &server).await;
    assert!(
        matches!(got, Err(EngineError::Sync(SyncError::Off))),
        "{got:?}"
    );
}

/// A book asked to go waits while the server's deletion stops the schedule, and goes after the
/// first sync once the device moved, on the device that follows too.
#[tokio::test]
async fn a_book_asked_to_go_in_a_deleted_library_goes_after_the_first_sync_once_moved() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let romola = add_book(&a, "Romola").await;
    converge(&[&a, &b], &server).await;
    delete_library(&server, &a);
    let done = a
        .engine
        .delete_book_via(romola, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert_eq!(done, crate::RemovedNow::AfterSync);
    assert_eq!(
        a.engine.sync_schedule().await.unwrap().stopped_by,
        Some(SyncError::LibraryDeleted)
    );

    let code = remake(&a, &server).await;
    assert_eq!(a.engine.sync_schedule().await.unwrap().stopped_by, None);
    sync(&a, &server).await;
    assert!(a.engine.storage().get_book(romola).await.unwrap().is_none());
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(rows(d, TITLES).await, ["Middlemarch"]);
    }
}

fn unfinished(got: crate::Result<crate::SyncOutcome>) {
    assert!(
        matches!(got, Err(EngineError::Sync(SyncError::MoveUnfinished))),
        "{got:?}"
    );
}

/// The kernel moves `d`'s database to `to`, as a move whose credentials never reached this
/// device would have.
async fn moved_elsewhere(d: &Device, to: LibraryId) {
    let from = library(d);
    let mut conn = d.engine.storage().pool().acquire().await.unwrap();
    fongo_sync_client::move_to_library(&mut conn, &super::replica().unwrap(), from, to)
        .await
        .unwrap();
}

/// Credentials stored for a library other than the one the database moved to, unreadable ones,
/// and none at all are never taken up: the sync stops with a refusal and nothing changes.
#[tokio::test]
async fn a_move_finished_only_with_the_credentials_of_the_library_moved_to() {
    let server = TestServer::default();
    let (a, _b) = synced_pair(&server).await;
    let from = library(&a);
    delete_library(&server, &a);
    stopped_at(&a, &server, MoveStop::Registered).await;
    let stored = next_library(&a).await;
    let a = reopen(a).await;
    moved_elsewhere(&a, LibraryId([9; 16])).await;
    let next = a.root.join(super::identity::NEXT_FILE_NAME);

    unfinished(sync_with(&a, &server, Receiver::default()).await);
    assert_eq!(library(&a), from);
    assert_eq!(next_library(&a).await, stored);
    std::fs::write(&next, b"not an identity").unwrap();
    unfinished(sync_with(&a, &server, Receiver::default()).await);
    assert_eq!(library(&a), from);
    std::fs::remove_file(&next).unwrap();
    unfinished(sync_with(&a, &server, Receiver::default()).await);
    assert_eq!(library(&a), from);
}

/// A move that committed and lost the credentials it stored is finished by following the new
/// library with its recovery code.
#[tokio::test]
async fn a_move_that_lost_its_credentials_is_finished_by_following_the_new_library() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    add_book(&a, "Felix Holt").await;
    assert!(sync(&a, &server).await.sent);
    delete_library(&server, &a);
    stopped_at(&a, &server, MoveStop::Moved).await;
    let code = match a.engine.next_identities().read().await.unwrap() {
        Stored::Found(identity) => identity.credentials.recovery_code(),
        _ => panic!("no library is stored to move to"),
    };
    let to = next_library(&a).await;
    std::fs::remove_file(a.root.join(super::identity::NEXT_FILE_NAME)).unwrap();
    let a = reopen(a).await;
    unfinished(sync_with(&a, &server, Receiver::default()).await);

    followed(&a, &server, &code).await.unwrap();
    assert_eq!(library(&a), to);
    followed(&b, &server, &code).await.unwrap();
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(rows(d, TITLES).await, ["Felix Holt", "Middlemarch"]);
    }
}

#[tokio::test]
async fn leaving_drops_the_credentials_a_stopped_move_stored() {
    let server = TestServer::default();
    let (a, _b) = synced_pair(&server).await;
    delete_library(&server, &a);
    stopped_at(&a, &server, MoveStop::Registered).await;
    let next = a.root.join(super::identity::NEXT_FILE_NAME);
    assert!(next.exists());
    a.engine.leave_sync_library().await.unwrap();
    assert!(!next.exists());
}

/// The keychain item of the library moved from that cannot be removed stays, and the move and
/// the sync that finishes it succeed all the same; it is listed as left over, and a later sync
/// removes it. So is one a leave could not remove, which a later create removes.
#[tokio::test]
async fn a_keychain_that_keeps_the_old_item_fails_no_move() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let keychain = Arc::new(MemoryKeychain::default());
    *a.engine.sync.keychain.write().unwrap() = Some(keychain.clone());
    add_book(&a, "Middlemarch").await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    let old = keychain.names();
    assert_eq!(old.len(), 1);
    delete_library(&server, &a);

    stopped_at(&a, &server, MoveStop::Moved).await;
    keychain.refuse_deletes.store(true, Ordering::Relaxed);
    assert!(sync(&a, &server).await.sent);
    let to = library(&a);
    let mut names = keychain.names();
    names.sort();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.contains(&old[0]));
    assert!(
        names.iter().any(|n| n.starts_with(&to.to_hex())),
        "{names:?}"
    );
    assert_eq!(a.engine.sync_keychain_items_left().unwrap(), 1);
    sync(&a, &server).await;
    assert_eq!(a.engine.sync_keychain_items_left().unwrap(), 1);
    assert_eq!(keychain.names().len(), 2);
    keychain.refuse_deletes.store(false, Ordering::Relaxed);
    let code = a.engine.sync_recovery_code().await.unwrap();
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    assert_eq!(rows(&b, TITLES).await, ["Middlemarch"]);
    assert_eq!(a.engine.sync_keychain_items_left().unwrap(), 0);
    assert_eq!(keychain.names().len(), 1);

    keychain.refuse_deletes.store(true, Ordering::Relaxed);
    a.engine.leave_sync_library().await.unwrap();
    assert_eq!(a.engine.sync_keychain_items_left().unwrap(), 1);
    assert_eq!(keychain.names().len(), 1);
    keychain.refuse_deletes.store(false, Ordering::Relaxed);
    create(&a, &server).await;
    assert_eq!(a.engine.sync_keychain_items_left().unwrap(), 0);
    let names = keychain.names();
    assert_eq!(names.len(), 1);
    assert!(names[0].starts_with(&library(&a).to_hex()), "{names:?}");
}

/// A keychain that stores a create's secret only after the create stopped waiting for it: the
/// secret is kept in the file, the late item is not counted as left over while the library
/// syncs, a later write the keychain refuses forgets it not, and it goes once the library is
/// left. One that refuses at once leaves nothing listed.
#[tokio::test]
async fn a_keychain_item_written_too_late_goes_once_its_library_is_left() {
    let server = TestServer::default();
    let a = device().await;
    let keychain = Arc::new(MemoryKeychain::default());
    *a.engine.sync.keychain.write().unwrap() = Some(keychain.clone());

    keychain.fail(Some(KeychainError::Failed));
    create(&a, &server).await;
    assert_eq!(
        secrets_kept(&a).await,
        crate::SecretsKept::FileKeychainRefused
    );
    assert!(a.engine.identities().left().unwrap().is_empty());
    keychain.fail(None);
    a.engine.leave_sync_library().await.unwrap();

    *keychain.stall.lock().unwrap() = Some(std::time::Duration::from_millis(500));
    create(&a, &server).await;
    assert_eq!(secrets_kept(&a).await, crate::SecretsKept::FileNoKeychain);
    while keychain.names().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    *keychain.stall.lock().unwrap() = None;
    assert_eq!(a.engine.sync_keychain_items_left().unwrap(), 0);
    keychain.fail(Some(KeychainError::Failed));
    let Stored::Found(identity) = a.engine.identities().read().await.unwrap() else {
        panic!("the identity is stored");
    };
    a.engine.identities().write(&identity).await.unwrap();
    keychain.fail(None);
    sync(&a, &server).await;
    assert_eq!(
        keychain.names().len(),
        1,
        "removed while the library it holds syncs"
    );
    a.engine.leave_sync_library().await.unwrap();
    assert!(keychain.names().is_empty(), "{:?}", keychain.names());
    assert!(a.engine.identities().left().unwrap().is_empty());
}

async fn secrets_kept(d: &Device) -> crate::SecretsKept {
    match d.engine.sync_status().await.unwrap() {
        crate::SyncStatus::On(state) => state.secrets_kept,
        other => panic!("{other:?}"),
    }
}

/// Two moves asked of one library at once make one library, whether two engines share the data
/// directory or one engine is asked twice: the second finds the library changed and does nothing.
#[tokio::test]
async fn moves_asked_at_once_make_one_library() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    delete_library(&server, &a);
    let other = Engine::open(EngineConfig::rooted_at(&a.root))
        .await
        .unwrap();
    let was = seen(&a);
    let (first, second) = tokio::join!(
        a.engine
            .remake_sync_library_via(origin(), "Study", &was, None, &server),
        other.remake_sync_library_via(origin(), "Study", &was, None, &server),
    );
    let one_changed = |first: &crate::Result<RecoveryCode>,
                       second: &crate::Result<RecoveryCode>| {
        let changed = |r: &crate::Result<RecoveryCode>| {
            matches!(r, Err(EngineError::Sync(SyncError::LibraryChanged)))
        };
        (first.is_ok() && changed(second)) || (changed(first) && second.is_ok())
    };
    assert!(
        one_changed(&first, &second),
        "{:?} {:?}",
        first.err(),
        second.err()
    );
    assert_eq!(server.libraries().len(), 2);
    assert_ne!(seen(&a), was);
    drop(other);

    let was = seen(&a);
    let (first, second) = tokio::join!(
        a.engine
            .remake_sync_library_via(origin(), "Study", &was, None, &server),
        a.engine
            .remake_sync_library_via(origin(), "Study", &was, None, &server),
    );
    assert!(
        one_changed(&first, &second),
        "{:?} {:?}",
        first.err(),
        second.err()
    );
    assert_eq!(server.libraries().len(), 3);
    let code = a.engine.sync_recovery_code().await.unwrap();
    let got = follow_from(&b, &server, &code, &was).await;
    refused_with(&got, &SyncError::LibraryChanged);
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    assert_eq!(rows(&b, TITLES).await, ["Middlemarch"]);
}

/// A follow that names a library other than the one the device syncs with.
async fn follow_from(
    d: &Device,
    server: &TestServer,
    code: &RecoveryCode,
    library: &str,
) -> crate::Result<()> {
    d.engine
        .follow_sync_library_via(origin(), code.as_str(), "Reading chair", library, server)
        .await
}

/// Credentials stored for a library the server refuses for good go, and the next remake makes a
/// library afresh rather than ask for that one again.
#[tokio::test]
async fn a_stored_library_the_server_refuses_for_good_is_made_afresh() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    delete_library(&server, &a);
    stopped_at(&a, &server, MoveStop::Registered).await;
    let stored = next_library(&a).await;
    server.refuse_library(Some((stored, RefusalCode::LibraryDeleted)));
    refused_with(&remade(&a, &server).await, &SyncError::LibraryDeleted);
    assert!(!a.root.join(NEXT_FILE_NAME).exists());

    let code = remake(&a, &server).await;
    assert_ne!(library(&a), stored);
    assert_eq!(server.libraries().len(), 3);
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    assert_eq!(rows(&b, TITLES).await, ["Middlemarch"]);
}

/// Stored credentials for a library whose devices do not list this one, as where other keys
/// hold its id, go, and the next remake makes a library afresh; a device list that is not in
/// the documented form keeps them.
#[tokio::test]
async fn stored_credentials_of_a_library_other_keys_hold_are_made_afresh() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    delete_library(&server, &a);
    let held = remake(&b, &server).await;
    let others = Credentials::for_recovery_code(held.as_str()).unwrap();
    let theirs = others.library_id();
    let stored = Identity {
        origin: origin(),
        device_label: "Study".into(),
        credentials: others,
        purpose: Purpose::Create,
        registration: Registration::Pending,
        hosted: None,
        format: 0,
    };
    a.engine.next_identities().write(&stored).await.unwrap();
    // The create's own read of the list, then the move's.
    server.garble_at("devices", 2);
    let got = remade(&a, &server).await;
    assert!(got.is_err(), "{got:?}");
    assert!(a.root.join(NEXT_FILE_NAME).exists());
    let got = remade(&a, &server).await;
    assert!(got.is_err(), "{got:?}");
    assert!(!a.root.join(NEXT_FILE_NAME).exists());

    remake(&a, &server).await;
    assert_ne!(library(&a), theirs);
    assert_eq!(server.libraries().len(), 3);
}

/// Stored credentials whose library exists and reads back a device list in the documented form
/// that leaves this device out, or lists it removed, go, and the next remake makes a library
/// afresh.
#[tokio::test]
async fn stored_credentials_whose_library_does_not_list_this_device_go() {
    let server = TestServer::default();
    let (a, _b) = synced_pair(&server).await;
    delete_library(&server, &a);
    for removed in [false, true] {
        stopped_at(&a, &server, MoveStop::Registered).await;
        server.hide_asker(Some(removed));
        let got = remade(&a, &server).await;
        server.hide_asker(None);
        assert!(got.is_err(), "{got:?}");
        assert!(!a.root.join(NEXT_FILE_NAME).exists(), "removed: {removed}");
    }
    assert_eq!(server.libraries().len(), 3);

    remake(&a, &server).await;
    assert_eq!(server.libraries().len(), 4);
}

/// Credentials stored for a library the server finds lapsed are kept: it may be the one a create
/// whose answer was lost made, and the lapse ends with a renewal. The next remake makes it.
#[tokio::test]
async fn a_stored_library_found_lapsed_keeps_its_credentials() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    delete_library(&server, &a);
    stopped_at(&a, &server, MoveStop::Registered).await;
    let stored = next_library(&a).await;
    server.refuse_library(Some((stored, RefusalCode::LibraryLapsed)));
    refused_with(&remade(&a, &server).await, &SyncError::LibraryLapsed);
    assert_eq!(next_library(&a).await, stored);

    server.refuse_library(None);
    let code = remake(&a, &server).await;
    assert_eq!(library(&a), stored);
    assert_eq!(server.libraries().len(), 2);
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    assert_eq!(rows(&b, TITLES).await, ["Middlemarch"]);
}

/// Credentials a stopped move stored that no create went out with go, with their keychain
/// item, when a later move does not take them up; another move is refused while a create went
/// out with them, since the library it made may exist; leaving drops them all.
#[tokio::test]
async fn credentials_no_move_takes_up_leave_no_keychain_item() {
    let server = TestServer::default();
    let (a, b, keychain) = keyed_pair(&server).await;
    delete_library(&server, &a);
    let code = remake(&b, &server).await;
    a.engine.sync.held.lock().await.stop_move = Some(MoveStop::Registered);
    refused_with(
        &followed(&a, &server, code.as_str()).await,
        &SyncError::Interrupted,
    );
    a.engine.sync.held.lock().await.stop_move = None;
    assert_eq!(keychain.names().len(), 2);
    remake(&a, &server).await;
    let names = keychain.names();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].starts_with(&library(&a).to_hex()), "{names:?}");

    delete_library(&server, &a);
    stopped_at(&a, &server, MoveStop::Registered).await;
    assert_eq!(keychain.names().len(), 2);
    refused_with(
        &followed(&a, &server, code.as_str()).await,
        &SyncError::RemakeUnfinished,
    );
    assert_eq!(keychain.names().len(), 2);
    a.engine.leave_sync_library().await.unwrap();
    assert_eq!(keychain.names(), Vec::<String>::new());
}

/// A remake whose create never left this device leaves its credentials unmarked, so another move
/// goes ahead and drops them, as it drops credentials no create went out with.
#[tokio::test]
async fn a_remake_whose_create_never_left_holds_back_no_other_move() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    delete_library(&server, &a);
    let code = remake(&b, &server).await;
    server.never_send_at("create", 1);
    refused_with(&remade(&a, &server).await, &SyncError::Unreachable);
    assert!(a.root.join(NEXT_FILE_NAME).exists());
    assert_eq!(server.libraries().len(), 2);

    follow(&a, &server, &code).await;
    assert_eq!(library(&a), library(&b));
    converge(&[&a, &b], &server).await;
    assert_eq!(rows(&a, TITLES).await, ["Middlemarch"]);
}

/// A create that may have reached the server keeps its mark, and so does the same credentials'
/// next create that never left, since the first may have made the library.
#[tokio::test]
async fn a_create_that_may_have_left_keeps_its_mark_through_one_that_never_left() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    delete_library(&server, &a);
    let code = remake(&b, &server).await;
    server.drop_at("create", 1);
    refused_with(&remade(&a, &server).await, &SyncError::Unreachable);
    let stored = next_library(&a).await;
    server.never_send_at("create", 1);
    refused_with(&remade(&a, &server).await, &SyncError::Unreachable);
    assert_eq!(next_library(&a).await, stored);
    refused_with(
        &followed(&a, &server, code.as_str()).await,
        &SyncError::RemakeUnfinished,
    );

    remake(&a, &server).await;
    assert_eq!(library(&a), stored);
}

/// A library this device made anew whose answer was lost stays reachable: another move is
/// refused until making it anew again finds it, and the device then moves on to the library
/// the others moved to, keeping one copy of each row.
#[tokio::test]
async fn a_remake_whose_answer_was_lost_is_found_by_the_next_remake() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    delete_library(&server, &a);
    let code = remake(&b, &server).await;
    // The server's limits, then the create's own two requests: the create is made, its answer
    // lost.
    server.lose_answer_at(3);
    until_made(remade(&a, &server), &server, 3).await;
    let made = next_library(&a).await;
    refused_with(
        &followed(&a, &server, code.as_str()).await,
        &SyncError::RemakeUnfinished,
    );

    remake(&a, &server).await;
    assert_eq!(library(&a), made);
    assert_eq!(server.libraries().len(), 3);
    follow(&a, &server, &code).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(rows(d, TITLES).await, ["Middlemarch"]);
        assert_eq!(rows(d, PASSAGES).await, ["Middlemarch"]);
    }
}

#[tokio::test]
async fn a_move_finished_while_the_keychain_cannot_be_asked_is_finished_later() {
    let server = TestServer::default();
    let (a, _b) = synced_pair(&server).await;
    let from = library(&a);
    delete_library(&server, &a);
    let keychain = Arc::new(MemoryKeychain::default());
    *a.engine.sync.keychain.write().unwrap() = Some(keychain.clone());
    stopped_at(&a, &server, MoveStop::Moved).await;
    let to = next_library(&a).await;
    keychain.fail(Some(KeychainError::Unavailable));
    for _ in 0..2 {
        refused_with(
            &sync_with(&a, &server, Receiver::default()).await,
            &SyncError::KeychainUnavailable,
        );
        assert_eq!(last_problem(&a).await, Some(SyncError::KeychainUnavailable));
    }
    assert_eq!(library(&a), from);
    keychain.fail(None);
    assert!(sync(&a, &server).await.sent);
    assert_eq!(library(&a), to);
    assert_eq!(last_problem(&a).await, None);
}

async fn last_problem(d: &Device) -> Option<SyncError> {
    match d.engine.sync_status().await.unwrap() {
        crate::SyncStatus::On(state) => state.last_problem,
        other => panic!("{other:?}"),
    }
}

/// A move that committed and lost the credentials it stored is finished by making the library
/// anew again: the database moves on from the library it moved to, and every row reaches the
/// newest, what the deleted library took and what it never did.
#[tokio::test]
async fn a_move_that_lost_its_credentials_is_finished_by_remaking_again() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    add_book(&a, "Felix Holt").await;
    assert!(sync(&a, &server).await.sent);
    delete_library(&server, &a);
    add_book(&a, "Romola").await;
    stopped_at(&a, &server, MoveStop::Moved).await;
    let lost = next_library(&a).await;
    std::fs::remove_file(a.root.join(NEXT_FILE_NAME)).unwrap();
    let a = reopen(a).await;
    unfinished(sync_with(&a, &server, Receiver::default()).await);

    let code = remake(&a, &server).await;
    assert_ne!(library(&a), lost);
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(
            rows(d, TITLES).await,
            ["Felix Holt", "Middlemarch", "Romola"]
        );
        assert_eq!(rows(d, PASSAGES).await, ["Middlemarch"]);
    }
}

/// A server that requires an entitlement to create a library takes a remake with a token, and
/// refuses one without before any library is made; the device that follows needs none.
#[tokio::test]
async fn a_remake_where_the_server_requires_an_entitlement_takes_a_token() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    server.require_entitlement("for any library");
    delete_library(&server, &a);
    let with = |token| {
        let was = seen(&a);
        let server = &server;
        let a = &a;
        async move {
            a.engine
                .remake_sync_library_via(origin(), "Study", &was, token, server)
                .await
        }
    };
    refused_with(&with(None).await, &SyncError::EntitlementNeeded);
    refused_with(&with(Some("not one")).await, &SyncError::EntitlementRefused);
    assert_eq!(server.libraries().len(), 1);
    let code = with(Some("for any library")).await.unwrap();
    assert_eq!(server.libraries().len(), 2);
    follow(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    assert_eq!(rows(&b, PASSAGES).await, ["Middlemarch"]);
}
