//! Linking to a hosted site, against [`TestSite`] on a loopback port, with [`TestServer`] as the
//! hosted sync server, and this device's secrets in a keychain in memory.

use std::sync::{Arc, Mutex};

use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use super::engine_tests::{Device, add_book, device};
use super::hosted::seconds;
use super::keychain::MemoryKeychain;
use super::test_server::{HttpServer, TestServer};
use super::test_site::{SiteEndpoint, TestSite};
use crate::error::EngineError;
use crate::{HostedLink, HostedLinkStage, SyncError, SyncStatus};

const SERVER: &str = "https://sync.example.test";

struct Hosting {
    site: TestSite,
    served: HttpServer,
    server: TestServer,
}

impl Hosting {
    fn new() -> Hosting {
        let site = TestSite::default();
        let served = site.serve().unwrap();
        let server = TestServer::default();
        server.require_entitlement(&site.token());
        server.offer_files(true);
        Hosting {
            site,
            served,
            server,
        }
    }

    fn url(&self) -> String {
        self.served.url()
    }
}

async fn keyed() -> (Device, Arc<MemoryKeychain>) {
    let d = device().await;
    let keychain = Arc::new(MemoryKeychain::default());
    *d.engine.sync.keychain.write().unwrap() = Some(keychain.clone());
    (d, keychain)
}

async fn start(d: &Device, h: &Hosting) -> crate::Result<crate::HostedLinkStarted> {
    d.engine
        .start_hosted_link("Study", Some(&h.url()), Some(SERVER))
        .await
}

async fn poll(d: &Device, h: &Hosting) -> crate::Result<HostedLink> {
    let server = h.server.clone();
    d.engine.poll_hosted_link_with(|_| Ok(server)).await
}

async fn renew(d: &Device, h: &Hosting) -> crate::Result<crate::SyncStanding> {
    let server = h.server.clone();
    d.engine.renew_hosted_library_with(|_| Ok(server)).await
}

fn sync_error(result: crate::Result<impl std::fmt::Debug>) -> SyncError {
    match result {
        Err(EngineError::Sync(e)) => e,
        other => panic!("not a sync error: {other:?}"),
    }
}

/// Polls until the link is no longer pending.
async fn settle(d: &Device, h: &Hosting) -> crate::Result<HostedLink> {
    for _ in 0..20 {
        match poll(d, h).await? {
            HostedLink::Pending => {}
            other => return Ok(other),
        }
    }
    panic!("still pending");
}

async fn linked(d: &Device, h: &Hosting) {
    start(d, h).await.unwrap();
    h.site.approve();
    assert!(matches!(settle(d, h).await.unwrap(), HostedLink::Linked(_)));
}

/// Every file under `dir`, with its bytes.
fn files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
    out
}

fn holds(bytes: &[u8], secret: &str) -> bool {
    bytes.windows(secret.len()).any(|w| w == secret.as_bytes())
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<String>>>);

struct Collector<'a>(&'a Captured);

impl tracing::field::Visit for Collector<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let line = format!("{}={value:?}", field.name());
        self.0.0.lock().unwrap().push(line);
    }
}

impl<S: tracing::Subscriber> Layer<S> for Captured {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        event.record(&mut Collector(self));
    }
}

/// The whole flow: a code to show, pending until the reader confirms, then the library created
/// on the hosted server with a token the grant fetched, and renewed through the grant later. The
/// polling code, the grant and the token are never in the data directory, a log line, an error
/// or anything returned; the device's secret and the grant are in the keychain.
#[test]
fn a_device_links_creates_and_renews_with_its_secrets_only_in_the_keychain() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (secrets, shown) = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        runtime.block_on(link_create_and_renew())
    });
    // Whether events reach a subscriber set here depends on tests running beside it, so this
    // only looks in what arrived; `tests/hosted_link.rs` asserts the lines arrive.
    let lines = captured.0.lock().unwrap().clone();
    for line in lines.iter().chain(&shown) {
        for secret in &secrets {
            assert!(!line.contains(secret.as_str()), "{secret} in {line}");
        }
    }
}

/// The flow, checking the data directory and the keychain; the site's secrets, and what was
/// shown, for the caller to look for in the logs.
async fn link_create_and_renew() -> (Vec<String>, Vec<String>) {
    let h = Hosting::new();
    h.site.pace(20, 600);
    let (d, keychain) = keyed().await;
    add_book(&d, "Middlemarch").await;

    let started = start(&d, &h).await.unwrap();
    assert_eq!(started.user_code.len(), 9);
    assert_eq!(started.verification_uri, format!("{}/link", h.url()));
    assert_eq!(started.expires_in, 600);
    let [(library, label)] = &h.site.started()[..] else {
        panic!("not one link: {:?}", h.site.started());
    };
    assert_eq!(label, "Study");
    assert_eq!(d.engine.sync_status().await.unwrap(), SyncStatus::Off);

    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Pending));
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Pending));
    h.site.approve();
    let HostedLink::Linked(code) = poll(&d, &h).await.unwrap() else {
        panic!("not linked");
    };
    let times = h.site.times(SiteEndpoint::Poll);
    assert_eq!(times.len(), 3);
    for pair in times.windows(2) {
        assert!(pair[1] - pair[0] >= seconds(20), "polled too soon");
    }
    let SyncStatus::On(state) = d.engine.sync_status().await.unwrap() else {
        panic!("not on");
    };
    assert_eq!(&state.library_id, library);
    assert_eq!(state.server, SERVER);
    assert_eq!(
        d.engine.sync_recovery_code().await.unwrap().as_str(),
        code.as_str()
    );
    assert_eq!(h.server.devices(), 1);
    assert_eq!(h.site.count(SiteEndpoint::Entitlement), 1);

    h.server.lapse();
    assert!(renew(&d, &h).await.unwrap().entitled);
    assert_eq!(h.site.count(SiteEndpoint::Entitlement), 2);

    let secrets = h.site.secrets();
    assert_eq!(secrets.len(), 3, "a polling code, a grant and the token");
    for (path, bytes) in files(&d.root) {
        for secret in &secrets {
            assert!(!holds(&bytes, secret), "{secret} in {}", path.display());
        }
    }
    let items = keychain.items.lock().unwrap().clone();
    assert_eq!(items.len(), 1);
    let item = items.values().next().unwrap();
    assert!(holds(item, &secrets[1]), "the grant is in the keychain");
    let device_secret = d.engine.identities().read().await.unwrap();
    let super::identity::Stored::Found(identity) = device_secret else {
        panic!("no identity");
    };
    let credentials = identity.credentials.to_bytes();
    for (path, bytes) in files(&d.root) {
        assert!(
            !bytes
                .windows(credentials.len())
                .any(|w| w == &credentials[..]),
            "the device's secret in {}",
            path.display()
        );
    }
    let shown = vec![
        format!("{started:?}"),
        format!("{identity:?}"),
        format!("{code:?}"),
        format!("{:?}", d.engine.sync.link.lock().await),
    ];
    (secrets, shown)
}

