//! Linking a library to a hosted site as a shipped engine does: over HTTP to a stand-in site and
//! a stand-in sync server on loopback ports, with no keychain, so the grant is kept in the 0600
//! identity file. The polling code, the grant and the token never reach a log line, and nothing
//! but the identity file holds the grant.

use std::sync::{Arc, Mutex};

use bookmole::test_server::TestServer;
use bookmole::test_site::TestSite;
use bookmole::{Engine, EngineConfig, HostedLink, SyncStatus};
use tracing::field::{Field, Visit};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<String>>>);

struct Collector<'a>(&'a Captured);

impl Visit for Collector<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let line = format!("{}={value:?}", field.name());
        self.0.0.lock().unwrap().push(line);
    }
}

impl<S: tracing::Subscriber> Layer<S> for Captured {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        event.record(&mut Collector(self));
    }
}

fn files(dir: &std::path::Path, out: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            let bytes = std::fs::read(&path).unwrap();
            out.push((path, bytes));
        }
    }
}

fn holds(bytes: &[u8], secret: &str) -> bool {
    bytes.windows(secret.len()).any(|w| w == secret.as_bytes())
}

#[tokio::test]
async fn a_library_is_linked_created_and_renewed_over_http_and_no_secret_is_logged() {
    let captured = Captured::default();
    #[allow(clippy::disallowed_methods)]
    let _logs =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(captured.clone()));
    tracing::callsite::rebuild_interest_cache();

    let site = TestSite::default();
    site.pace(1, 600);
    let site_served = site.serve().unwrap();
    let server = TestServer::default();
    server.require_entitlement(&site.token());
    server.offer_files(true);
    let server_served = server.serve().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::rooted_at(dir.path()))
        .await
        .unwrap();
    let started = engine
        .start_hosted_link(
            "Study",
            Some(&site_served.url()),
            Some(&server_served.url()),
        )
        .await
        .unwrap();
    assert_eq!(
        started.verification_uri,
        format!("{}/link", site_served.url())
    );
    assert!(matches!(
        engine.poll_hosted_link().await.unwrap(),
        HostedLink::Pending
    ));
    site.approve();
    let HostedLink::Linked(code) = engine.poll_hosted_link().await.unwrap() else {
        panic!("not linked");
    };
    assert!(matches!(
        engine.sync_status().await.unwrap(),
        SyncStatus::On(_)
    ));
    assert_eq!(server.devices(), 1);
    server.lapse();
    assert!(engine.renew_hosted_library().await.unwrap().entitled);
    assert!(engine.sync_now().await.is_ok());

    let secrets = site.secrets();
    let (device_code, grant, token) = (&secrets[0], &secrets[1], &secrets[2]);
    let mut all = Vec::new();
    files(dir.path(), &mut all);
    for (path, bytes) in &all {
        assert!(!holds(bytes, device_code) && !holds(bytes, token));
        assert_eq!(
            holds(bytes, grant),
            path.ends_with("sync-identity"),
            "{}",
            path.display()
        );
    }
    let lines = captured.0.lock().unwrap().clone();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("the site refused a request")),
        "{lines:?}"
    );
    let shown = [format!("{started:?}"), format!("{code:?}")];
    for line in lines.iter().chain(&shown) {
        for secret in &secrets {
            assert!(!line.contains(secret.as_str()), "{secret} in {line}");
        }
    }
}
