//! A library's standing on its server and its devices, with real engines and [`TestServer`].

use super::engine_tests::{
    Device, add_book, converge, device, join, origin, rows, sync, sync_with, synced_pair,
};
use super::test_server::TestServer;
use super::{Receiver, SyncError};
use crate::error::EngineError;
use crate::{
    DeviceProof, SyncDevice, SyncDevices, SyncLibraryStatus, SyncRemoval, SyncStanding, SyncStatus,
};

const TOKEN: &str = "bme1.a-token-the-operator-issued";

/// A device list longer than the bound of any other short answer comes back over HTTP from each
/// device route: read, answered to a device that joins, and to a removal.
#[tokio::test]
async fn a_long_device_list_comes_back_from_every_device_route_over_http() {
    use super::http::{HttpTransport, Origin};

    let server = TestServer::default();
    server.max_devices(64);
    server.offer_removal(true);
    let http = server.serve().unwrap();
    let origin = Origin::parse(&http.url()).unwrap();
    let transport = || HttpTransport::new(origin.clone()).unwrap();
    let (a, b, c) = (device().await, device().await, device().await);
    let code = a
        .engine
        .create_sync_library_via(origin.clone(), "Study", &transport())
        .await
        .unwrap();
    b.engine
        .join_sync_library_via(origin.clone(), code.as_str(), "Reading chair", &transport())
        .await
        .unwrap();
    let listed = server.pad_devices(15_000);
    assert!(listed > 1 << 20, "{listed} bytes");

    let identity = a.engine.syncing().await.unwrap();
    let list = a
        .engine
        .sync_devices_via(&identity, &transport())
        .await
        .unwrap();
    assert!(list.devices.len() >= 15_002, "{}", list.devices.len());
    c.engine
        .join_sync_library_via(origin.clone(), code.as_str(), "Kitchen", &transport())
        .await
        .unwrap();
    let on_b = b.engine.syncing().await.unwrap();
    a.engine
        .remove_sync_device_via(
            &identity,
            &on_b.credentials.device_id().to_hex(),
            &transport(),
        )
        .await
        .unwrap();
    assert_eq!(server.devices(), 15_003);
}

async fn devices(d: &Device, server: &TestServer) -> SyncDevices {
    let identity = d.engine.syncing().await.unwrap();
    d.engine.sync_devices_via(&identity, server).await.unwrap()
}

async fn this_id(d: &Device, server: &TestServer) -> String {
    devices(d, server)
        .await
        .devices
        .into_iter()
        .find(|d| d.this_device)
        .unwrap()
        .id
}

async fn remove(d: &Device, server: &TestServer, device: &str) -> crate::Result<SyncRemoval> {
    let identity = d.engine.syncing().await.unwrap();
    d.engine
        .remove_sync_device_via(&identity, device, server)
        .await
}

async fn status(d: &Device, server: &TestServer) -> crate::Result<SyncLibraryStatus> {
    let identity = d.engine.syncing().await.unwrap();
    d.engine.sync_library_status_via(&identity, server).await
}

async fn present(d: &Device, server: &TestServer, token: &str) -> crate::Result<SyncStanding> {
    let identity = d.engine.syncing().await.unwrap();
    d.engine
        .present_sync_entitlement_via(&identity, token, server)
        .await
}

fn refused<T: std::fmt::Debug>(result: crate::Result<T>) -> SyncError {
    match result {
        Err(EngineError::Sync(e)) => e,
        other => panic!("expected a sync error, got {other:?}"),
    }
}

fn named<'a>(list: &'a SyncDevices, name: &str) -> &'a SyncDevice {
    list.devices
        .iter()
        .find(|d| d.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no device named {name}: {list:?}"))
}

