//! A hosted site in memory, enough of its app API to link a device and issue tokens: starting a
//! link, polling it, and an entitlement token for a grant. The test plays the reader, approving or
//! refusing a code, and can make the site slow down, expire, revoke, refuse or lose an answer.
//! [`TestSite::serve`] puts it on a loopback port.
//!
//! Every polling code, grant and token it hands out carries a marker ([`TestSite::secrets`]) so a
//! test can look for them where they must not be.

use std::io::Write;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::test_server::{HttpServer, read_raw, serve_with};

/// One of the site's endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteEndpoint {
    Start,
    Poll,
    Entitlement,
}

impl SiteEndpoint {
    fn of(target: &str) -> Option<SiteEndpoint> {
        match target {
            "/api/link/start" => Some(SiteEndpoint::Start),
            "/api/link/poll" => Some(SiteEndpoint::Poll),
            "/api/entitlement" => Some(SiteEndpoint::Entitlement),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answered {
    Waiting,
    Approved,
    Denied,
    Collected,
}

struct Link {
    device_code: String,
    library_id: String,
    label: String,
    answered: Answered,
    expired: bool,
}

struct Grant {
    grant: String,
    library_id: String,
    revoked: bool,
}

struct State {
    links: Vec<Link>,
    grants: Vec<Grant>,
    token: String,
    interval: u64,
    expires_in: u64,
    approve_after: Option<usize>,
    slow_downs: usize,
    lose: Vec<SiteEndpoint>,
    refusals: Vec<(SiteEndpoint, u16, &'static str, Option<u64>)>,
    requests: Vec<(SiteEndpoint, Instant)>,
    handed_out: Vec<String>,
}

#[derive(Clone)]
pub struct TestSite(Arc<Mutex<State>>);

impl Default for TestSite {
    fn default() -> TestSite {
        TestSite(Arc::new(Mutex::new(State {
            links: Vec::new(),
            grants: Vec::new(),
            token: "bme1.c2l0ZS1zdGFuZC1pbg.dG9rZW4tTUFSS0VSLXRva2Vu".into(),
            interval: 1,
            expires_in: 600,
            approve_after: None,
            slow_downs: 0,
            lose: Vec::new(),
            refusals: Vec::new(),
            requests: Vec::new(),
            handed_out: Vec::new(),
        })))
    }
}

/// Every secret the site handed out carries this.
const MARKER: &str = "MARKER";

impl TestSite {
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// The token `/api/entitlement` issues, for [`super::test_server::TestServer::require_entitlement`].
    pub fn token(&self) -> String {
        self.with(|s| s.token.clone())
    }

    /// The polling interval and lifetime of a link started from now, in seconds.
    pub fn pace(&self, interval: u64, expires_in: u64) {
        self.with(|s| {
            s.interval = interval;
            s.expires_in = expires_in;
        });
    }

    /// The reader confirms every waiting link, choosing a subscription.
    pub fn approve(&self) {
        self.answer(Answered::Approved);
    }

    /// The reader says "I did not start this" to every waiting link.
    pub fn deny(&self) {
        self.answer(Answered::Denied);
    }

    fn answer(&self, answered: Answered) {
        self.with(|s| {
            for link in &mut s.links {
                if link.answered == Answered::Waiting {
                    link.answered = answered;
                }
            }
        });
    }

    /// The reader confirms each link once it has been polled `polls` times.
    pub fn approve_after(&self, polls: usize) {
        self.with(|s| s.approve_after = Some(polls));
    }

    /// Every link started so far expires.
    pub fn expire(&self) {
        self.with(|s| s.links.iter_mut().for_each(|l| l.expired = true));
    }

    /// The next `n` polls are answered `slow_down`.
    pub fn slow_down(&self, n: usize) {
        self.with(|s| s.slow_downs = n);
    }

    /// The reader revokes every grant on the account page.
    pub fn revoke(&self) {
        self.with(|s| s.grants.iter_mut().for_each(|g| g.revoked = true));
    }

    /// The next request to `endpoint` is handled, and its answer lost on the way back.
    pub fn lose_answer(&self, endpoint: SiteEndpoint) {
        self.with(|s| s.lose.push(endpoint));
    }

    /// The next request to `endpoint` is refused with `status` and `{"error": code}`.
    pub fn refuse(
        &self,
        endpoint: SiteEndpoint,
        status: u16,
        code: &'static str,
        retry_after: Option<u64>,
    ) {
        self.with(|s| s.refusals.push((endpoint, status, code, retry_after)));
    }

    pub fn count(&self, endpoint: SiteEndpoint) -> usize {
        self.with(|s| s.requests.iter().filter(|(e, _)| *e == endpoint).count())
    }

    /// When each request to `endpoint` arrived.
    pub fn times(&self, endpoint: SiteEndpoint) -> Vec<Instant> {
        self.with(|s| {
            s.requests
                .iter()
                .filter(|(e, _)| *e == endpoint)
                .map(|(_, t)| *t)
                .collect()
        })
    }

    /// The library id and label of each link started.
    pub fn started(&self) -> Vec<(String, String)> {
        self.with(|s| {
            s.links
                .iter()
                .map(|l| (l.library_id.clone(), l.label.clone()))
                .collect()
        })
    }

    /// Every polling code, grant and token handed out (whether or not the answer arrived).
    pub fn secrets(&self) -> Vec<String> {
        self.with(|s| {
            let mut all = s.handed_out.clone();
            all.push(s.token.clone());
            all
        })
    }

    /// The site on a loopback port until the returned handle is dropped.
    pub fn serve(&self) -> std::io::Result<HttpServer> {
        let site = self.clone();
        serve_with(Arc::new(move |stream| site.answer_on(stream)))
    }

    fn answer_on(&self, mut stream: TcpStream) {
        let Some(request) = read_raw(&mut stream) else {
            return;
        };
        let Some(endpoint) = SiteEndpoint::of(&request.target) else {
            return reply(&mut stream, 404, &error("not_found"), None);
        };
        if request.method != "POST" {
            return reply(&mut stream, 405, &error("method_not_allowed"), None);
        }
        let bearer = request
            .headers
            .iter()
            .find(|(n, _)| n == "authorization")
            .and_then(|(_, v)| v.strip_prefix("Bearer "))
            .map(str::to_owned);
        let host = request
            .headers
            .iter()
            .find(|(n, _)| n == "host")
            .map_or_else(String::new, |(_, v)| v.clone());
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let (status, answer, retry_after, lose) = self.with(|s| {
            s.requests.push((endpoint, Instant::now()));
            let lose = match s.lose.iter().position(|e| *e == endpoint) {
                Some(at) => {
                    s.lose.remove(at);
                    true
                }
                None => false,
            };
            if let Some(at) = s.refusals.iter().position(|r| r.0 == endpoint) {
                let (_, status, code, retry_after) = s.refusals.remove(at);
                return (status, error(code), retry_after, lose);
            }
            let (status, answer, retry_after) = match endpoint {
                SiteEndpoint::Start => s.start(&body, &host),
                SiteEndpoint::Poll => s.poll(&body),
                SiteEndpoint::Entitlement => s.entitlement(bearer.as_deref()),
            };
            (status, answer, retry_after, lose)
        });
        if !lose {
            reply(&mut stream, status, &answer, retry_after);
        }
    }
}

fn error(code: &str) -> serde_json::Value {
    serde_json::json!({ "error": code })
}

fn reply(stream: &mut TcpStream, status: u16, body: &serde_json::Value, retry_after: Option<u64>) {
    let body = body.to_string();
    let mut head = format!(
        "HTTP/1.1 {status} -\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n",
        body.len()
    );
    if let Some(seconds) = retry_after {
        head.push_str(&format!("retry-after: {seconds}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
}

type Answer = (u16, serde_json::Value, Option<u64>);

impl State {
    /// A secret of 43 characters, as the site's are, unique and carrying the marker.
    fn secret(&mut self, kind: &str) -> String {
        let n = self.handed_out.len();
        let width = 43 - kind.len() - MARKER.len();
        let secret = format!("{kind}{MARKER}{n:0>width$}");
        self.handed_out.push(secret.clone());
        secret
    }

    fn start(&mut self, body: &serde_json::Value, host: &str) -> Answer {
        let library_id = body["library_id"].as_str().unwrap_or_default().to_owned();
        let label = body["label"].as_str().unwrap_or_default().trim().to_owned();
        let library_ok = library_id.len() == 32
            && library_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !library_ok || label.is_empty() || label.chars().count() > 64 {
            return (400, error("invalid_request"), None);
        }
        let device_code = self.secret("dc");
        let letters = b"BCDFGHJKLMNPQRSTVWXZ";
        let n = self.links.len();
        let user_code: String = (0..8)
            .map(|i| char::from(letters[(n * 7 + i * 3) % letters.len()]))
            .collect();
        let user_code = format!("{}-{}", &user_code[..4], &user_code[4..]);
        self.links.push(Link {
            device_code: device_code.clone(),
            library_id,
            label,
            answered: Answered::Waiting,
            expired: false,
        });
        (
            200,
            serde_json::json!({
                "device_code": device_code,
                "user_code": user_code,
                "verification_uri": format!("http://{host}/link"),
                "expires_in": self.expires_in,
                "interval": self.interval,
            }),
            None,
        )
    }

    fn poll(&mut self, body: &serde_json::Value) -> Answer {
        let code = body["device_code"].as_str().unwrap_or_default().to_owned();
        if code.is_empty() {
            return (400, error("invalid_request"), None);
        }
        let approve_after = self.approve_after;
        let Some(at) = self.links.iter().position(|l| l.device_code == code) else {
            return (400, error("invalid_grant"), None);
        };
        if self.links[at].expired {
            return (400, error("expired_token"), None);
        }
        if self.slow_downs > 0 {
            self.slow_downs -= 1;
            return (400, error("slow_down"), None);
        }
        let polls = self
            .requests
            .iter()
            .filter(|(e, _)| *e == SiteEndpoint::Poll)
            .count();
        let link = &mut self.links[at];
        if link.answered == Answered::Waiting && approve_after.is_some_and(|n| polls >= n) {
            link.answered = Answered::Approved;
        }
        match link.answered {
            Answered::Waiting => (400, error("authorization_pending"), None),
            Answered::Denied => (400, error("access_denied"), None),
            Answered::Collected => (400, error("invalid_grant"), None),
            Answered::Approved => {
                link.answered = Answered::Collected;
                let library_id = link.library_id.clone();
                let grant = self.secret("grant");
                self.grants.push(Grant {
                    grant: grant.clone(),
                    library_id: library_id.clone(),
                    revoked: false,
                });
                (
                    200,
                    serde_json::json!({
                        "grant": grant,
                        "library_id": library_id,
                        "token_type": "bookmole-grant",
                    }),
                    None,
                )
            }
        }
    }

    fn entitlement(&mut self, bearer: Option<&str>) -> Answer {
        let Some(grant) = self
            .grants
            .iter()
            .find(|g| Some(g.grant.as_str()) == bearer && !g.revoked)
        else {
            return (401, error("invalid_grant"), None);
        };
        (
            200,
            serde_json::json!({
                "token": self.token,
                "library_id": grant.library_id,
                "paid_until": 1_802_592_000_u64,
                "allowance": 35_000_000_000_u64,
                "iat": 1_800_000_000_u64,
                "exp": 1_800_000_600_u64,
            }),
            None,
        )
    }
}