/// Without a keychain the grant is kept in the identity file, readable by its owner only, and
/// nowhere else in the data directory.
#[tokio::test]
async fn without_a_keychain_the_grant_is_kept_in_the_identity_file_only() {
    let h = Hosting::new();
    let d = device().await;
    linked(&d, &h).await;
    let secrets = h.site.secrets();
    let identity = d.engine.config.sync_identity.clone();
    for (path, bytes) in files(&d.root) {
        let in_file = holds(&bytes, &secrets[1]);
        assert_eq!(in_file, path == identity, "{}", path.display());
        assert!(!holds(&bytes, &secrets[0]) && !holds(&bytes, &secrets[2]));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&identity).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(renew(&d, &h).await.unwrap().entitled);
}

/// `slow_down` adds five seconds to the interval, and the next poll waits for it.
#[tokio::test]
async fn slow_down_adds_five_seconds_to_the_interval() {
    let h = Hosting::new();
    h.site.pace(2, 600);
    let (d, _) = keyed().await;
    start(&d, &h).await.unwrap();
    h.site.slow_down(1);
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Pending));
    assert_eq!(
        d.engine.sync.link.lock().await.as_ref().unwrap().interval(),
        seconds(7)
    );
    h.site.approve();
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
    let times = h.site.times(SiteEndpoint::Poll);
    assert!(times[1] - times[0] >= seconds(7));
}

/// An expired code says so and leaves nothing to poll; so does one that expires here first,
/// without asking the site.
#[tokio::test]
async fn an_expired_link_is_started_again() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    start(&d, &h).await.unwrap();
    h.site.expire();
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Expired));
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::NotLinked);

    h.site.pace(50, 1);
    start(&d, &h).await.unwrap();
    let polls = h.site.count(SiteEndpoint::Poll);
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Expired));
    assert_eq!(h.site.count(SiteEndpoint::Poll), polls);

    h.site.pace(1, 600);
    start(&d, &h).await.unwrap();
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    let started = h.site.started();
    assert_eq!(started.len(), 3);
    assert!(
        started.iter().all(|s| s.0 == started[0].0),
        "one library id"
    );
}

/// A link the site revoked, found while the library syncs, says so, also after a restart, where
/// a link never confirmed says it was not; abandoning it forgets it and keeps the library, and
/// a second abandon finds nothing to drop. The library is linked again as before.
#[tokio::test]
async fn a_revoked_link_says_so_and_abandoning_it_forgets_it() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    linked(&d, &h).await;
    super::engine_tests::sync(&d, &h.server).await;
    h.site.revoke();
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    super::engine_tests::sync(&d, &h.server).await;
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
    let d = super::engine_tests::reopen(d).await;
    *d.engine.sync.keychain.write().unwrap() = Some(keychain);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));

    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(abandoned.revoked, "{abandoned:?}");
    assert!(!abandoned.was_confirmed);
    assert_eq!(stage(&d).await, None);
    assert!(d.engine.sync_installed().await.unwrap());
    let again = d.engine.abandon_hosted_link().await.unwrap();
    assert_eq!(again.account_page, None, "{again:?}");
    assert!(!again.revoked);
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::NotLinked);

    start(&d, &h).await.unwrap();
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
    assert!(renew(&d, &h).await.unwrap().entitled);
}

/// A revocation found while another engine holds the sync lock is answered as one, and the
/// status says so at once; this engine's next sync forgets the grant.
#[tokio::test]
async fn a_revocation_found_while_another_engine_syncs_is_answered_and_forgotten_after() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    linked(&d, &h).await;
    h.site.revoke();
    let lock = super::session::SyncLock::take(d.engine.data_dir()).unwrap();
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
    assert!(grant_of(&d).await.is_some());
    drop(lock);
    super::engine_tests::sync(&d, &h.server).await;
    assert!(grant_of(&d).await.is_none());
    let asked = h.site.count(SiteEndpoint::Entitlement);
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    assert_eq!(h.site.count(SiteEndpoint::Entitlement), asked);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
}

/// The same, forgotten when the library next opens.
#[tokio::test]
async fn a_revocation_found_while_another_engine_syncs_is_forgotten_when_the_library_opens() {
    let h = Hosting::new();
    let d = device().await;
    linked(&d, &h).await;
    h.site.revoke();
    let lock = super::session::SyncLock::take(d.engine.data_dir()).unwrap();
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    drop(lock);
    let d = super::engine_tests::reopen(d).await;
    assert!(grant_of(&d).await.is_none());
    let asked = h.site.count(SiteEndpoint::Entitlement);
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    assert_eq!(h.site.count(SiteEndpoint::Entitlement), asked);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
}

/// The status of a link the site revoked says so without asking the keychain, which holds the
/// grant beside the mark until a sync forgets it: a keychain that refuses or waits on a prompt
/// changes nothing.
#[tokio::test]
async fn the_status_of_a_revoked_link_never_reads_the_keychain() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    linked(&d, &h).await;
    h.site.revoke();
    let lock = super::session::SyncLock::take(d.engine.data_dir()).unwrap();
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    drop(lock);
    assert!(grant_of(&d).await.is_some());
    keychain.fail(Some(super::keychain::KeychainError::Failed));
    *keychain.stall.lock().unwrap() = Some(std::time::Duration::from_secs(2));
    let began = std::time::Instant::now();
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
    assert!(
        began.elapsed() < std::time::Duration::from_millis(250),
        "{:?}",
        began.elapsed()
    );
}

/// The grant stored here, if any.
async fn grant_of(d: &Device) -> Option<super::identity::Grant> {
    match d.engine.identities().read().await.unwrap() {
        super::identity::Stored::Found(identity) => identity.hosted.and_then(|h| h.grant),
        _ => None,
    }
}

fn marked(d: &Device) -> bool {
    d.engine.data_dir().join(super::hosted::REVOKED).exists()
}

