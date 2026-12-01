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
use crate::{HostedLink, SyncError, SyncStatus};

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
    let (d, _) = keyed().await;
    linked(&d, &h).await;
    let code = d.engine.sync_recovery_code().await.unwrap();
    h.site.revoke();
    let revoked = sync_error(renew(&d, &h).await);
    assert_eq!(revoked, SyncError::LinkRevoked);
    assert!(revoked.to_string().contains("link this device again"));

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