/// A create on a server that wants an entitlement stores its credentials first, so a create
/// refused for its token, or whose answer was lost, is repeated with the same credentials and
/// makes one library. The token is never written to the data directory.
#[tokio::test]
async fn a_create_with_an_entitlement_is_safe_to_repeat_and_never_stores_the_token() {
    let wait = std::time::Duration::from_secs(5);
    let server = TestServer::default();
    server.require_entitlement(TOKEN);
    let a = device().await;
    add_book(&a, "Middlemarch").await;

    let without = a
        .engine
        .create_sync_library_via(origin(), "Study", &server)
        .await;
    assert_eq!(refused(without), SyncError::EntitlementNeeded);
    let wrong = a
        .engine
        .create_entitled_via(origin(), "Study", Some("bme1.not-one"), &server)
        .await;
    assert_eq!(refused(wrong), SyncError::EntitlementRefused);
    assert_eq!(server.devices(), 0);

    server.lose_answer_at(3);
    let lost = tokio::time::timeout(
        wait,
        a.engine
            .create_entitled_via(origin(), "Study", Some(TOKEN), &server),
    )
    .await;
    assert!(lost.is_err());
    assert_eq!(a.engine.sync_status().await.unwrap(), SyncStatus::Off);
    assert_eq!(server.devices(), 1);

    let code = a
        .engine
        .create_entitled_via(origin(), "Study", Some(TOKEN), &server)
        .await
        .unwrap();
    assert_eq!(server.devices(), 1);
    assert!(!code.as_str().is_empty());

    for entry in walk(&a.root) {
        let bytes = std::fs::read(&entry).unwrap();
        assert!(
            !bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
            "{} holds the token",
            entry.display()
        );
    }
    sync(&a, &server).await;
    let list = devices(&a, &server).await;
    assert_eq!(list.devices.len(), 1);
    assert_eq!(named(&list, "Study").proof, DeviceProof::Valid);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// A device another removed is refused with an error saying so, and what it wrote meanwhile
/// stays to be sent once it rejoins with the recovery code.
#[tokio::test]
async fn a_removed_device_is_refused_and_loses_nothing_once_it_rejoins() {
    let server = TestServer::default();
    server.offer_removal(true);
    let (a, b) = synced_pair(&server).await;
    let b_id = this_id(&b, &server).await;
    add_book(&b, "Romola").await;

    let SyncRemoval::Removed(list) = remove(&a, &server, &b_id).await.unwrap() else {
        panic!("removing another device removes it");
    };
    let gone = named(&list, "Reading chair");
    assert!(gone.removed && !gone.this_device);
    assert!(!named(&list, "Study").removed);

    let refused_sync = sync_with(&b, &server, Receiver::default()).await;
    assert_eq!(refused(refused_sync), SyncError::DeviceRemoved);
    let SyncStatus::On(state) = b.engine.sync_status().await.unwrap() else {
        panic!("a removed device still syncs here");
    };
    assert_eq!(state.last_problem, Some(SyncError::DeviceRemoved));
    assert_eq!(
        rows(&b, "SELECT title FROM books ORDER BY title").await,
        ["Middlemarch", "Romola"]
    );

    let code = b.engine.sync_recovery_code().await.unwrap();
    let other = fongo_sync_client::Credentials::for_new_library()
        .unwrap()
        .recovery_code();
    let wrong = b.engine.rejoin_sync_library_via(&other, &server).await;
    assert!(
        matches!(wrong, Err(EngineError::InvalidInput(_))),
        "{wrong:?}"
    );
    b.engine
        .rejoin_sync_library_via(code.as_str(), &server)
        .await
        .unwrap();
    assert_eq!(server.devices(), 2);
    converge(&[&a, &b], &server).await;
    assert_eq!(
        rows(&a, "SELECT title FROM books ORDER BY title").await,
        ["Middlemarch", "Romola"]
    );
    assert!(!named(&devices(&a, &server).await, "Reading chair").removed);
}

/// A device that removes itself is told so, and its later syncs are refused as removed; the
/// others list it removed, under its name.
#[tokio::test]
async fn a_device_removes_itself() {
    let server = TestServer::default();
    server.offer_removal(true);
    let (a, b) = synced_pair(&server).await;
    let a_id = this_id(&a, &server).await;
    assert_eq!(
        remove(&a, &server, &a_id).await.unwrap(),
        SyncRemoval::ThisDevice
    );
    assert_eq!(
        remove(&a, &server, &a_id).await.unwrap(),
        SyncRemoval::ThisDevice,
        "repeated after a lost answer"
    );
    assert_eq!(
        refused(sync_with(&a, &server, Receiver::default()).await),
        SyncError::DeviceRemoved
    );
    let list = devices(&b, &server).await;
    assert!(named(&list, "Study").removed);
    assert!(named(&list, "Reading chair").this_device);
}

/// A removal answered with a list that lacks a device the server listed is an error, never "the
/// device is gone"; an id the library does not list removes nothing.
#[tokio::test]
async fn a_removal_the_server_answers_without_the_device_is_an_error() {
    let server = TestServer::default();
    server.offer_removal(true);
    let (a, b) = synced_pair(&server).await;
    let b_id = this_id(&b, &server).await;

    let stranger = "0123456789abcdef0123456789abcdef";
    let unknown = remove(&a, &server, stranger).await;
    assert!(
        matches!(unknown, Err(EngineError::NotFound(_))),
        "{unknown:?}"
    );
    let malformed = remove(&a, &server, "not an id").await;
    assert!(
        matches!(malformed, Err(EngineError::InvalidInput(_))),
        "{malformed:?}"
    );

    server.lose_removals(true);
    let lost = remove(&a, &server, &b_id).await;
    assert!(
        matches!(lost, Err(EngineError::Sync(SyncError::ServerFault(_)))),
        "{lost:?}"
    );
    server.lose_removals(false);
    let list = devices(&a, &server).await;
    let still = named(&list, "Reading chair");
    assert!(!still.removed, "nothing was removed, and the name stays");
    sync(&b, &server).await;
}

/// A device list that lacks this device reads as the refusal a server that knew would send: not
/// a member where it is left out, removed where it is listed removed. Neither is a server fault.
#[tokio::test]
async fn a_device_list_without_this_device_reads_as_its_standing() {
    let server = TestServer::default();
    server.offer_removal(true);
    let (a, b) = synced_pair(&server).await;
    let b_id = this_id(&b, &server).await;
    let identity = a.engine.syncing().await.unwrap();

    server.hide_asker(Some(false));
    let left_out = a.engine.sync_devices_via(&identity, &server).await;
    assert_eq!(refused(left_out), SyncError::NotAMember);
    assert_eq!(
        refused(remove(&a, &server, &b_id).await),
        SyncError::NotAMember
    );
    server.hide_asker(Some(true));
    let listed_removed = a.engine.sync_devices_via(&identity, &server).await;
    assert_eq!(refused(listed_removed), SyncError::DeviceRemoved);

    server.hide_asker(None);
    assert!(!named(&devices(&a, &server).await, "Reading chair").removed);
}

/// A server that cannot remove devices says so, and sends nothing but asking what it offers.
#[tokio::test]
async fn a_server_that_cannot_remove_devices_says_so() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let b_id = this_id(&b, &server).await;
    assert_eq!(
        refused(remove(&a, &server, &b_id).await),
        SyncError::NotOffered(crate::SyncFeature::DeviceRemoval)
    );
    assert!(!server.endpoints().contains(&"remove device"));
}