/// A revocation heard after the link was made again, by a renewal that took the old grant to
/// the site before the new one was stored, never forgets the new grant: while no other engine
/// holds the sync lock nothing is written, and a mark written while another engine held it
/// names the old grant and is dropped by the next sync. The new link stays linked and renews.
#[tokio::test]
async fn a_late_revocation_never_forgets_a_grant_stored_since() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    linked(&d, &h).await;
    let super::identity::Stored::Found(identity) = d.engine.identities().read().await.unwrap()
    else {
        panic!("no identity");
    };
    let linked_to = identity.hosted.unwrap();
    let (site, old) = (linked_to.site, linked_to.grant.unwrap());
    h.site.revoke();
    start(&d, &h).await.unwrap();
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));

    d.engine.revoked(&site, &old).await.unwrap();
    assert!(!marked(&d));
    let lock = super::session::SyncLock::take(d.engine.data_dir()).unwrap();
    d.engine.revoked(&site, &old).await.unwrap();
    assert!(!marked(&d));
    drop(lock);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
    assert!(renew(&d, &h).await.unwrap().entitled);

    // Written between another engine's store of the new grant and its read, the mark is dropped
    // by the next sync.
    std::fs::write(
        d.engine.data_dir().join(super::hosted::REVOKED),
        format!("{}\n{}\n", site.as_str(), super::hosted::digest(&old)),
    )
    .unwrap();
    super::engine_tests::sync(&d, &h.server).await;
    assert!(!marked(&d));
    assert!(grant_of(&d).await.is_some());
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
    assert!(renew(&d, &h).await.unwrap().entitled);
}

/// A link made again after a revocation heard once the new link had started leaves no mark of
/// it; nor does leaving the library.
#[tokio::test]
async fn a_link_made_again_or_left_leaves_no_mark_of_a_revocation() {
    let h = Hosting::new();
    let d = device().await;
    linked(&d, &h).await;
    h.site.revoke();
    start(&d, &h).await.unwrap();
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    assert!(marked(&d));
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    assert!(!marked(&d));
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));

    h.site.revoke();
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    assert!(marked(&d));
    d.engine.leave_sync_library().await.unwrap();
    assert!(!marked(&d));
}

/// The reader refused: polling stops, nothing is created, and nothing is left to poll.
#[tokio::test]
async fn a_denied_link_stops() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    start(&d, &h).await.unwrap();
    h.site.deny();
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Denied));
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::NotLinked);
    assert_eq!(h.site.count(SiteEndpoint::Poll), 1);
    assert_eq!(h.server.devices(), 0);
    assert_eq!(d.engine.sync_status().await.unwrap(), SyncStatus::Off);
}

/// A revoked grant says so at renewal; linking the library again, as it stands, puts it right.
#[tokio::test]
async fn a_revoked_link_is_linked_again() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    linked(&d, &h).await;
    let code = d.engine.sync_recovery_code().await.unwrap();
    h.site.revoke();
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
    let revoked = sync_error(renew(&d, &h).await);
    assert_eq!(revoked, SyncError::LinkRevoked);
    assert!(revoked.to_string().contains("link this device again"));
    // The library goes on syncing, and the status says the link was revoked, also after a
    // restart; a renewal says so again without asking the site.
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
    let d = super::engine_tests::reopen(d).await;
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
    *d.engine.sync.keychain.write().unwrap() = Some(keychain);
    assert!(d.engine.sync_installed().await.unwrap());
    let asked = h.site.count(SiteEndpoint::Entitlement);
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::LinkRevoked);
    assert_eq!(h.site.count(SiteEndpoint::Entitlement), asked);

    assert_eq!(
        sync_error(
            d.engine
                .start_hosted_link(
                    "Study",
                    Some(&h.url()),
                    Some("https://elsewhere.example.test")
                )
                .await
        ),
        SyncError::AlreadyOn
    );
    start(&d, &h).await.unwrap();
    h.site.approve();
    let HostedLink::Linked(again) = settle(&d, &h).await.unwrap() else {
        panic!("not linked");
    };
    assert_eq!(again.as_str(), code.as_str());
    assert_eq!(h.server.devices(), 1);
    assert!(renew(&d, &h).await.unwrap().entitled);
    let started = h.site.started();
    assert_eq!(started[0].0, started[1].0);
}

/// A renewal needs a link: a library made otherwise is told to link or present a token.
#[tokio::test]
async fn renewing_without_a_link_says_to_link() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::Off);
    let free = TestServer::default();
    d.engine
        .create_sync_library_via(super::engine_tests::origin(), "Study", &free)
        .await
        .unwrap();
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::NotLinked);
}

/// Each answer lost on its way back is repeated safely: a lost start starts again with the same
/// library; a lost grant is a link the site no longer knows, started again; a lost token and a
/// lost create are finished by polling again, registering one device.
#[tokio::test]
async fn a_lost_answer_at_each_step_is_repeated() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;

    h.site.lose_answer(SiteEndpoint::Start);
    assert_eq!(sync_error(start(&d, &h).await), SyncError::SiteUnavailable);
    start(&d, &h).await.unwrap();

    h.site.approve();
    h.site.lose_answer(SiteEndpoint::Poll);
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::SiteUnavailable);
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::LinkLost);
    start(&d, &h).await.unwrap();
    h.site.approve();

    h.site.lose_answer(SiteEndpoint::Entitlement);
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::SiteUnavailable);
    assert!(!keychain.names().is_empty());

    h.server.lose_answer_at(3);
    let lost = tokio::time::timeout(std::time::Duration::from_secs(2), poll(&d, &h)).await;
    assert!(lost.is_err());
    assert_eq!(h.server.devices(), 1);
    assert_eq!(d.engine.sync_status().await.unwrap(), SyncStatus::Off);
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
    assert_eq!(h.server.devices(), 1);
    let started = h.site.started();
    assert_eq!(started.len(), 3);
    assert!(
        started.iter().all(|s| s.0 == started[0].0),
        "one library id"
    );
}

/// The site's refusals each read as something the reader can act on.
#[tokio::test]
async fn the_sites_refusals_say_what_to_do() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    h.site
        .refuse(SiteEndpoint::Start, 429, "slow_down", Some(60));
    assert_eq!(
        sync_error(start(&d, &h).await),
        SyncError::SiteBusy { retry_after: 60 }
    );
    h.site
        .refuse(SiteEndpoint::Start, 400, "invalid_request", None);
    assert_eq!(
        sync_error(start(&d, &h).await),
        SyncError::SiteRefused {
            code: "invalid_request".into()
        }
    );
    h.site
        .refuse(SiteEndpoint::Start, 503, "unavailable", Some(300));
    assert_eq!(sync_error(start(&d, &h).await), SyncError::SiteUnavailable);

    start(&d, &h).await.unwrap();
    h.site.approve();
    h.site
        .refuse(SiteEndpoint::Entitlement, 503, "busy", Some(1));
    assert_eq!(
        sync_error(poll(&d, &h).await),
        SyncError::SiteBusy { retry_after: 1 }
    );
    h.site
        .refuse(SiteEndpoint::Entitlement, 429, "slow_down", None);
    assert_eq!(
        sync_error(poll(&d, &h).await),
        SyncError::SiteBusy { retry_after: 60 }
    );
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));

    let label = d
        .engine
        .start_hosted_link("Study\u{200b}", Some(&h.url()), Some(SERVER))
        .await;
    assert!(matches!(label, Err(EngineError::InvalidInput(_))));
}

