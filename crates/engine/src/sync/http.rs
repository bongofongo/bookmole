//! The kernel client's requests, carried to a sync server over HTTP.
//!
//! A request's target carries the library's id and the log position being read, and its headers
//! a signature, so neither appears in an error or a log line: those name the endpoint only. Nor
//! does anything of a response's body.

use std::time::Duration;

use fongo_sync_client::protocol::SEALED_CHUNK_LEN;
use fongo_sync_client::protocol::api::Route;
use fongo_sync_client::{Method, Request, Response, Transport, TransportError};
use url::{Host, Url};

use super::session::SyncError;
use crate::error::{EngineError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A server that stops sending mid-answer is given up on after this long without a byte.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A whole request, answer included: long enough for a page at [`PAGE_LIMIT`] over a slow link,
/// short enough that a server trickling bytes cannot hold a sync for ever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

/// The largest answer to a read of the log. A page's size is bounded only by capabilities a
/// server may leave out (`max_page_batches`, `max_batch_bytes`, `max_page_bytes`; absent means
/// unlimited), so no legitimate maximum is knowable here: this is a fixed ceiling, far above what
/// a page of a real library reaches. A page over it fails the sync rather than exhaust memory.
const PAGE_LIMIT: usize = 128 << 20;
/// The largest answer to a read of a stored file's chunk: one sealed chunk.
const CHUNK_LIMIT: usize = SEALED_CHUNK_LEN;
/// The largest answer of the device routes: a read of the list, an added device and a removal are
/// each answered with the whole list. A record, removed ones included, is about 440 bytes, so this
/// holds some 38,000.
const DEVICES_LIMIT: usize = 16 << 20;
/// What the answer to a query or a claim of blob ids, which lists some of the ids sent, may hold
/// beyond twice the length of the request: the same ids laid out with any indent and line ends.
const ID_LIST_SLACK: usize = 4 << 10;
/// The largest answer to anything else, and the least to a query or a claim of blob ids:
/// capabilities, an append's sequence number, an error. All are small JSON.
const JSON_LIMIT: usize = 1 << 20;

#[derive(Debug, Clone, Copy)]
struct Limits {
    page: usize,
    json: usize,
}

const LIMITS: Limits = Limits {
    page: PAGE_LIMIT,
    json: JSON_LIMIT,
};

/// The server's origin, `scheme://host[:port]`, which the client's targets are appended to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Origin(String);

impl Origin {
    /// Accepts an `http` or `https` address with nothing after the host but an optional `/`:
    /// requests are signed over their target as written, so a server under a further path
    /// cannot verify them. The error never repeats the address, which may hold anything typed.
    pub(crate) fn parse(server_url: &str) -> Result<Origin> {
        Origin::parse_named(server_url, "the sync server's address")
    }

    /// [`Origin::parse`] for the hosted site's address, whose refusals name the site.
    pub(crate) fn parse_site(site_url: &str) -> Result<Origin> {
        Origin::parse_named(site_url, "the site's address")
    }

    fn parse_named(server_url: &str, what: &str) -> Result<Origin> {
        let refuse = |why: &str| Err(EngineError::InvalidInput(format!("{what} {why}")));
        let Ok(url) = Url::parse(server_url.trim()) else {
            return refuse("is not a web address");
        };
        if !matches!(url.scheme(), "http" | "https") {
            return refuse("must start with https:// or http://");
        }
        if url.host_str().is_none_or(str::is_empty) {
            return refuse("names no host");
        }
        if !url.username().is_empty() || url.password().is_some() {
            return refuse("must not carry a user name or password");
        }
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return refuse("must be the server's root, with nothing after the host");
        }
        Ok(Origin(url.origin().ascii_serialization()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Refuses plain `http://` to a host that is neither this computer nor on a private
    /// network, judged by the address as written: `localhost`, or an IP address that is loopback,
    /// private (RFC 1918), link-local, an IPv6 unique local address (fc00::/7) or IPv6 link-local
    /// (fe80::/10). A name is not resolved, so `http://` to any other name is refused.
    pub(crate) fn require_secure(&self) -> Result<()> {
        let Ok(url) = Url::parse(&self.0) else {
            return Err(SyncError::NeedsHttps.into());
        };
        let local = match url.host() {
            _ if url.scheme() == "https" => true,
            Some(Host::Domain(name)) => name == "localhost",
            Some(Host::Ipv4(ip)) => local_v4(ip),
            Some(Host::Ipv6(ip)) => match ip.to_ipv4_mapped() {
                Some(ip) => local_v4(ip),
                None => {
                    let first = ip.segments()[0];
                    ip.is_loopback() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
                }
            },
            None => false,
        };
        if local {
            Ok(())
        } else {
            Err(SyncError::NeedsHttps.into())
        }
    }
}

impl Origin {
    /// `builder`, with no proxy for plain `http://`: such an address is on this computer or a
    /// private network, and a proxy would carry what is sent, unencrypted, out of it.
    pub(crate) fn client(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        if self.0.starts_with("http://") {
            builder.no_proxy()
        } else {
            builder
        }
    }
}

fn local_v4(ip: std::net::Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

/// No retries: the client decides what a failed request means, and the next sync tries again.
pub(crate) struct HttpTransport {
    client: reqwest::Client,
    origin: Origin,
    limits: Limits,
}

impl HttpTransport {
    /// Refuses an origin [`Origin::require_secure`] refuses.
    pub(crate) fn new(origin: Origin) -> Result<HttpTransport> {
        origin.require_secure()?;
        let client = origin
            .client(builder(CONNECT_TIMEOUT, READ_TIMEOUT, REQUEST_TIMEOUT))
            .build()?;
        Ok(HttpTransport {
            client,
            origin,
            limits: LIMITS,
        })
    }

    #[cfg(test)]
    fn with_limits(origin: Origin, page: usize, json: usize) -> HttpTransport {
        HttpTransport {
            limits: Limits { page, json },
            ..HttpTransport::with_timeout(origin, Duration::from_secs(5))
        }
    }

    #[cfg(test)]
    fn with_timeout(origin: Origin, timeout: Duration) -> HttpTransport {
        let client = builder(timeout, timeout, timeout)
            .no_proxy()
            .build()
            .unwrap();
        HttpTransport {
            client,
            origin,
            limits: LIMITS,
        }
    }
}

/// A redirect would carry the signed headers to a target they were not signed for, perhaps on
/// another host, so none is followed: a 3xx is handed to the client as the answer. Responses are
/// never decompressed (reqwest is built without gzip), so a body's size on the wire is its size.
pub(super) fn builder(
    connect: Duration,
    read: Duration,
    request: Duration,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("bookmole/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(connect)
        .read_timeout(read)
        .timeout(request)
        .redirect(reqwest::redirect::Policy::none())
}

/// Why a request got no response. Says nothing of where it was going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum HttpFailure {
    #[error("the sync server did not answer in time")]
    Timeout,
    #[error("could not connect to the sync server")]
    Connect,
    #[error("the request to the sync server failed")]
    Request,
    #[error("the sync server's answer could not be read")]
    Body,
    #[error("the sync server's answer is larger than any it should send")]
    TooLarge,
}

impl HttpFailure {
    fn of(e: &reqwest::Error) -> HttpFailure {
        if e.is_timeout() {
            HttpFailure::Timeout
        } else if e.is_connect() {
            HttpFailure::Connect
        } else if e.is_body() || e.is_decode() {
            HttpFailure::Body
        } else {
            HttpFailure::Request
        }
    }
}

/// Whether `e` came before any byte of the request was written: it could not be built, or no
/// connection was made for it (the name did not resolve, the port refused, the TLS handshake
/// failed, or connecting timed out). A request is handed to a connection only once it is made,
/// so a later failure may follow a partial write, as may the whole request's timeout.
fn unsent(e: &reqwest::Error) -> bool {
    e.is_builder() || e.is_connect()
}

/// Whether a request failed because the server's answer was longer than any it should send: the
/// server was reached, and answered wrongly.
pub(super) fn answered_too_much(error: &TransportError) -> bool {
    std::error::Error::source(error).and_then(|e| e.downcast_ref::<HttpFailure>())
        == Some(&HttpFailure::TooLarge)
}

/// The endpoint a target names, for logs: never its library id or query.
fn endpoint(target: &str) -> &'static str {
    match Route::parse(target) {
        Some((Route::Capabilities, _)) => "capabilities",
        Some((Route::Libraries, _)) => "libraries",
        Some((Route::Devices(_), _)) => "devices",
        Some((Route::Batches(_), _)) => "batches",
        Some((Route::Notifications(_), _)) => "notifications",
        Some((Route::RemoveDevice(_), _)) => "remove device",
        Some((Route::Status(_), _)) => "status",
        Some((Route::Entitlement(_), _)) => "entitlement",
        Some(_) => "other",
        None => "unknown",
    }
}

/// The body, refused once it passes `limit` bytes whatever its `Content-Length` said.
pub(super) async fn read_body(
    mut response: reqwest::Response,
    limit: usize,
) -> std::result::Result<Vec<u8>, HttpFailure> {
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(HttpFailure::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| HttpFailure::of(&e))? {
        if chunk.len() > limit - body.len() {
            return Err(HttpFailure::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

impl Transport for HttpTransport {
    async fn send(&self, request: Request) -> std::result::Result<Response, TransportError> {
        let endpoint = endpoint(&request.target);
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
        };
        let mut builder = self.client.request(
            method,
            format!("{}{}", self.origin.as_str(), request.target),
        );
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        let sent = request.body.len();
        if request.method == Method::Post {
            builder = builder.body(request.body);
        }
        let fail = |e: reqwest::Error| {
            let failure = HttpFailure::of(&e);
            tracing::debug!(endpoint, %failure, "sync request got no response");
            if unsent(&e) {
                TransportError::unsent(failure)
            } else {
                TransportError::new(failure)
            }
        };
        let response = builder.send().await.map_err(fail)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
            })
            .collect();
        let limit = match (Route::parse(&request.target), request.method) {
            (Some((Route::Batches(_), _)), Method::Get) => self.limits.page,
            (Some((Route::BlobChunk(..), _)), Method::Get) => CHUNK_LIMIT,
            (Some((Route::Devices(_) | Route::RemoveDevice(_), _)), _) => DEVICES_LIMIT,
            (Some((Route::BlobsQuery(_) | Route::BlobsClaim(_), _)), Method::Post) => {
                self.limits.json.max(2 * sent + ID_LIST_SLACK)
            }
            _ => self.limits.json,
        };
        let body = read_body(response, limit).await.map_err(|failure| {
            tracing::debug!(endpoint, status, %failure, "sync server's answer was not read");
            TransportError::new(failure)
        })?;
        if !(200..300).contains(&status) {
            tracing::debug!(endpoint, status, "sync server refused a request");
        }
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
    use wiremock::matchers::{body_bytes, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const LIBRARY: &str = "0123456789abcdef0123456789abcdef";

    fn transport(server: &MockServer, timeout: Duration) -> HttpTransport {
        HttpTransport::with_timeout(Origin::parse(&server.uri()).unwrap(), timeout)
    }

    fn read(after: u64) -> Request {
        Request {
            method: Method::Get,
            target: format!("/v1/libraries/{LIBRARY}/batches?after={after}&limit=4"),
            headers: vec![
                ("x-fongo-device", "d1".into()),
                ("x-fongo-signature", "c2lnbmVk".into()),
            ],
            body: Vec::new(),
        }
    }

    #[test]
    fn a_server_address_is_an_origin_and_a_refusal_never_repeats_it() {
        for (given, origin) in [
            ("https://sync.example.test", "https://sync.example.test"),
            ("https://sync.example.test/", "https://sync.example.test"),
            (
                "  https://Sync.Example.Test:8443/ ",
                "https://sync.example.test:8443",
            ),
            ("http://192.0.2.7:8080", "http://192.0.2.7:8080"),
        ] {
            assert_eq!(Origin::parse(given).unwrap().as_str(), origin, "{given}");
        }
        for given in [
            "sync.example.test",
            "ftp://sync.example.test",
            "https://reader:hunter2@sync.example.test",
            "https://sync.example.test/bookmole",
            "https://sync.example.test/?token=hunter2",
            "https://sync.example.test/#hunter2",
            "file:///hunter2",
        ] {
            let refused = Origin::parse(given).unwrap_err().to_string();
            assert!(matches!(
                Origin::parse(given),
                Err(EngineError::InvalidInput(_))
            ));
            assert!(
                !refused.contains("hunter2") && !refused.contains("example.test"),
                "{refused}"
            );
        }
    }

    /// Plain http only to this computer and private networks, judged by the address: each range's
    /// edges inside and just outside it.
    #[test]
    fn plain_http_is_accepted_only_for_this_computer_and_private_networks() {
        use std::net::Ipv4Addr;
        let v4 = |a, b, c, d| format!("http://{}:8080", Ipv4Addr::new(a, b, c, d));
        let accepted = [
            "https://sync.example.test".to_owned(),
            "https://192.0.2.7".to_owned(),
            "http://localhost:8080".to_owned(),
            "http://LOCALHOST".to_owned(),
            v4(127, 0, 0, 1),
            v4(127, 255, 255, 254),
            v4(10, 0, 0, 0),
            v4(10, 255, 255, 255),
            v4(172, 16, 0, 0),
            v4(172, 31, 255, 255),
            v4(192, 168, 0, 0),
            v4(192, 168, 255, 255),
            v4(169, 254, 0, 1),
            "http://[::1]:8080".to_owned(),
            "http://[fc00::1]".to_owned(),
            "http://[fdff:ffff::1]".to_owned(),
            "http://[fe80::1]".to_owned(),
            "http://[febf::1]".to_owned(),
            format!("http://[::ffff:{}]", Ipv4Addr::new(10, 1, 2, 3)),
        ];
        let refused = [
            "http://sync.example.test".to_owned(),
            "http://localhost.example.test".to_owned(),
            "http://192.0.2.7".to_owned(),
            "http://198.51.100.7:8080".to_owned(),
            v4(11, 0, 0, 1),
            v4(9, 255, 255, 255),
            v4(172, 15, 255, 255),
            v4(172, 32, 0, 0),
            v4(192, 167, 255, 255),
            v4(192, 169, 0, 0),
            v4(169, 253, 255, 255),
            v4(169, 255, 0, 0),
            v4(0, 0, 0, 0),
            v4(128, 0, 0, 1),
            "http://[2001:db8::1]".to_owned(),
            "http://[fbff::1]".to_owned(),
            "http://[fe00::1]".to_owned(),
            "http://[fec0::1]".to_owned(),
            "http://[::]".to_owned(),
            "http://[::ffff:192.0.2.1]".to_owned(),
        ];
        for given in &accepted {
            let origin = Origin::parse(given).unwrap();
            assert!(origin.require_secure().is_ok(), "{given}");
            assert!(HttpTransport::new(origin).is_ok(), "{given}");
        }
        for given in &refused {
            let origin = Origin::parse(given).unwrap();
            let refusal = origin.require_secure().unwrap_err();
            assert!(
                matches!(refusal, EngineError::Sync(SyncError::NeedsHttps)),
                "{given}"
            );
            assert!(refusal.to_string().contains("https://"));
            assert!(HttpTransport::new(origin).is_err(), "{given}");
        }
    }

    #[tokio::test]
    async fn a_request_reaches_the_server_as_the_client_wrote_it() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/libraries/{LIBRARY}/batches")))
            .and(query_param("after", "3"))
            .and(query_param("limit", "4"))
            .and(header("x-fongo-signature", "c2lnbmVk"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/octet-stream")
                    .set_body_bytes(vec![1, 2, 3]),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/libraries/{LIBRARY}/batches")))
            .and(header("content-type", "application/octet-stream"))
            .and(body_bytes(vec![9, 8, 7]))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"seq":5}"#))
            .mount(&server)
            .await;

        let t = transport(&server, Duration::from_secs(5));
        let got = t.send(read(3)).await.unwrap();
        assert_eq!(got.status, 200);
        assert_eq!(got.body, [1, 2, 3]);
        assert!(
            got.headers
                .contains(&("content-type".into(), "application/octet-stream".into()))
        );
        let posted = t
            .send(Request {
                method: Method::Post,
                target: format!("/v1/libraries/{LIBRARY}/batches"),
                headers: vec![("content-type", "application/octet-stream".into())],
                body: vec![9, 8, 7],
            })
            .await
            .unwrap();
        assert_eq!(posted.body, br#"{"seq":5}"#);

        let seen = server.received_requests().await.unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            (seen[0].url.path(), seen[0].url.query()),
            (
                format!("/v1/libraries/{LIBRARY}/batches").as_str(),
                Some("after=3&limit=4")
            )
        );
        let agent = seen[0].headers.get("user-agent").unwrap().to_str().unwrap();
        assert_eq!(agent, concat!("bookmole/", env!("CARGO_PKG_VERSION")));
        assert!(seen[0].body.is_empty());
        for request in &seen {
            assert!(request.headers.get("cookie").is_none());
            assert!(request.headers.get("authorization").is_none());
        }
    }

    #[tokio::test]
    async fn a_refusal_is_a_response_and_a_redirect_is_not_followed() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/capabilities"))
            .respond_with(
                ResponseTemplate::new(409).set_body_string(r#"{"code":"library_exists"}"#),
            )
            .mount(&server)
            .await;
        Mock::given(path(format!("/v1/libraries/{LIBRARY}/batches")))
            .respond_with(
                ResponseTemplate::new(307).insert_header("location", "https://elsewhere.test/"),
            )
            .mount(&server)
            .await;
        let t = transport(&server, Duration::from_secs(5));
        let refused = t
            .send(Request {
                method: Method::Get,
                target: "/v1/capabilities".into(),
                headers: Vec::new(),
                body: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(refused.status, 409);
        assert_eq!(refused.body, br#"{"code":"library_exists"}"#);
        assert_eq!(t.send(read(0)).await.unwrap().status, 307);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    const PAGE: usize = 64 << 10;
    const JSON: usize = 1 << 10;

    fn capabilities() -> Request {
        Request {
            method: Method::Get,
            target: "/v1/capabilities".into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn too_large(result: std::result::Result<Response, TransportError>) -> bool {
        result.is_err_and(|e| {
            let text = e.to_string();
            assert!(!text.contains("after=") && !text.contains("xxxx"), "{text}");
            e.into_inner().downcast_ref::<HttpFailure>() == Some(&HttpFailure::TooLarge)
        })
    }

    /// A server that answers one request with `response` exactly as given, whatever it says.
    fn answering_with(response: Vec<u8>) -> Origin {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = Origin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 1024];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => seen.extend_from_slice(&buf[..n]),
                }
            }
            let _ = socket.write_all(&response);
        });
        origin
    }

    fn chunked(total: usize) -> Vec<u8> {
        let mut out =
            b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n".to_vec();
        let mut left = total;
        while left > 0 {
            let n = left.min(1000);
            out.extend_from_slice(format!("{n:x}\r\n").as_bytes());
            out.extend(std::iter::repeat_n(b'x', n));
            out.extend_from_slice(b"\r\n");
            left -= n;
        }
        out.extend_from_slice(b"0\r\n\r\n");
        out
    }

    #[tokio::test]
    async fn an_answer_at_its_limit_is_read_and_one_past_it_is_refused() {
        let server = MockServer::start().await;
        for (size, at) in [(PAGE, 1), (PAGE + 1, 2)] {
            Mock::given(method("GET"))
                .and(path(format!("/v1/libraries/{LIBRARY}/batches")))
                .and(query_param("after", at.to_string()))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; size]))
                .mount(&server)
                .await;
        }
        Mock::given(path("/v1/capabilities"))
            .respond_with(ResponseTemplate::new(500).set_body_bytes(vec![b'x'; JSON + 1]))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; JSON]))
            .mount(&server)
            .await;
        let t = HttpTransport::with_limits(Origin::parse(&server.uri()).unwrap(), PAGE, JSON);
        assert_eq!(t.send(read(1)).await.unwrap().body.len(), PAGE);
        assert!(too_large(t.send(read(2)).await));
        assert!(too_large(t.send(capabilities()).await));
        let appended = t
            .send(Request {
                method: Method::Post,
                target: format!("/v1/libraries/{LIBRARY}/batches"),
                headers: Vec::new(),
                body: vec![1],
            })
            .await
            .unwrap();
        assert_eq!(appended.body.len(), JSON);
    }

    fn sized(total: usize) -> Vec<u8> {
        let mut out =
            format!("HTTP/1.1 200 OK\r\ncontent-length: {total}\r\nconnection: close\r\n\r\n")
                .into_bytes();
        out.extend(std::iter::repeat_n(b'x', total));
        out
    }

    fn get(target: String) -> Request {
        Request {
            method: Method::Get,
            target,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn post(target: String, body: Vec<u8>) -> Request {
        Request {
            method: Method::Post,
            target,
            headers: Vec::new(),
            body,
        }
    }

    /// A list of blob ids may come back twice as long as the ids sent, the device list up to 16 MiB
    /// from each device route and a stored file's chunk as one sealed chunk.
    #[tokio::test]
    async fn an_answer_that_can_honestly_be_long_has_a_bound_of_its_own() {
        let sent = 4 * JSON;
        let server = MockServer::start().await;
        for (route, body, size) in [
            ("query", b'a', 2 * sent + ID_LIST_SLACK),
            ("claim", b'b', 2 * sent + ID_LIST_SLACK + 1),
            ("retire", b'c', JSON + 1),
        ] {
            Mock::given(method("POST"))
                .and(path(format!("/v1/libraries/{LIBRARY}/blobs/{route}")))
                .and(body_bytes(vec![body; sent]))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; size]))
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(body_bytes(vec![b'd']))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 8 * JSON]))
            .mount(&server)
            .await;
        let t = HttpTransport::with_limits(Origin::parse(&server.uri()).unwrap(), PAGE, JSON);
        let ids = |route: &str, body: Vec<u8>| {
            post(format!("/v1/libraries/{LIBRARY}/blobs/{route}"), body)
        };
        let at_limit = t.send(ids("query", vec![b'a'; sent])).await.unwrap();
        assert_eq!(at_limit.body.len(), 2 * sent + ID_LIST_SLACK);
        assert!(too_large(t.send(ids("claim", vec![b'b'; sent])).await));
        assert!(too_large(t.send(ids("retire", vec![b'c'; sent])).await));
        let roomy =
            HttpTransport::with_limits(Origin::parse(&server.uri()).unwrap(), PAGE, 8 * JSON);
        let small = roomy.send(ids("query", vec![b'd'])).await.unwrap();
        assert_eq!(
            small.body.len(),
            8 * JSON,
            "a short list may be answered at the JSON bound"
        );

        let t = |origin| HttpTransport::with_limits(origin, PAGE, JSON);
        let devices = format!("/v1/libraries/{LIBRARY}/devices");
        let chunk = format!("/v1/libraries/{LIBRARY}/blobs/{}/chunks/0", "ab".repeat(32));
        for (request, limit) in [
            (get(devices.clone()), DEVICES_LIMIT),
            (post(devices.clone(), b"{}".to_vec()), DEVICES_LIMIT),
            (
                post(format!("{devices}/remove"), b"{}".to_vec()),
                DEVICES_LIMIT,
            ),
            (get(chunk), CHUNK_LIMIT),
        ] {
            let target = request.target.clone();
            let at_limit = t(answering_with(sized(limit))).send(request.clone()).await;
            assert_eq!(at_limit.unwrap().body.len(), limit, "{target}");
            let past = t(answering_with(chunked(limit + 1))).send(request).await;
            assert!(too_large(past), "{target}");
        }
    }

    /// A server that answers a query or a claim with every id sent, laid out with a four-space
    /// indent and CRLF line ends, is read well past the point where the JSON bound alone holds such
    /// an answer.
    #[tokio::test]
    async fn every_id_sent_comes_back_however_the_answer_is_laid_out() {
        use fongo_sync_client::protocol::BlobId;
        use fongo_sync_client::protocol::api::{BlobIds, CompleteBlobs};
        use serde::Serialize;

        let server = MockServer::start().await;
        let t = HttpTransport::new(Origin::parse(&server.uri()).unwrap()).unwrap();
        for (route, n) in [("query", 16_000_u64), ("claim", 20_000)] {
            let ids: Vec<BlobId> = (0..n)
                .map(|i| {
                    let mut id = [0; 32];
                    id[..8].copy_from_slice(&i.to_be_bytes());
                    BlobId(id)
                })
                .collect();
            let request = serde_json::to_vec(&BlobIds { ids: ids.clone() }).unwrap();
            let mut laid_out = Vec::new();
            CompleteBlobs { complete: ids }
                .serialize(&mut serde_json::Serializer::with_formatter(
                    &mut laid_out,
                    serde_json::ser::PrettyFormatter::with_indent(b"    "),
                ))
                .unwrap();
            let answer = String::from_utf8(laid_out)
                .unwrap()
                .replace('\n', "\r\n")
                .into_bytes();
            assert!(answer.len() > JSON_LIMIT, "{route}: {}", answer.len());
            let target = format!("/v1/libraries/{LIBRARY}/blobs/{route}");
            Mock::given(method("POST"))
                .and(path(target.clone()))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(answer.clone()))
                .mount(&server)
                .await;
            let read = t.send(post(target, request)).await.unwrap();
            assert_eq!(read.body, answer, "{route}");
        }
    }

    #[test]
    fn an_answer_too_long_is_a_fault_of_the_server_and_no_answer_is_unreachable() {
        use super::super::session::{SyncError, engine_error};
        use crate::error::EngineError;

        let error = |failure| {
            engine_error(fongo_sync_client::Error::Transport(TransportError::new(
                failure,
            )))
        };
        assert!(
            matches!(
                error(HttpFailure::TooLarge),
                EngineError::Sync(SyncError::ServerFault(_))
            ),
            "{}",
            error(HttpFailure::TooLarge)
        );
        for failure in [
            HttpFailure::Timeout,
            HttpFailure::Connect,
            HttpFailure::Request,
            HttpFailure::Body,
        ] {
            assert!(
                matches!(error(failure), EngineError::Sync(SyncError::Unreachable)),
                "{failure}"
            );
        }
    }

    #[tokio::test]
    async fn an_answer_with_no_length_is_refused_once_it_passes_its_limit() {
        let t = |origin| HttpTransport::with_limits(origin, PAGE, JSON);
        assert!(too_large(
            t(answering_with(chunked(PAGE + 1))).send(read(0)).await
        ));
        assert!(too_large(
            t(answering_with(chunked(JSON + 1)))
                .send(capabilities())
                .await
        ));
        let at_limit = t(answering_with(chunked(PAGE))).send(read(0)).await;
        assert_eq!(at_limit.unwrap().body.len(), PAGE);
    }

    #[tokio::test]
    async fn an_answer_whose_length_understates_is_read_no_further_than_it_says() {
        let mut lying = b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n".to_vec();
        lying.extend(std::iter::repeat_n(b'x', PAGE * 4));
        let got = HttpTransport::with_limits(answering_with(lying), PAGE, JSON)
            .send(read(0))
            .await
            .unwrap();
        assert_eq!(got.body.len(), 10);

        let mut overstating = b"HTTP/1.1 200 OK\r\ncontent-length: 1000000000\r\n\r\n".to_vec();
        overstating.extend(std::iter::repeat_n(b'x', 10));
        let refused = HttpTransport::with_limits(answering_with(overstating), PAGE, JSON)
            .send(read(0))
            .await;
        assert!(too_large(refused));
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<String>>>);

    struct Collector<'a>(&'a Captured, &'a str);

    impl Visit for Collector<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let line = format!("{} {}={value:?}", self.1, field.name());
            self.0.0.lock().unwrap().push(line);
        }
    }

    impl<S: tracing::Subscriber> Layer<S> for Captured {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            event.record(&mut Collector(self, event.metadata().target()));
        }
    }

    #[test]
    fn a_failed_request_names_no_address_or_query_in_its_error_or_log() {
        let captured = Captured::default();
        let subscriber = tracing_subscriber::registry().with(captured.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let text = tracing::subscriber::with_default(subscriber, || runtime.block_on(fail_twice()));
        let lines = captured.0.lock().unwrap().clone();
        assert!(lines.len() >= 2, "{lines:?}");
        for line in lines.iter().chain(&text) {
            for secret in ["after=", LIBRARY, "c2lnbmVk"] {
                assert!(!line.contains(secret), "{secret} in {line}");
            }
        }
        let ours: Vec<&String> = lines.iter().filter(|l| l.starts_with("bookmole")).collect();
        for line in ours.iter().copied().chain(&text) {
            assert!(!line.contains("127.0.0.1"), "{line}");
        }
        assert!(ours.iter().any(|l| l.contains("batches")), "{lines:?}");
    }

    /// A request no connection was made for never left, and says so; one the server took and did
    /// not answer in time may have reached it.
    #[tokio::test]
    async fn only_a_request_no_connection_was_made_for_is_unsent() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = Origin::parse(&format!("http://{}", closed.local_addr().unwrap())).unwrap();
        drop(closed);
        let refused = HttpTransport::with_timeout(origin, Duration::from_secs(5))
            .send(read(42))
            .await
            .unwrap_err();
        assert!(refused.is_unsent(), "{refused:?}");

        let slow = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&slow)
            .await;
        let timed_out = transport(&slow, Duration::from_millis(100))
            .send(read(41))
            .await
            .unwrap_err();
        assert!(!timed_out.is_unsent(), "{timed_out:?}");
        assert_eq!(slow.received_requests().await.unwrap().len(), 1);
    }

    /// A request that times out and one with no server to reach; their errors' text.
    async fn fail_twice() -> Vec<String> {
        let slow = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&slow)
            .await;
        let timed_out = transport(&slow, Duration::from_millis(100))
            .send(read(41))
            .await
            .unwrap_err();
        let timed_out_text = timed_out.to_string();
        assert_eq!(
            timed_out.into_inner().downcast_ref::<HttpFailure>(),
            Some(&HttpFailure::Timeout)
        );

        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = Origin::parse(&format!("http://{}", closed.local_addr().unwrap())).unwrap();
        drop(closed);
        let refused = HttpTransport::with_timeout(origin, Duration::from_secs(5))
            .send(read(42))
            .await
            .unwrap_err();
        let text = refused.to_string();
        assert_eq!(
            refused.into_inner().downcast_ref::<HttpFailure>(),
            Some(&HttpFailure::Connect)
        );

        vec![timed_out_text, text]
    }
}