/// A name given on one device shows on the others once they sync, this device's own included.
#[tokio::test]
async fn a_device_renamed_on_another_shows_its_new_name_everywhere() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let a_list = devices(&a, &server).await;
    assert!(named(&a_list, "Study").this_device);
    assert!(!named(&a_list, "Reading chair").this_device);

    let a_id = this_id(&a, &server).await;
    b.engine.rename_sync_device(&a_id, "Desk").await.unwrap();
    let blank = b.engine.rename_sync_device(&a_id, "  ").await;
    assert!(
        matches!(blank, Err(EngineError::InvalidInput(_))),
        "{blank:?}"
    );
    converge(&[&a, &b], &server).await;

    let list = devices(&a, &server).await;
    assert!(named(&list, "Desk").this_device);
    let SyncStatus::On(state) = a.engine.sync_status().await.unwrap() else {
        panic!("syncs");
    };
    assert_eq!(state.device_label, "Desk");
    a.engine.leave_sync_library().await.unwrap();
    assert!(rows(&a, "SELECT name FROM device_names").await.is_empty());
}

/// A library synced before devices had names names this device at its next sync.
#[tokio::test]
async fn a_device_without_a_name_names_itself_at_its_next_sync() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    sqlx::query("DELETE FROM device_names")
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;
    let mut names = rows(&b, "SELECT name FROM device_names ORDER BY name").await;
    names.sort();
    assert_eq!(names, ["Reading chair", "Study"]);
}