/// Plain http is refused for a site or server that is neither this computer nor on a private
/// network, before anything is stored or sent.
#[tokio::test]
async fn plain_http_to_a_public_site_or_server_is_refused() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    for (site, server) in [
        ("http://site.example.test", SERVER),
        ("http://203.0.113.5", SERVER),
        (h.url().as_str(), "http://sync.example.test"),
        (h.url().as_str(), "http://198.51.100.7:8080"),
    ] {
        let refused = d
            .engine
            .start_hosted_link("Study", Some(site), Some(server))
            .await;
        assert_eq!(
            sync_error(refused),
            SyncError::NeedsHttps,
            "{site} {server}"
        );
    }
    assert!(!d.engine.config.sync_identity.exists());
    assert!(h.site.started().is_empty());
    let private = format!("http://{}:8080", std::net::Ipv4Addr::new(10, 0, 0, 20));
    d.engine
        .start_hosted_link("Study", Some(&h.url()), Some(&private))
        .await
        .unwrap();
}

/// With no server named, the link is for the hosted server: a library syncing with another is
/// refused before the site is asked, and a token is presented to no server but the one the link
/// was made for.
#[tokio::test]
async fn a_library_on_another_server_is_not_linked_and_gets_no_token() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    let elsewhere = TestServer::default();
    d.engine
        .create_sync_library_via(
            super::http::Origin::parse("https://self-hosted.example.test").unwrap(),
            "Study",
            &elsewhere,
        )
        .await
        .unwrap();
    let refused = d
        .engine
        .start_hosted_link("Study", Some(&h.url()), None)
        .await;
    assert_eq!(sync_error(refused), SyncError::AlreadyOn);
    assert!(h.site.started().is_empty());

    let linked = device().await;
    linked_at_default(&linked, &h).await;
    let mut identity = match linked.engine.identities().read().await.unwrap() {
        super::identity::Stored::Found(identity) => identity,
        other => panic!("{other:?}"),
    };
    identity.hosted.as_mut().unwrap().server =
        super::http::Origin::parse("https://other.example.test").unwrap();
    linked.engine.identities().write(&identity).await.unwrap();
    let presented = std::sync::atomic::AtomicUsize::new(0);
    let server = h.server.clone();
    let renewed = linked
        .engine
        .renew_hosted_library_with(|_| {
            presented.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(server)
        })
        .await;
    assert_eq!(sync_error(renewed), SyncError::NotLinked);
    assert_eq!(presented.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(h.site.count(SiteEndpoint::Entitlement), 1);
}

/// Links with no server named, as the CLI does without `--server`, to the default server.
async fn linked_at_default(d: &Device, h: &Hosting) {
    let started = d
        .engine
        .start_hosted_link("Study", Some(&h.url()), None)
        .await;
    started.unwrap();
    h.site.approve();
    for _ in 0..20 {
        match poll(d, h).await.unwrap() {
            HostedLink::Pending => {}
            HostedLink::Linked(_) => {
                let SyncStatus::On(state) = d.engine.sync_status().await.unwrap() else {
                    panic!("not on");
                };
                assert_eq!(state.server, crate::DEFAULT_HOSTED_SERVER);
                return;
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("still pending");
}

/// A grant that came while the keychain refused is held, said to be held, and stored by the
/// next poll, which then creates the library.
#[tokio::test]
async fn a_grant_that_could_not_be_stored_is_held_and_stored_later() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    start(&d, &h).await.unwrap();
    assert!(!d.engine.hosted_grant_waiting().await);
    h.site.approve();
    keychain.fail(Some(super::keychain::KeychainError::Failed));
    assert_eq!(
        sync_error(poll(&d, &h).await),
        SyncError::KeychainUnavailable
    );
    assert!(d.engine.hosted_grant_waiting().await);
    assert_eq!(
        sync_error(poll(&d, &h).await),
        SyncError::KeychainUnavailable
    );
    keychain.fail(None);
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
    assert!(!d.engine.hosted_grant_waiting().await);
    assert_eq!(
        h.site.count(SiteEndpoint::Poll),
        1,
        "the grant was asked for once"
    );
    assert_eq!(h.server.devices(), 1);
}

/// A restart after the grant is stored and before the library is created: polling finishes it.
#[tokio::test]
async fn a_restart_after_the_grant_is_stored_finishes_by_polling() {
    let h = Hosting::new();
    let d = device().await;
    start(&d, &h).await.unwrap();
    h.site.approve();
    h.site
        .refuse(SiteEndpoint::Entitlement, 503, "unavailable", Some(300));
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::SiteUnavailable);
    let d = super::engine_tests::reopen(d).await;
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
    assert_eq!(h.server.devices(), 1);
}

/// Two polls at once once the reader confirmed: both answer linked, one token is fetched and
/// one device registered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_polls_at_once_both_answer_linked() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    start(&d, &h).await.unwrap();
    h.site.approve();
    let (a, b) = tokio::join!(poll(&d, &h), poll(&d, &h));
    assert!(matches!(a.unwrap(), HostedLink::Linked(_)));
    assert!(matches!(b.unwrap(), HostedLink::Linked(_)));
    assert_eq!(h.site.count(SiteEndpoint::Entitlement), 1);
    assert_eq!(h.server.devices(), 1);
}

/// The status says where the secret is kept, and why it is in the file when a keychain was
/// wanted.
#[tokio::test]
async fn the_status_says_where_the_secret_is_kept() {
    let kept = async |d: &Device| match d.engine.sync_status().await.unwrap() {
        SyncStatus::On(state) => state.secrets_kept,
        other => panic!("{other:?}"),
    };
    let server = TestServer::default();
    let plain = device().await;
    super::engine_tests::create(&plain, &server).await;
    assert_eq!(kept(&plain).await, crate::SecretsKept::File);

    let (d, keychain) = keyed().await;
    super::engine_tests::create(&d, &server).await;
    assert_eq!(kept(&d).await, crate::SecretsKept::Keychain);

    let (d, keychain_refusing) = keyed().await;
    keychain_refusing.fail(Some(super::keychain::KeychainError::Failed));
    super::engine_tests::create(&d, &server).await;
    assert_eq!(kept(&d).await, crate::SecretsKept::FileKeychainRefused);

    let (d, none) = keyed().await;
    none.fail(Some(super::keychain::KeychainError::Unavailable));
    super::engine_tests::create(&d, &server).await;
    assert_eq!(kept(&d).await, crate::SecretsKept::FileNoKeychain);
    drop(keychain);
}

fn hosted_stage(status: Option<crate::HostedLinkStatus>) -> Option<HostedLinkStage> {
    status.and_then(|s| s.stage)
}

async fn stage(d: &Device) -> Option<HostedLinkStage> {
    hosted_stage(d.engine.hosted_link_status().await.unwrap())
}

async fn remake_waiting(d: &Device) -> bool {
    d.engine
        .hosted_link_status()
        .await
        .unwrap()
        .is_some_and(|l| l.remake_waiting)
}

/// The reader confirms on the site and the app stops before its next poll. The polling secret
/// was in memory only, so after a restart the grant cannot be collected: the status says the
/// link is unfinished, at which site, and polling says there is nothing to carry on. Starting
/// again, with no site named, goes to the same site for the same library id, and a second
/// confirmation links it.
#[tokio::test]
async fn a_link_confirmed_then_restarted_before_the_poll_is_started_again() {
    let h = Hosting::new();
    h.site.pace(1, 3600);
    let d = device().await;
    assert_eq!(d.engine.hosted_link_status().await.unwrap(), None);

    let started = start(&d, &h).await.unwrap();
    let status = d.engine.hosted_link_status().await.unwrap().unwrap();
    assert_eq!(status.site, h.url());
    assert_eq!(status.server, SERVER);
    assert_eq!(status.account_page, format!("{}/account", h.url()));
    let Some(HostedLinkStage::Waiting {
        user_code,
        verification_uri,
        expires_at,
    }) = status.stage
    else {
        panic!("not waiting: {status:?}");
    };
    assert_eq!(user_code, started.user_code);
    assert_eq!(verification_uri, started.verification_uri);
    assert!(expires_at > 0);
    assert_eq!(d.engine.sync_status().await.unwrap(), SyncStatus::Off);

    h.site.approve();
    let d = super::engine_tests::reopen(d).await;
    let status = d.engine.hosted_link_status().await.unwrap().unwrap();
    assert_eq!(status.stage, Some(HostedLinkStage::Unfinished));
    assert_eq!(status.site, h.url());
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::NotLinked);
    assert_eq!(h.site.count(SiteEndpoint::Poll), 0);

    d.engine
        .start_hosted_link("Study", None, Some(SERVER))
        .await
        .unwrap();
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    let started = h.site.started();
    assert_eq!(started.len(), 2);
    assert_eq!(started[0].0, started[1].0, "one library id");
    let status = d.engine.hosted_link_status().await.unwrap().unwrap();
    assert_eq!(status.stage, Some(HostedLinkStage::Linked));
    assert_eq!(status.account_page, format!("{}/account", h.url()));

    d.engine.leave_sync_library().await.unwrap();
    assert_eq!(d.engine.hosted_link_status().await.unwrap(), None);
}

/// Abandoning a code waiting for the reader forgets it and the credentials it stored, says
/// nothing was confirmed, and names the account page; the next link is for a new library.
/// Abandoning one confirmed whose library could not be created yet says it was confirmed.
#[tokio::test]
async fn abandoning_a_link_forgets_it_and_says_whether_it_was_confirmed() {
    let h = Hosting::new();
    let d = device().await;
    let nothing = d.engine.abandon_hosted_link().await.unwrap();
    assert!(!nothing.was_confirmed);
    assert_eq!(nothing.account_page, None);

    start(&d, &h).await.unwrap();
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(!abandoned.was_confirmed);
    assert_eq!(abandoned.account_page, Some(format!("{}/account", h.url())));
    assert!(!d.engine.config.sync_identity.exists());
    assert_eq!(d.engine.hosted_link_status().await.unwrap(), None);
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::NotLinked);

    start(&d, &h).await.unwrap();
    h.site.approve();
    h.site
        .refuse(SiteEndpoint::Entitlement, 503, "unavailable", Some(300));
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::SiteUnavailable);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed));
    let d = super::engine_tests::reopen(d).await;
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed));
    assert_eq!(sync_error(start(&d, &h).await), SyncError::LinkUnderWay);
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(abandoned.was_confirmed);
    assert!(!d.engine.config.sync_identity.exists());

    start(&d, &h).await.unwrap();
    let started = h.site.started();
    assert_eq!(started.len(), 3);
    assert_ne!(started[0].0, started[1].0);
    assert_ne!(started[1].0, started[2].0);
}

/// Abandoning names the account page whenever a link was under way here, also one left
/// unfinished while the library syncs, which the reader may have confirmed on the site. With
/// the library linked and nothing under way it names none and leaves the link as it was.
#[tokio::test]
async fn abandoning_names_the_account_page_of_an_unfinished_link_and_not_of_a_linked_one() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    linked(&d, &h).await;
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(!abandoned.was_confirmed);
    assert_eq!(abandoned.account_page, None);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
    assert!(renew(&d, &h).await.unwrap().entitled);

    let d = device().await;
    start(&d, &h).await.unwrap();
    let d = super::engine_tests::reopen(d).await;
    let free = TestServer::default();
    d.engine
        .create_sync_library_via(super::http::Origin::parse(SERVER).unwrap(), "Study", &free)
        .await
        .unwrap();
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Unfinished));
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(!abandoned.was_confirmed);
    assert_eq!(abandoned.account_page, Some(format!("{}/account", h.url())));
    assert!(d.engine.sync_installed().await.unwrap());
}

/// The name given when a link is started is known while sync is off, before the library has a
/// device, and after a restart; a device with no link has none.
#[tokio::test]
async fn the_device_label_of_a_link_is_known_before_sync_is_on() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    assert_eq!(d.engine.hosted_link_device_label().unwrap(), None);
    start(&d, &h).await.unwrap();
    assert!(!d.engine.sync_installed().await.unwrap());
    assert_eq!(
        d.engine.hosted_link_device_label().unwrap().as_deref(),
        Some("Study")
    );
    let d = super::engine_tests::reopen(d).await;
    assert_eq!(
        d.engine.hosted_link_device_label().unwrap().as_deref(),
        Some("Study")
    );
    *d.engine.sync.keychain.write().unwrap() = Some(keychain);
    d.engine.abandon_hosted_link().await.unwrap();
    assert_eq!(d.engine.hosted_link_device_label().unwrap(), None);

    let free = TestServer::default();
    d.engine
        .create_sync_library_via(super::engine_tests::origin(), "Desk", &free)
        .await
        .unwrap();
    assert_eq!(d.engine.hosted_link_device_label().unwrap(), None);
}

/// A grant held in memory because the keychain refused it cannot be thrown away by starting
/// again, nor can a code still waiting: both are refused until carried on or abandoned.
#[tokio::test]
async fn a_held_grant_refuses_a_new_start_until_abandoned() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    start(&d, &h).await.unwrap();
    assert_eq!(sync_error(start(&d, &h).await), SyncError::LinkUnderWay);
    h.site.approve();
    keychain.fail(Some(super::keychain::KeychainError::Failed));
    assert_eq!(
        sync_error(poll(&d, &h).await),
        SyncError::KeychainUnavailable
    );
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed));
    assert_eq!(sync_error(start(&d, &h).await), SyncError::LinkUnderWay);
    assert_eq!(h.site.started().len(), 1);

    keychain.fail(None);
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(abandoned.was_confirmed);
    start(&d, &h).await.unwrap();
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
}