/// Where the server does not tell a library's status, that is an answer, not an error; where it
/// does, a lapse refuses sending, keeps every edit, and a renewal lets them through.
#[tokio::test]
async fn status_where_not_offered_and_a_lapse_renewed() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    assert_eq!(
        status(&a, &server).await.unwrap(),
        SyncLibraryStatus::NotOffered
    );
    assert_eq!(
        refused(present(&a, &server, TOKEN).await),
        SyncError::NotOffered(crate::SyncFeature::LibraryStatus)
    );

    server.offer_files(true);
    server.require_entitlement(TOKEN);
    assert_eq!(
        status(&a, &server).await.unwrap(),
        SyncLibraryStatus::Known(SyncStanding {
            entitled: true,
            used_bytes: 0,
            allowance_bytes: None,
        })
    );
    server.lapse();
    add_book(&a, "Romola").await;
    assert_eq!(
        refused(sync_with(&a, &server, Receiver::default()).await),
        SyncError::Lapsed
    );
    let SyncLibraryStatus::Known(lapsed) = status(&a, &server).await.unwrap() else {
        panic!("offered");
    };
    assert!(!lapsed.entitled);
    assert_eq!(
        refused(present(&a, &server, "bme1.not-one").await),
        SyncError::EntitlementRefused
    );
    assert!(present(&a, &server, TOKEN).await.unwrap().entitled);
    let SyncStatus::On(state) = a.engine.sync_status().await.unwrap() else {
        panic!("syncs");
    };
    assert_eq!(state.last_problem, None, "a renewal puts a lapse right");
    converge(&[&a, &b], &server).await;
    assert_eq!(
        rows(&b, "SELECT title FROM books ORDER BY title").await,
        ["Middlemarch", "Romola"]
    );
}

/// A join past the server's limit on devices says so, and a removal frees a place.
#[tokio::test]
async fn a_join_past_the_device_limit_says_so() {
    let server = TestServer::default();
    server.offer_removal(true);
    server.max_devices(2);
    let (a, b) = synced_pair(&server).await;
    let c = device().await;
    let code = a.engine.sync_recovery_code().await.unwrap();
    let full = c
        .engine
        .join_sync_library_via(origin(), code.as_str(), "Kitchen", &server)
        .await;
    assert_eq!(refused(full), SyncError::DeviceLimit);
    let b_id = this_id(&b, &server).await;
    remove(&a, &server, &b_id).await.unwrap();
    join(&c, &server, &code).await;
    converge(&[&a, &c], &server).await;
    assert_eq!(devices(&a, &server).await.max_devices, Some(2));
}

/// Two devices naming one device converge on the later name, whichever syncs first.
#[tokio::test]
async fn two_names_given_to_one_device_converge_on_the_later() {
    for later_syncs_first in [false, true] {
        let server = TestServer::default();
        let (a, b) = synced_pair(&server).await;
        let a_id = this_id(&a, &server).await;
        a.engine.rename_sync_device(&a_id, "Desk").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        b.engine.rename_sync_device(&a_id, "Attic").await.unwrap();
        let order: [&Device; 2] = if later_syncs_first {
            [&b, &a]
        } else {
            [&a, &b]
        };
        converge(&order, &server).await;
        for d in [&a, &b] {
            assert_eq!(
                rows(
                    d,
                    "SELECT name FROM device_names WHERE name IN ('Desk', 'Attic')"
                )
                .await,
                ["Attic"],
                "later syncs first: {later_syncs_first}"
            );
        }
    }
}

async fn names(d: &Device) -> Vec<String> {
    let mut names = rows(d, "SELECT name FROM device_names").await;
    names.sort();
    names
}

/// A device that leaves forgets the library's names; the others keep them, and it gets them
/// back when it joins again.
#[tokio::test]
async fn names_outlive_a_device_leaving_and_come_back_when_it_joins_again() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let code = a.engine.sync_recovery_code().await.unwrap();
    a.engine.leave_sync_library().await.unwrap();
    assert!(rows(&a, "SELECT name FROM device_names").await.is_empty());
    assert_eq!(names(&b).await, ["Reading chair", "Study"]);
    a.engine
        .join_sync_library_via(origin(), code.as_str(), "Study again", &server)
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(names(d).await, ["Reading chair", "Study", "Study again"]);
    }
}