/// A grant the site revoked before the library was created is forgotten, so the reader links
/// the same library again rather than being told a link is under way.
#[tokio::test]
async fn a_grant_revoked_before_the_library_is_created_is_linked_again() {
    let h = Hosting::new();
    let d = device().await;
    start(&d, &h).await.unwrap();
    h.site.approve();
    h.site
        .refuse(SiteEndpoint::Entitlement, 401, "invalid_grant", None);
    assert_eq!(sync_error(poll(&d, &h).await), SyncError::LinkRevoked);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Revoked));
    start(&d, &h).await.unwrap();
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    let started = h.site.started();
    assert_eq!(started[0].0, started[1].0);
}

/// A relink with no site named goes to the site the library was linked at; a library with no
/// stored site is linked at no site but one named, unless its server is the default site's;
/// and the default site is never taken for another server.
#[tokio::test]
async fn a_relink_goes_to_the_stored_site_and_no_site_is_guessed() {
    let h = Hosting::new();
    let (d, _) = keyed().await;
    linked(&d, &h).await;
    h.site.revoke();
    d.engine
        .start_hosted_link("Study", None, Some(SERVER))
        .await
        .unwrap();
    assert_eq!(h.site.started().len(), 2);
    assert!(matches!(
        stage(&d).await,
        Some(HostedLinkStage::Waiting { .. })
    ));
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    assert!(renew(&d, &h).await.unwrap().entitled);

    let plain = device().await;
    let free = TestServer::default();
    plain
        .engine
        .create_sync_library_via(super::http::Origin::parse(SERVER).unwrap(), "Study", &free)
        .await
        .unwrap();
    assert_eq!(plain.engine.hosted_link_status().await.unwrap(), None);
    for site in [None, Some(crate::DEFAULT_HOSTED_SITE)] {
        let refused = plain
            .engine
            .start_hosted_link("Study", site, Some(SERVER))
            .await;
        assert_eq!(sync_error(refused), SyncError::SiteNeeded, "{site:?}");
    }

    let off = device().await;
    let refused = off
        .engine
        .start_hosted_link("Study", None, Some(SERVER))
        .await;
    assert_eq!(sync_error(refused), SyncError::SiteNeeded);
    assert!(!off.engine.config.sync_identity.exists());
    assert_eq!(h.site.started().len(), 2);
}

/// Confirmed on the site, the grant stored, and the library not yet created: the status says so.
async fn confirmed_not_created(d: &Device, h: &Hosting) {
    start(d, h).await.unwrap();
    h.site.approve();
    h.site
        .refuse(SiteEndpoint::Entitlement, 503, "unavailable", Some(300));
    assert_eq!(sync_error(poll(d, h).await), SyncError::SiteUnavailable);
    assert_eq!(stage(d).await, Some(HostedLinkStage::Confirmed));
}

/// A start for another server while a confirmed link's grant is stored is refused, and the
/// grant is kept: polling still finishes the link.
#[tokio::test]
async fn a_start_for_another_server_keeps_a_stored_grant() {
    let h = Hosting::new();
    let d = device().await;
    confirmed_not_created(&d, &h).await;
    let other = d
        .engine
        .start_hosted_link("Study", Some(&h.url()), Some("https://sync2.example.test"))
        .await;
    assert_eq!(sync_error(other), SyncError::LinkUnderWay);
    assert_eq!(h.site.started().len(), 1);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed));
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
}

/// Creating or joining a library while sync is off and a confirmed link's grant is stored, or a
/// code is waiting, is refused: either would replace the link.
#[tokio::test]
async fn create_and_join_never_replace_a_link_under_way() {
    let h = Hosting::new();
    let free = TestServer::default();
    let elsewhere = device().await;
    let code = super::engine_tests::create(&elsewhere, &free).await;

    let d = device().await;
    start(&d, &h).await.unwrap();
    let waiting = d
        .engine
        .create_sync_library_via(super::engine_tests::origin(), "Study", &free)
        .await;
    assert_eq!(sync_error(waiting), SyncError::LinkUnderWay);

    let d = device().await;
    confirmed_not_created(&d, &h).await;
    for server in [SERVER, "https://sync2.example.test"] {
        let created = d
            .engine
            .create_sync_library_via(super::http::Origin::parse(server).unwrap(), "Study", &free)
            .await;
        assert_eq!(sync_error(created), SyncError::LinkUnderWay, "{server}");
    }
    let joined = d
        .engine
        .join_sync_library_via(super::engine_tests::origin(), code.as_str(), "Study", &free)
        .await;
    assert_eq!(sync_error(joined), SyncError::LinkUnderWay);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed));
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
}

/// Whether a grant is stored is read from the identity file, never the keychain: with a
/// keychain that stalls, five status calls take none of its time.
#[tokio::test]
async fn the_status_never_waits_on_the_keychain() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    confirmed_not_created(&d, &h).await;
    assert!(!keychain.names().is_empty(), "the grant is in the keychain");
    *keychain.stall.lock().unwrap() = Some(std::time::Duration::from_secs(2));
    let began = std::time::Instant::now();
    for _ in 0..5 {
        assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed));
        assert_eq!(d.engine.sync_status().await.unwrap(), SyncStatus::Off);
    }
    assert!(
        began.elapsed() < std::time::Duration::from_millis(250),
        "{:?}",
        began.elapsed()
    );
}

/// A library created on the link's server with no grant stored is not linked: the status says
/// the link is unfinished, as renewing does.
#[tokio::test]
async fn a_library_with_a_site_but_no_grant_is_not_linked() {
    let h = Hosting::new();
    let d = device().await;
    start(&d, &h).await.unwrap();
    let d = super::engine_tests::reopen(d).await;
    let free = TestServer::default();
    d.engine
        .create_sync_library_via(super::http::Origin::parse(SERVER).unwrap(), "Study", &free)
        .await
        .unwrap();
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Unfinished));
    assert_eq!(sync_error(renew(&d, &h).await), SyncError::NotLinked);
}

/// A leave that gives up busy keeps a grant held in memory.
#[tokio::test]
async fn a_busy_leave_keeps_a_held_grant() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    start(&d, &h).await.unwrap();
    h.site.approve();
    keychain.fail(Some(super::keychain::KeychainError::Failed));
    assert_eq!(
        sync_error(poll(&d, &h).await),
        SyncError::KeychainUnavailable
    );
    d.engine.sync.held.lock().await.leave_wait = Some(std::time::Duration::from_millis(300));
    let other = crate::Engine::open(crate::EngineConfig::rooted_at(&d.root))
        .await
        .unwrap();
    let lock = other.sync_lock().unwrap();
    assert_eq!(
        sync_error(d.engine.leave_sync_library().await),
        SyncError::Busy
    );
    drop(lock);
    assert!(d.engine.hosted_grant_waiting().await);
    keychain.fail(None);
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
}

/// Abandoning needs the keychain to remove the secrets it holds: one that cannot be asked
/// leaves everything as it was.
#[tokio::test]
async fn an_abandon_the_keychain_refuses_changes_nothing() {
    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    confirmed_not_created(&d, &h).await;
    keychain.fail(Some(super::keychain::KeychainError::Failed));
    assert_eq!(
        sync_error(d.engine.abandon_hosted_link().await),
        SyncError::KeychainUnavailable
    );
    assert!(d.engine.config.sync_identity.exists());
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed));
    keychain.fail(None);
    assert!(d.engine.abandon_hosted_link().await.unwrap().was_confirmed);
    assert!(keychain.names().is_empty());
}

/// A hosted library the server deleted is made anew through its site, which links the new
/// library to a subscription before it is created; a linked device that follows it holds no
/// grant for it, which its status says, until it links again, and then renews.
#[tokio::test]
async fn a_hosted_library_is_made_anew_through_its_site_and_followed_by_linking_again() {
    use super::engine_tests::{converge, rows};
    use super::identity::NEXT_FILE_NAME;
    use super::test_server::RefusalCode;
    use fongo_sync_client::protocol::LibraryId;

    let h = Hosting::new();
    let server = super::http::Origin::parse(SERVER).unwrap();
    let (d, _) = keyed().await;
    add_book(&d, "Middlemarch").await;
    linked(&d, &h).await;
    let (e, _) = keyed().await;
    add_book(&e, "Romola").await;
    let code = d.engine.sync_recovery_code().await.unwrap();
    e.engine
        .join_sync_library_via(server.clone(), code.as_str(), "Reading chair", &h.server)
        .await
        .unwrap();
    linked(&e, &h).await;
    converge(&[&d, &e], &h.server).await;
    let old = d.engine.library_here().unwrap();
    h.server.refuse_library(Some((
        LibraryId::from_hex(&old).unwrap(),
        RefusalCode::LibraryDeleted,
    )));

    let got = d
        .engine
        .remake_sync_library_via(server.clone(), "Study", &old, None, &h.server)
        .await;
    assert_eq!(sync_error(got), SyncError::EntitlementNeeded);
    assert_eq!(h.server.libraries().len(), 1);
    assert!(!d.root.join(NEXT_FILE_NAME).exists());

    d.engine
        .start_hosted_remake("Study", None, &old)
        .await
        .unwrap();
    assert!(matches!(
        stage(&d).await,
        Some(HostedLinkStage::Waiting { .. })
    ));
    h.site.approve();
    let HostedLink::Linked(code) = settle(&d, &h).await.unwrap() else {
        panic!("not made anew");
    };
    let new = d.engine.library_here().unwrap();
    assert_ne!(new, old);
    assert_eq!(h.server.libraries().len(), 2);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
    assert_eq!(h.site.started().last().unwrap().0, new);

    e.engine
        .follow_sync_library_via(server, code.as_str(), "Reading chair", &old, &h.server)
        .await
        .unwrap();
    assert_eq!(e.engine.library_here().unwrap(), new);
    assert_eq!(stage(&e).await, Some(HostedLinkStage::Unfinished));
    assert_eq!(sync_error(renew(&e, &h).await), SyncError::NotLinked);
    e.engine
        .start_hosted_link("Reading chair", Some(&h.url()), Some(SERVER))
        .await
        .unwrap();
    h.site.approve();
    assert!(matches!(
        settle(&e, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    assert_eq!(stage(&e).await, Some(HostedLinkStage::Linked));
    converge(&[&d, &e], &h.server).await;
    for device in [&d, &e] {
        assert_eq!(
            rows(device, "SELECT title FROM books ORDER BY title").await,
            ["Middlemarch", "Romola"]
        );
    }
    h.server.lapse();
    assert!(renew(&e, &h).await.unwrap().entitled);
    assert!(renew(&d, &h).await.unwrap().entitled);
}

/// Abandoning a hosted remake under way comes to nothing: its new library's credentials go with
/// their keychain item, before the site confirmed it and after, while no create went out with
/// them, and no later poll makes it.
#[tokio::test]
async fn an_abandoned_hosted_remake_comes_to_nothing() {
    use super::identity::NEXT_FILE_NAME;
    use super::test_server::RefusalCode;
    use fongo_sync_client::protocol::LibraryId;

    let h = Hosting::new();
    let (d, keychain) = keyed().await;
    add_book(&d, "Middlemarch").await;
    linked(&d, &h).await;
    let old = d.engine.library_here().unwrap();
    h.server.refuse_library(Some((
        LibraryId::from_hex(&old).unwrap(),
        RefusalCode::LibraryDeleted,
    )));
    let next = d.root.join(NEXT_FILE_NAME);

    d.engine
        .start_hosted_remake("Study", None, &old)
        .await
        .unwrap();
    assert!(next.exists());
    assert_eq!(keychain.names().len(), 2);
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(!abandoned.was_confirmed);
    assert!(!next.exists());
    assert_eq!(keychain.names().len(), 1);
    assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));

    d.engine
        .start_hosted_remake("Study", None, &old)
        .await
        .unwrap();
    let remade = h.site.started().last().unwrap().0.clone();
    h.site.approve();
    // The site confirms and the grant is stored; the server cannot be reached, so no create
    // goes out.
    let got = loop {
        let unreachable = |_| Err::<TestServer, EngineError>(SyncError::Interrupted.into());
        match d.engine.poll_hosted_link_with(unreachable).await {
            Ok(HostedLink::Pending) => {}
            other => break other,
        }
    };
    assert_eq!(sync_error(got), SyncError::Interrupted);
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(abandoned.was_confirmed);
    assert!(abandoned.account_page.is_some());
    assert!(!next.exists());
    assert_eq!(keychain.names().len(), 1);
    assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
    assert_eq!(d.engine.library_here().unwrap(), old);
    assert_eq!(h.server.libraries().len(), 1);

    d.engine
        .start_hosted_remake("Study", None, &old)
        .await
        .unwrap();
    let anew = h.site.started().last().unwrap().0.clone();
    assert_ne!(anew, remade);
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    assert_eq!(d.engine.library_here().unwrap(), anew);
    assert_eq!(h.server.libraries().len(), 2);
}

/// Credentials a create went out with stay when a remake through the site is abandoned, since
/// the library may exist: here a remake with a token from the service made it and lost its
/// answer. The next remake through the site finds it.
#[tokio::test]
async fn an_abandoned_hosted_remake_keeps_credentials_a_create_went_out_with() {
    use super::identity::NEXT_FILE_NAME;
    use super::test_server::RefusalCode;
    use fongo_sync_client::protocol::LibraryId;

    let h = Hosting::new();
    let server = super::http::Origin::parse(SERVER).unwrap();
    let (d, keychain) = keyed().await;
    add_book(&d, "Middlemarch").await;
    linked(&d, &h).await;
    let old = d.engine.library_here().unwrap();
    h.server.refuse_library(Some((
        LibraryId::from_hex(&old).unwrap(),
        RefusalCode::LibraryDeleted,
    )));
    // The server's limits, then the create's own two requests: the create is made, its answer
    // lost.
    h.server.lose_answer_at(3);
    let token = h.site.token();
    super::move_tests::until_made(
        d.engine
            .remake_sync_library_via(server, "Study", &old, Some(&token), &h.server),
        &h.server,
        2,
    )
    .await;
    let made = match d.engine.next_identities().peek().unwrap() {
        super::identity::Stored::Found(header) => header.library.to_hex(),
        _ => panic!("no credentials stored for the library made"),
    };

    d.engine
        .start_hosted_remake("Study", None, &old)
        .await
        .unwrap();
    assert_eq!(h.site.started().last().unwrap().0, made);
    let abandoned = d.engine.abandon_hosted_link().await.unwrap();
    assert!(!abandoned.was_confirmed);
    assert!(d.root.join(NEXT_FILE_NAME).exists());
    assert_eq!(keychain.names().len(), 2);

    d.engine
        .start_hosted_remake("Study", None, &old)
        .await
        .unwrap();
    assert_eq!(h.site.started().last().unwrap().0, made);
    h.site.approve();
    assert!(matches!(
        settle(&d, &h).await.unwrap(),
        HostedLink::Linked(_)
    ));
    assert_eq!(d.engine.library_here().unwrap(), made);
    assert_eq!(h.server.libraries().len(), 2);
    assert_eq!(keychain.names().len(), 1);
}

/// A hosted remake whose finish failed once the reader confirmed is finished only by its own
/// link: a poll while it is under way tries again and moves. Abandoned, it comes to nothing: the
/// abandon says it was confirmed, with the account page, and the new library's credentials and
/// grant go; then neither a poll nor a link started for this library makes the new library or
/// moves this one, nor does a poll after a restart. One abandoned before the reader confirmed
/// comes to nothing too.
#[tokio::test]
async fn a_hosted_remake_is_finished_only_by_its_own_link() {
    use super::identity::NEXT_FILE_NAME;
    use super::test_server::RefusalCode;
    use fongo_sync_client::protocol::LibraryId;

    for later in [
        "a poll",
        "a plain link",
        "unconfirmed, then a plain link",
        "a restart",
        "a retry",
    ] {
        let h = Hosting::new();
        let (d, keychain) = keyed().await;
        add_book(&d, "Middlemarch").await;
        linked(&d, &h).await;
        let old = d.engine.library_here().unwrap();
        h.server.refuse_library(Some((
            LibraryId::from_hex(&old).unwrap(),
            RefusalCode::LibraryDeleted,
        )));
        d.engine
            .start_hosted_remake("Study", None, &old)
            .await
            .unwrap();
        let confirmed = later != "unconfirmed, then a plain link";
        if confirmed {
            h.site.approve();
            h.site
                .refuse(SiteEndpoint::Entitlement, 503, "unavailable", None);
            assert_eq!(
                sync_error(settle(&d, &h).await),
                SyncError::SiteUnavailable,
                "{later}"
            );
            assert_eq!(h.server.libraries().len(), 1, "{later}");
            assert_eq!(stage(&d).await, Some(HostedLinkStage::Confirmed), "{later}");
            assert!(!d.engine.hosted_grant_waiting().await, "{later}");
            assert!(!remake_waiting(&d).await, "{later}: its link carries it on");
        }
        if later == "a retry" {
            assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
            assert_ne!(d.engine.library_here().unwrap(), old);
            assert_eq!(h.server.libraries().len(), 2);
            assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
            continue;
        }
        let d = if later == "a restart" {
            let d = super::engine_tests::reopen(d).await;
            *d.engine.sync.keychain.write().unwrap() = Some(keychain.clone());
            assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked));
            assert!(remake_waiting(&d).await, "the restart forgot the link");
            assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
            assert_eq!(d.engine.library_here().unwrap(), old);
            assert_eq!(h.server.libraries().len(), 1);
            d
        } else {
            d
        };
        let abandoned = d.engine.abandon_hosted_link().await.unwrap();
        assert_eq!(abandoned.was_confirmed, confirmed, "{later}");
        assert_eq!(
            abandoned.account_page,
            Some(format!("{}/account", h.url())),
            "{later}"
        );
        assert!(!d.root.join(NEXT_FILE_NAME).exists(), "{later}");
        assert!(!remake_waiting(&d).await, "{later}");
        assert_eq!(keychain.names().len(), 1, "{later}");
        if later == "a plain link" || later == "unconfirmed, then a plain link" {
            start(&d, &h).await.unwrap();
            h.site.approve();
            assert!(matches!(
                settle(&d, &h).await.unwrap(),
                HostedLink::Linked(_)
            ));
        } else {
            assert!(matches!(poll(&d, &h).await.unwrap(), HostedLink::Linked(_)));
        }
        assert_eq!(d.engine.library_here().unwrap(), old, "{later}");
        assert_eq!(h.server.libraries().len(), 1, "{later}");
        assert_eq!(stage(&d).await, Some(HostedLinkStage::Linked), "{later}");
    }
}

/// A hosted remake is finished only from the library it was started from: one this library left
/// meanwhile, as when another process moved it, makes nothing.
#[tokio::test]
async fn a_hosted_remake_finishes_only_from_the_library_it_was_started_from() {
    use super::identity::{Identity, Purpose, Registration};
    use super::test_server::RefusalCode;
    use fongo_sync_client::protocol::LibraryId;

    let h = Hosting::new();
    let (d, _) = keyed().await;
    add_book(&d, "Middlemarch").await;
    linked(&d, &h).await;
    let old = d.engine.library_here().unwrap();
    h.server.refuse_library(Some((
        LibraryId::from_hex(&old).unwrap(),
        RefusalCode::LibraryDeleted,
    )));
    d.engine
        .start_hosted_remake("Study", None, &old)
        .await
        .unwrap();
    let elsewhere = Identity {
        origin: super::http::Origin::parse(SERVER).unwrap(),
        device_label: "Study".into(),
        credentials: fongo_sync_client::Credentials::for_new_library().unwrap(),
        purpose: Purpose::Join,
        registration: Registration::Member,
        hosted: None,
        format: 0,
    };
    d.engine.identities().write(&elsewhere).await.unwrap();
    h.site.approve();
    assert_eq!(sync_error(settle(&d, &h).await), SyncError::LibraryChanged);
    assert_eq!(h.server.libraries().len(), 1);
    assert_eq!(
        d.engine.library_here().unwrap(),
        elsewhere.credentials.library_id().to_hex()
    );
}
