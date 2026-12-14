//! A sync server in memory, enough of the protocol to carry real engines' syncs: capabilities,
//! creating a library (with an entitlement where one is required), adding, listing and removing
//! devices, appending an envelope and reading pages of the log, and, once
//! [`TestServer::offer_files`] is on, storing and serving files' chunks and a library's status.
//! [`TestServer::serve`] puts it on a loopback port, for tests that reach it over HTTP as a
//! shipped engine does.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fongo_sync_client::protocol::api::SignedWrapKey;
use fongo_sync_client::protocol::api::{
    AddDevice, Appended, BatchPage, BlobDigest, BlobIds, BlobInfo, BlobState, Capabilities,
    ClaimingAppend, CompleteBlob, CompleteBlobs, CreateLibrary, DeviceRecord, Devices, Entitlement,
    ErrorBody, ErrorCode, HaveChunk, LibraryStatus, MissingBlobs, ReadBatches, RemoveDevice,
    RetireBlobs, Route, Settled, StoredBatch,
};
use fongo_sync_client::protocol::{BlobId, SEALED_CHUNK_LEN};
use fongo_sync_client::protocol::{
    DeviceId, HEADER_DEVICE, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP, LibraryId,
    ListedMemberProof, MemberProof, PROTOCOL_VERSION, RequestAuth, VerifyingKey, verify_request,
};
use fongo_sync_client::{Method, Request, Response, Transport, TransportError};

/// Every refusal a sync server may send, for tests that decide what each means to a reader.
pub use fongo_sync_client::protocol::api::ErrorCode as RefusalCode;

#[derive(Default)]
struct Library {
    devices: Vec<DeviceRecord>,
    log: Vec<Vec<u8>>,
    blobs: HashMap<BlobId, Blob>,
    /// The library's entitlement lapsed: it takes no new envelopes until a token renews it.
    lapsed: bool,
    /// Each file's latest claim, by log position.
    claims: HashMap<BlobId, u64>,
    /// Retirements of complete files, each as of a log position.
    retirements: Vec<(BlobId, u64)>,
    /// How far each device has settled, by its key.
    settled: HashMap<[u8; 32], u64>,
}

/// A file's stored chunks, complete or still being uploaded.
struct Blob {
    info: BlobInfo,
    chunks: BTreeMap<u64, Vec<u8>>,
    complete: bool,
}

impl Library {
    fn used(&self) -> u64 {
        self.blobs
            .values()
            .flat_map(|b| b.chunks.values())
            .map(|c| c.len() as u64)
            .sum()
    }
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each switches one server behaviour on alone"
)]
struct State {
    libraries: HashMap<LibraryId, Library>,
    requests: usize,
    /// Reads see the log only this far, as from a replica of the server that lags.
    horizon: Option<usize>,
    /// The request with this number, counted from 1, never gets an answer.
    hang_at: Option<usize>,
    /// The request with this number to arrive waits for a release before it is answered.
    hold_at: Option<usize>,
    /// The next request to this endpoint waits for a release before it is answered.
    hold_on: Option<&'static str>,
    /// Requests that have arrived, answered or not.
    arrived: usize,
    /// Every request's endpoint, in the order they arrived.
    endpoints: Vec<&'static str>,
    /// The request with this number, counted from 1, is carried out but its answer is lost.
    lose_answer_at: Option<usize>,
    /// Every append is refused with this code.
    refuse_appends: Option<ErrorCode>,
    /// Every device added is refused with this code.
    refuse_adds: Option<ErrorCode>,
    /// Every request naming this library is refused with this code.
    refuse_library: Option<(LibraryId, ErrorCode)>,
    /// The largest envelope the server says it accepts, in place of a mebibyte.
    max_batch_bytes: Option<u64>,
    /// The server takes files.
    blobs: bool,
    /// Stored file bytes a library may hold; past it, writes that store bytes are refused.
    allowance: Option<u64>,
    /// The `n`-th request to this endpoint, counted from 1, is lost before it arrives.
    drop_at: Option<(&'static str, usize)>,
    /// The `n`-th request to this endpoint, counted from 1, fails as one that never left the
    /// device.
    unsent_at: Option<(&'static str, usize)>,
    /// Each read of a library's devices leaves out the device asking (`Some(false)`) or lists it
    /// removed (`Some(true)`).
    hides_asker: Option<bool>,
    /// The `n`-th request to this endpoint, counted from 1, is answered with a body that is not
    /// JSON.
    garble_at: Option<(&'static str, usize)>,
    /// Every chunk served has one byte changed.
    tamper_chunks: bool,
    /// Every request to a file's route is refused with this status and code.
    refuse_files: Option<(u16, &'static str)>,
    /// Most devices not removed a library may list.
    max_devices: Option<u32>,
    /// Offers removing a device.
    offers_removal: bool,
    /// Creating a library needs one of `tokens`.
    requires_entitlement: bool,
    /// The entitlement tokens the server takes, for any library.
    tokens: HashSet<String>,
    /// A removal is answered with a list that lacks the device named, and removes nothing.
    loses_removals: bool,
    /// The protocol versions the server says it serves, in place of this build's alone.
    protocols: Option<Vec<u32>>,
}

/// Cheap to clone; every clone is the same server.
#[derive(Clone, Default)]
pub struct TestServer(Arc<Mutex<State>>, Arc<Hold>);

/// A request held before it is answered, until [`TestServer::release`].
#[derive(Default)]
struct Hold {
    reached: tokio::sync::Notify,
    released: tokio::sync::Notify,
}

const PAGE_BATCHES: u32 = 2;
const SKEW: u64 = 300;

impl TestServer {
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }

    /// Requests the server has answered.
    pub fn requests(&self) -> usize {
        self.with(|s| s.requests)
    }

    /// Every library the server holds.
    pub fn libraries(&self) -> Vec<LibraryId> {
        self.with(|s| s.libraries.keys().copied().collect())
    }

    /// Envelopes in every library's log.
    pub fn log_len(&self) -> usize {
        self.with(|s| s.libraries.values().map(|l| l.log.len()).sum())
    }

    /// Every envelope appended, in the order the log holds them.
    pub fn envelopes(&self) -> Vec<Vec<u8>> {
        self.with(|s| s.libraries.values().flat_map(|l| l.log.clone()).collect())
    }

    /// The `n`-th request from now on, counted from 1, is never answered.
    pub fn hang_at(&self, n: Option<usize>) {
        self.with(|s| s.hang_at = n.map(|n| s.requests + n));
    }

    /// The `n`-th request from now on, counted from 1, is carried out, but its answer never comes.
    pub fn lose_answer_at(&self, n: usize) {
        self.with(|s| s.lose_answer_at = Some(s.requests + n));
    }

    /// Refuses every append with `code` from now on, or no longer.
    pub fn refuse_appends(&self, code: Option<ErrorCode>) {
        self.with(|s| s.refuse_appends = code);
    }

    /// Refuses every device added with `code` from now on, or no longer.
    pub fn refuse_adds(&self, code: Option<ErrorCode>) {
        self.with(|s| s.refuse_adds = code);
    }

    /// Offers from now on removing a device, or no longer.
    pub fn offer_removal(&self, offered: bool) {
        self.with(|s| s.offers_removal = offered);
    }

    /// From now on a library is created only with an entitlement, and `token` is one the server
    /// takes, for any library; a token presented renews a lapsed library.
    pub fn require_entitlement(&self, token: &str) {
        self.with(|s| {
            s.requires_entitlement = true;
            s.tokens.insert(token.to_owned());
        });
    }

    /// Every library's entitlement lapses: appends are refused `not_entitled` and reads served,
    /// until a token is presented.
    pub fn lapse(&self) {
        self.with(|s| {
            for library in s.libraries.values_mut() {
                library.lapsed = true;
            }
        });
    }

    /// Allows at most `n` devices not removed in a library from now on.
    pub fn max_devices(&self, n: u32) {
        self.with(|s| s.max_devices = Some(n));
    }

    /// Says from now on that the server serves these protocol versions, the last its own, and
    /// still answers as it does.
    pub fn serve_protocols(&self, versions: Vec<u32>) {
        self.with(|s| s.protocols = Some(versions));
    }

    /// Answers each removal from now on with a list that lacks the device named, removing
    /// nothing, as a server that misbehaves would; or no longer.
    pub fn lose_removals(&self, lose: bool) {
        self.with(|s| s.loses_removals = lose);
    }

    /// Takes files from now on, or no longer.
    pub fn offer_files(&self, on: bool) {
        self.with(|s| s.blobs = on);
    }

    /// Lets every library store at most `bytes` of files, or any amount.
    pub fn allowance(&self, bytes: Option<u64>) {
        self.with(|s| s.allowance = bytes);
    }

    /// The `n`-th request from now on to `endpoint`, counted from 1, never reaches the server:
    /// the connection is lost.
    pub fn drop_at(&self, endpoint: &'static str, n: usize) {
        self.with(|s| {
            let seen = s.endpoints.iter().filter(|e| **e == endpoint).count();
            s.drop_at = Some((endpoint, seen + n));
        });
    }

    /// The `n`-th request from now on to `endpoint`, counted from 1, fails as one no connection
    /// was made for, so it never left the device.
    pub fn never_send_at(&self, endpoint: &'static str, n: usize) {
        self.with(|s| {
            let seen = s.endpoints.iter().filter(|e| **e == endpoint).count();
            s.unsent_at = Some((endpoint, seen + n));
        });
    }

    /// Answers each read of a library's devices from now on with a list that leaves out the
    /// device asking (`Some(false)`) or lists it removed (`Some(true)`), as a server answering
    /// across a removal would; or as it is (`None`).
    pub fn hide_asker(&self, removed: Option<bool>) {
        self.with(|s| s.hides_asker = removed);
    }

    /// The `n`-th request from now on to `endpoint`, counted from 1, is answered `200` with a
    /// body that is not JSON.
    pub fn garble_at(&self, endpoint: &'static str, n: usize) {
        self.with(|s| {
            let seen = s.endpoints.iter().filter(|e| **e == endpoint).count();
            s.garble_at = Some((endpoint, seen + n));
        });
    }

    /// Serves every chunk with one byte changed from now on, or no longer.
    pub fn tamper_chunks(&self, on: bool) {
        self.with(|s| s.tamper_chunks = on);
    }

    /// Refuses every request naming `library` with `code` from now on, or no longer, as a server
    /// that deleted the library would.
    pub fn refuse_library(&self, refusal: Option<(LibraryId, ErrorCode)>) {
        self.with(|s| s.refuse_library = refusal);
    }

    /// Refuses every request to a file's route with `status` and `code` from now on, or no longer.
    pub fn refuse_files(&self, refusal: Option<(u16, &'static str)>) {
        self.with(|s| s.refuse_files = refusal);
    }

    /// Deletes each complete file the protocol lets a server delete once its wait has passed: one
    /// with a retirement through a position above its latest claim, that every device neither
    /// removed nor the recovery key has settled at or past. The wait itself is not kept: calling
    /// this is its passing. How many it deleted.
    pub fn sweep(&self) -> usize {
        self.with(|s| {
            let mut deleted = 0;
            for library in s.libraries.values_mut() {
                let floor = library
                    .devices
                    .iter()
                    .filter(|d| !d.recovery && !d.removed)
                    .map(|d| {
                        library
                            .settled
                            .get(&d.public_key.to_bytes())
                            .copied()
                            .unwrap_or(0)
                    })
                    .min()
                    .unwrap_or(0);
                let due: Vec<BlobId> = library
                    .retirements
                    .iter()
                    .filter(|(id, through)| {
                        library.claims.get(id).copied().unwrap_or(0) < *through && *through <= floor
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for id in due {
                    if library.blobs.remove(&id).is_some() {
                        deleted += 1;
                    }
                    library.retirements.retain(|(r, _)| *r != id);
                    library.claims.remove(&id);
                }
            }
            deleted
        })
    }

    /// Files every library holds complete.
    pub fn files(&self) -> usize {
        self.with(|s| {
            s.libraries
                .values()
                .map(|l| l.blobs.values().filter(|b| b.complete).count())
                .sum()
        })
    }

    /// Requests so far to `endpoint`.
    pub fn count(&self, endpoint: &str) -> usize {
        self.with(|s| s.endpoints.iter().filter(|e| **e == endpoint).count())
    }

    /// Says from now on that it accepts envelopes of at most `bytes`.
    pub fn max_batch_bytes(&self, bytes: u64) {
        self.with(|s| s.max_batch_bytes = Some(bytes));
    }

    /// Keeps only the first `n` envelopes of every library's log, as a server restored from an
    /// older backup would.
    pub fn roll_back_to(&self, n: usize) {
        self.with(|s| {
            for library in s.libraries.values_mut() {
                library.log.truncate(n);
            }
        });
    }

    /// Appends `envelope` as it is to every library's log.
    pub fn append_raw(&self, envelope: &[u8]) {
        self.with(|s| {
            for library in s.libraries.values_mut() {
                library.log.push(envelope.to_vec());
            }
        });
    }

    /// The `n`-th request to arrive from now on waits until [`TestServer::release`].
    pub fn hold_at(&self, n: usize) {
        self.with(|s| s.hold_at = Some(s.arrived + n));
    }

    /// The next request to `endpoint` waits until [`TestServer::release`].
    pub fn hold_on(&self, endpoint: &'static str) {
        self.with(|s| s.hold_on = Some(endpoint));
    }

    /// Returns once the held request has arrived.
    pub async fn held(&self) {
        let reached = self.1.reached.notified();
        if self.with(|s| s.hold_at.is_some_and(|at| s.arrived >= at)) {
            return;
        }
        reached.await;
    }

    pub fn release(&self) {
        self.with(|s| s.hold_at = None);
        self.1.released.notify_waiters();
    }

    /// Requests that have arrived, answered or not.
    pub fn arrived(&self) -> usize {
        self.with(|s| s.arrived)
    }

    /// The endpoint of every request so far, in order.
    pub fn endpoints(&self) -> Vec<&'static str> {
        self.with(|s| s.endpoints.clone())
    }

    /// Appends `n` copies of the last envelope of every library's log, as if its device had sent
    /// the same changes again and again.
    pub fn repeat_last(&self, n: usize) {
        self.with(|s| {
            for library in s.libraries.values_mut() {
                if let Some(last) = library.log.last().cloned() {
                    library.log.extend(std::iter::repeat_n(last, n));
                }
            }
        });
    }

    /// Reads see only the first `horizon` envelopes of a log, or all of it.
    pub fn lag_reads(&self, horizon: Option<usize>) {
        self.with(|s| s.horizon = horizon);
    }

    /// Adds `n` removed devices to every library; the length of a library's device list as JSON.
    pub fn pad_devices(&self, n: usize) -> usize {
        self.with(|s| {
            let mut listed = 0;
            for library in s.libraries.values_mut() {
                for _ in 0..n {
                    let key = fongo_sync_client::protocol::generate_signing_key()
                        .unwrap()
                        .verifying_key();
                    let mut removed = record(key, None, None);
                    removed.removed = true;
                    library.devices.push(removed);
                }
                listed = serde_json::to_vec(&Devices {
                    devices: library.devices.clone(),
                })
                .unwrap()
                .len();
            }
            listed
        })
    }

    /// Devices every library lists, recovery keys left out.
    pub fn devices(&self) -> usize {
        self.with(|s| {
            s.libraries
                .values()
                .flat_map(|l| &l.devices)
                .filter(|d| !d.recovery)
                .count()
        })
    }

    /// This server on a loopback port, over HTTP/1.1, until the returned handle is dropped.
    pub fn serve(&self) -> std::io::Result<HttpServer> {
        let server = self.clone();
        serve_with(Arc::new(move |stream| answer(&server, stream)))
    }
}

/// `answer` on a loopback port, each connection on a thread of its own, until the returned
/// handle is dropped.
pub(crate) fn serve_with(
    answer: Arc<dyn Fn(TcpStream) + Send + Sync>,
) -> std::io::Result<HttpServer> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let accepting = std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stopping.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(stream) = stream {
                let answer = answer.clone();
                std::thread::spawn(move || answer(stream));
            }
        }
    });
    Ok(HttpServer {
        addr,
        stop,
        accepting: Some(accepting),
    })
}

/// A [`TestServer`] served on a loopback port. Each connection carries one request and is closed
/// after its answer. Dropping it stops the server.
pub struct HttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accepting: Option<std::thread::JoinHandle<()>>,
}

impl HttpServer {
    /// The server's origin, `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// A small PNG answered to every request on a loopback port, and a URL for it that names a host
/// of its own: an engine reaches it once [`crate::Engine::fetch_covers_from_loopback`] is called.
/// For tests of a frontend saving a book with its cover. Dropping the server stops it.
pub fn serve_cover() -> std::io::Result<(HttpServer, String)> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(6, 9, |x, y| {
        image::Rgb([
            90,
            u8::try_from(x * 40).unwrap_or(0),
            u8::try_from(y * 25).unwrap_or(0),
        ])
    })
    .write_to(&mut png, image::ImageFormat::Png)
    .map_err(std::io::Error::other)?;
    let png = Arc::new(png.into_inner());
    let server = serve_with(Arc::new(move |mut stream: TcpStream| {
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n",
            png.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&png);
    }))?;
    let url = format!(
        "http://covers.example.test:{}/cover.png",
        server.addr.port()
    );
    Ok((server, url))
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept loop so it sees the stop.
        let _ = TcpStream::connect(self.addr);
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
    }
}

const HEAD_LIMIT: usize = 64 << 10;

fn answer(server: &TestServer, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let response = match read_request(&mut stream) {
        Some(request) => futures::executor::block_on(server.send(request))
            .unwrap_or_else(|_| refusal(ErrorCode::Internal)),
        None => refusal(ErrorCode::MalformedRequest),
    };
    let mut head = format!(
        "HTTP/1.1 {} -\r\ncontent-length: {}\r\nconnection: close\r\n",
        response.status,
        response.body.len()
    );
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&response.body);
}

/// A request's method, target, headers and body, as sent.
pub(crate) struct RawRequest {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let raw = read_raw(stream)?;
    let method = match raw.method.as_str() {
        "GET" => Method::Get,
        "POST" => Method::Post,
        _ => return None,
    };
    let known = [
        HEADER_DEVICE,
        HEADER_TIMESTAMP,
        HEADER_NONCE,
        HEADER_SIGNATURE,
        "content-type",
    ];
    let headers = raw
        .headers
        .into_iter()
        .filter_map(|(name, value)| {
            let name = known.into_iter().find(|k| name.eq_ignore_ascii_case(k))?;
            Some((name, value))
        })
        .collect();
    Some(Request {
        method,
        target: raw.target,
        headers,
        body: raw.body,
    })
}

pub(crate) fn read_raw(stream: &mut TcpStream) -> Option<RawRequest> {
    let mut seen = Vec::new();
    let mut buf = [0u8; 8192];
    let head_end = loop {
        if let Some(at) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if seen.len() > HEAD_LIMIT {
            return None;
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => seen.extend_from_slice(&buf[..n]),
        }
    };
    let head = std::str::from_utf8(&seen[..head_end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let mut headers = Vec::new();
    let mut length = 0usize;
    for line in lines {
        let (name, value) = line.split_once(':')?;
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().ok()?;
        }
        headers.push((name.to_ascii_lowercase(), value.to_owned()));
    }
    let mut body = seen[head_end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => body.extend_from_slice(&buf[..n]),
        }
    }
    body.truncate(length);
    Some(RawRequest {
        method,
        target,
        headers,
        body,
    })
}

impl Transport for TestServer {
    async fn send(&self, request: Request) -> Result<Response, TransportError> {
        let released = self.1.released.notified();
        let hold = self.with(|s| {
            s.arrived += 1;
            if s.hold_on.is_some() && s.hold_on == Some(endpoint(&request)) {
                s.hold_on = None;
                s.hold_at = Some(s.arrived);
            }
            s.hold_at == Some(s.arrived)
        });
        if hold {
            self.1.reached.notify_waiters();
            released.await;
        }
        tokio::task::yield_now().await;
        let response = self.with(|s| {
            s.requests += 1;
            let name = endpoint(&request);
            s.endpoints.push(name);
            let nth = s.endpoints.iter().filter(|e| **e == name).count();
            if s.drop_at == Some((name, nth)) {
                return Some(Err(TransportError::new("connection reset")));
            }
            if s.unsent_at == Some((name, nth)) {
                return Some(Err(TransportError::unsent("connection refused")));
            }
            if s.garble_at == Some((name, nth)) {
                return Some(Ok(Response {
                    status: 200,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: b"not the documented JSON".to_vec(),
                }));
            }
            let answer = s.handle_unless_hung(&request);
            if s.lose_answer_at == Some(s.requests) {
                return None;
            }
            answer.map(Ok)
        });
        match response {
            Some(response) => response,
            None => std::future::pending().await,
        }
    }
}

fn endpoint(request: &Request) -> &'static str {
    match (
        Route::parse(&request.target).map(|(r, _)| r),
        request.method,
    ) {
        (Some(Route::Capabilities), _) => "capabilities",
        (Some(Route::Libraries), _) => "create",
        (Some(Route::Devices(_)), Method::Get) => "devices",
        (Some(Route::Devices(_)), Method::Post) => "add device",
        (Some(Route::Batches(_)), Method::Get) => "read",
        (Some(Route::Batches(_)), Method::Post) => "append",
        (Some(Route::BatchesClaiming(_)), _) => "claiming append",
        (Some(Route::Blob(..)), Method::Post) => "begin",
        (Some(Route::Blob(..)), Method::Get) => "blob",
        (Some(Route::BlobChunk(..)), Method::Post) => "chunk up",
        (Some(Route::BlobChunk(..)), Method::Get) => "chunk down",
        (Some(Route::BlobComplete(..)), _) => "complete",
        (Some(Route::BlobWhole(..)), _) => "whole",
        (Some(Route::BlobsQuery(_)), _) => "query",
        (Some(Route::BlobsClaim(_)), _) => "claim",
        (Some(Route::BlobsRetire(_)), _) => "retire",
        (Some(Route::Settled(_)), _) => "settled",
        (Some(Route::Status(_)), _) => "status",
        (Some(Route::Entitlement(_)), _) => "entitlement",
        (Some(Route::RemoveDevice(_)), _) => "remove device",
        _ => "other",
    }
}

/// A device's record as a server that keeps wrap keys and membership proofs lists it.
fn record(
    public_key: VerifyingKey,
    wrap: Option<SignedWrapKey>,
    member_proof: Option<MemberProof>,
) -> DeviceRecord {
    DeviceRecord {
        public_key,
        recovery: false,
        wrap,
        member_proof: member_proof.map(ListedMemberProof::from),
        removed: false,
        last_seen: None,
    }
}

/// The library a request's route names, if any.
fn library_of(route: &Route) -> Option<LibraryId> {
    match *route {
        Route::Devices(id)
        | Route::Batches(id)
        | Route::BatchesClaiming(id)
        | Route::Notifications(id)
        | Route::Blob(id, _)
        | Route::BlobChunk(id, _, _)
        | Route::BlobComplete(id, _)
        | Route::BlobWhole(id, _)
        | Route::BlobsQuery(id)
        | Route::BlobsClaim(id)
        | Route::BlobsRetire(id)
        | Route::Settled(id)
        | Route::Status(id)
        | Route::Entitlement(id)
        | Route::RemoveDevice(id) => Some(id),
        Route::Capabilities | Route::Libraries => None,
    }
}

fn refusal(code: ErrorCode) -> Response {
    json(code.status(), &ErrorBody::new(code))
}

fn no_content() -> Response {
    Response {
        status: 204,
        headers: Vec::new(),
        body: Vec::new(),
    }
}

/// Whether a route is one of files', served only while files are offered.
fn file_route(route: &Route) -> bool {
    matches!(
        route,
        Route::BatchesClaiming(_)
            | Route::Blob(..)
            | Route::BlobChunk(..)
            | Route::BlobComplete(..)
            | Route::BlobWhole(..)
            | Route::BlobsQuery(_)
            | Route::BlobsClaim(_)
            | Route::BlobsRetire(_)
            | Route::Settled(_)
            | Route::Status(_)
            | Route::Entitlement(_)
    )
}

fn json<T: serde::Serialize>(status: u16, value: &T) -> Response {
    Response {
        status,
        headers: vec![("content-type".into(), "application/json".into())],
        body: serde_json::to_vec(value).unwrap(),
    }
}

fn header<'a>(request: &'a Request, name: &str) -> Result<&'a str, ErrorCode> {
    request
        .headers
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, v)| v.as_str())
        .ok_or(ErrorCode::Unauthenticated)
}

fn authenticate(request: &Request, key: &VerifyingKey) -> Result<(), ErrorCode> {
    let auth = RequestAuth::from_headers(
        header(request, HEADER_DEVICE)?,
        header(request, HEADER_TIMESTAMP)?,
        header(request, HEADER_NONCE)?,
        header(request, HEADER_SIGNATURE)?,
    )?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    verify_request(
        &auth,
        key,
        request.method.as_str(),
        &request.target,
        &request.body,
        now,
        SKEW,
    )?;
    Ok(())
}

impl State {
    fn handle_unless_hung(&mut self, request: &Request) -> Option<Response> {
        if self.hang_at == Some(self.requests) {
            return None;
        }
        if let Some((library, code)) = self.refuse_library
            && Route::parse(&request.target).and_then(|(r, _)| library_of(&r)) == Some(library)
        {
            return Some(refusal(code));
        }
        if let Some((status, code)) = self.refuse_files
            && self.blobs
            && Route::parse(&request.target).is_some_and(|(r, _)| {
                file_route(&r) && !matches!(r, Route::BatchesClaiming(_) | Route::Settled(_))
            })
        {
            return Some(json(
                status,
                &serde_json::json!({ "code": code, "message": "refused" }),
            ));
        }
        Some(self.handle(request).unwrap_or_else(refusal))
    }

    /// Refuses a write that would store `adding` more bytes past the allowance.
    fn room(&self, id: LibraryId, adding: u64) -> Result<(), ErrorCode> {
        match self.allowance {
            Some(max) if self.libraries[&id].used() + adding > max => Err(ErrorCode::QuotaExceeded),
            _ => Ok(()),
        }
    }

    fn begin(
        &mut self,
        id: LibraryId,
        blob: BlobId,
        info: BlobInfo,
    ) -> Result<Response, ErrorCode> {
        if !info.is_valid() {
            return Err(ErrorCode::MalformedRequest);
        }
        match self.libraries[&id].blobs.get(&blob) {
            Some(b) if b.info != info => return Err(ErrorCode::BlobMismatch),
            Some(_) => {}
            None => self.room(id, 0)?,
        }
        let b = self
            .libraries
            .get_mut(&id)
            .unwrap()
            .blobs
            .entry(blob)
            .or_insert(Blob {
                info,
                chunks: BTreeMap::new(),
                complete: false,
            });
        Ok(json(
            200,
            &BlobState {
                complete: b.complete,
                have: b.chunks.iter().map(|(n, c)| HaveChunk::of(*n, c)).collect(),
            },
        ))
    }

    fn put_chunk(
        &mut self,
        id: LibraryId,
        blob: BlobId,
        n: u64,
        body: Vec<u8>,
    ) -> Result<Response, ErrorCode> {
        if body.len() > SEALED_CHUNK_LEN {
            return Err(ErrorCode::TooLarge);
        }
        let b = self.libraries[&id]
            .blobs
            .get(&blob)
            .ok_or(ErrorCode::BlobNotFound)?;
        if b.info.stored_chunk_len(n) != Some(body.len() as u64) {
            return Err(ErrorCode::MalformedRequest);
        }
        if b.complete {
            return if b.chunks.get(&n) == Some(&body) {
                Ok(no_content())
            } else {
                Err(ErrorCode::BlobMismatch)
            };
        }
        let replaced = b.chunks.get(&n).map_or(0, |c| c.len() as u64);
        self.room(id, (body.len() as u64).saturating_sub(replaced))?;
        let b = self
            .libraries
            .get_mut(&id)
            .unwrap()
            .blobs
            .get_mut(&blob)
            .unwrap();
        b.chunks.insert(n, body);
        Ok(no_content())
    }

    fn complete(
        &mut self,
        id: LibraryId,
        blob: BlobId,
        body: &[u8],
    ) -> Result<Response, ErrorCode> {
        let asked: CompleteBlob =
            serde_json::from_slice(body).map_err(|_| ErrorCode::MalformedRequest)?;
        let b = self
            .libraries
            .get_mut(&id)
            .unwrap()
            .blobs
            .get_mut(&blob)
            .ok_or(ErrorCode::BlobNotFound)?;
        let mut digest = BlobDigest::new(b.info.chunks);
        for (n, c) in &b.chunks {
            digest
                .add(*n, HaveChunk::of(*n, c).sha256)
                .map_err(|_| ErrorCode::Internal)?;
        }
        let held = digest.finish().map_err(|_| ErrorCode::BlobIncomplete)?;
        if held != asked.digest {
            return Err(ErrorCode::BlobMismatch);
        }
        b.complete = true;
        Ok(json(200, &b.info))
    }

    fn whole(&mut self, id: LibraryId, blob: BlobId, body: Vec<u8>) -> Result<Response, ErrorCode> {
        let info = BlobInfo {
            size: body.len() as u64,
            chunks: 1,
        };
        if !info.is_valid() {
            return Err(ErrorCode::MalformedRequest);
        }
        if let Some(b) = self.libraries[&id].blobs.get(&blob)
            && b.complete
        {
            return if b.info == info && b.chunks.get(&0) == Some(&body) {
                Ok(json(200, &info))
            } else {
                Err(ErrorCode::BlobMismatch)
            };
        }
        self.room(id, info.size)?;
        self.libraries.get_mut(&id).unwrap().blobs.insert(
            blob,
            Blob {
                info,
                chunks: [(0, body)].into(),
                complete: true,
            },
        );
        Ok(json(200, &info))
    }

    fn get_chunk(&mut self, id: LibraryId, blob: BlobId, n: u64) -> Result<Response, ErrorCode> {
        let b = self.libraries[&id]
            .blobs
            .get(&blob)
            .ok_or(ErrorCode::BlobNotFound)?;
        if n >= b.info.chunks {
            return Err(ErrorCode::MalformedRequest);
        }
        if !b.complete {
            return Err(ErrorCode::BlobIncomplete);
        }
        let mut body = b.chunks.get(&n).cloned().ok_or(ErrorCode::Internal)?;
        if self.tamper_chunks
            && let Some(last) = body.last_mut()
        {
            *last ^= 1;
        }
        Ok(Response {
            status: 200,
            headers: vec![("content-type".into(), "application/octet-stream".into())],
            body,
        })
    }

    /// Those of `ids` the library holds complete, each once.
    fn complete_of(&self, id: LibraryId, ids: &[BlobId], complete: bool) -> Vec<BlobId> {
        let blobs = &self.libraries[&id].blobs;
        ids.iter()
            .filter(|i| blobs.get(i).is_some_and(|b| b.complete) == complete)
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn device(&mut self, request: &Request, id: LibraryId) -> Result<DeviceRecord, ErrorCode> {
        let record = self.member(request, id)?;
        if record.recovery {
            return Err(ErrorCode::Forbidden);
        }
        Ok(record)
    }

    /// Records a retirement of each of the files named that the library holds complete.
    fn retire(&mut self, id: LibraryId, body: &[u8]) -> Result<Response, ErrorCode> {
        let retired: RetireBlobs =
            serde_json::from_slice(body).map_err(|_| ErrorCode::MalformedRequest)?;
        let library = self.libraries.get_mut(&id).unwrap();
        if retired.through > library.log.len() as u64 {
            return Err(ErrorCode::MalformedRequest);
        }
        for blob in retired.ids {
            if library.blobs.get(&blob).is_some_and(|b| b.complete) {
                library.retirements.push((blob, retired.through));
            }
        }
        Ok(no_content())
    }

    /// Records how far `device` has settled; it only ever moves forward.
    fn settle(
        &mut self,
        id: LibraryId,
        device: &DeviceRecord,
        body: &[u8],
    ) -> Result<Response, ErrorCode> {
        let settled: Settled =
            serde_json::from_slice(body).map_err(|_| ErrorCode::MalformedRequest)?;
        let at = self
            .libraries
            .get_mut(&id)
            .unwrap()
            .settled
            .entry(device.public_key.to_bytes())
            .or_default();
        *at = (*at).max(settled.seq);
        Ok(no_content())
    }

    fn handle_file(&mut self, request: &Request, route: Route) -> Result<Response, ErrorCode> {
        match (route, request.method) {
            (Route::BatchesClaiming(id), Method::Post) => {
                self.device(request, id)?;
                if let Some(code) = self.refuse_appends {
                    return Err(code);
                }
                if self.libraries[&id].lapsed {
                    return Err(ErrorCode::NotEntitled);
                }
                let claiming = ClaimingAppend::decode(&request.body)
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                let library = self.libraries.get_mut(&id).unwrap();
                library.log.push(claiming.envelope);
                let seq = library.log.len() as u64;
                for blob in claiming.ids {
                    library.claims.insert(blob, seq);
                }
                Ok(json(200, &Appended { seq }))
            }
            (Route::Blob(id, blob), Method::Post) => {
                self.device(request, id)?;
                let info: BlobInfo = serde_json::from_slice(&request.body)
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                self.begin(id, blob, info)
            }
            (Route::Blob(id, blob), Method::Get) => {
                self.device(request, id)?;
                match self.libraries[&id].blobs.get(&blob) {
                    None => Err(ErrorCode::BlobNotFound),
                    Some(b) if !b.complete => Err(ErrorCode::BlobIncomplete),
                    Some(b) => Ok(json(200, &b.info)),
                }
            }
            (Route::BlobChunk(id, blob, n), Method::Post) => {
                self.device(request, id)?;
                self.put_chunk(id, blob, n, request.body.clone())
            }
            (Route::BlobChunk(id, blob, n), Method::Get) => {
                self.device(request, id)?;
                self.get_chunk(id, blob, n)
            }
            (Route::BlobComplete(id, blob), Method::Post) => {
                self.device(request, id)?;
                self.complete(id, blob, &request.body)
            }
            (Route::BlobWhole(id, blob), Method::Post) => {
                self.device(request, id)?;
                self.whole(id, blob, request.body.clone())
            }
            (Route::BlobsQuery(id), Method::Post) => {
                self.device(request, id)?;
                let asked: BlobIds = serde_json::from_slice(&request.body)
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                let complete = self.complete_of(id, &asked.ids, true);
                Ok(json(200, &CompleteBlobs { complete }))
            }
            (Route::BlobsClaim(id), Method::Post) => {
                self.device(request, id)?;
                let asked: BlobIds = serde_json::from_slice(&request.body)
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                let missing = self.complete_of(id, &asked.ids, false);
                let library = self.libraries.get_mut(&id).unwrap();
                let head = library.log.len() as u64;
                for blob in asked.ids {
                    library.claims.insert(blob, head);
                }
                Ok(json(200, &MissingBlobs { missing }))
            }
            (Route::BlobsRetire(id), Method::Post) => {
                self.device(request, id)?;
                self.retire(id, &request.body)
            }
            (Route::Settled(id), Method::Post) => {
                let device = self.device(request, id)?;
                self.settle(id, &device, &request.body)
            }
            (Route::Status(id), Method::Get) => {
                self.device(request, id)?;
                Ok(json(
                    200,
                    &LibraryStatus {
                        entitled: !self.libraries[&id].lapsed,
                        used_bytes: self.libraries[&id].used(),
                        allowance_bytes: self.allowance,
                    },
                ))
            }
            (Route::Entitlement(id), Method::Post) => {
                self.device(request, id)?;
                let presented: Entitlement = serde_json::from_slice(&request.body)
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                if self.requires_entitlement {
                    if !self.tokens.contains(&presented.entitlement) {
                        return Err(ErrorCode::NotEntitled);
                    }
                    self.libraries.get_mut(&id).unwrap().lapsed = false;
                }
                Ok(json(
                    200,
                    &LibraryStatus {
                        entitled: !self.libraries[&id].lapsed,
                        used_bytes: self.libraries[&id].used(),
                        allowance_bytes: self.allowance,
                    },
                ))
            }
            _ => Err(ErrorCode::MethodNotAllowed),
        }
    }

    /// Removes a device, as a server that offers removal does.
    fn remove_device(&mut self, request: &Request, id: LibraryId) -> Result<Response, ErrorCode> {
        if !self.offers_removal {
            return Err(ErrorCode::NotFound);
        }
        self.device(request, id)?;
        let remove: RemoveDevice =
            serde_json::from_slice(&request.body).map_err(|_| ErrorCode::MalformedRequest)?;
        let library = self.libraries.get_mut(&id).unwrap();
        let mut devices = Devices {
            devices: library.devices.clone(),
        };
        if self.loses_removals {
            devices
                .devices
                .retain(|d| DeviceId::of(&d.public_key) != remove.device);
            return Ok(json(200, &devices));
        }
        devices.remove(remove.device)?;
        library.devices = devices.devices.clone();
        Ok(json(200, &devices))
    }

    /// Adds a device, restoring a removed one, within the limit on devices not removed.
    fn add_device(&mut self, add: AddDevice, id: LibraryId) -> Result<Response, ErrorCode> {
        let max = self.max_devices.unwrap_or(8) as usize;
        let library = self.libraries.get_mut(&id).unwrap();
        let live = library
            .devices
            .iter()
            .filter(|d| !d.recovery && !d.removed)
            .count();
        match library
            .devices
            .iter_mut()
            .find(|d| d.public_key == add.device_key)
        {
            Some(listed) if !listed.removed => {}
            _ if live >= max => return Err(ErrorCode::DeviceLimit),
            Some(listed) => *listed = record(add.device_key, add.wrap, add.member_proof),
            None => library
                .devices
                .push(record(add.device_key, add.wrap, add.member_proof)),
        }
        let devices = library.devices.clone();
        Ok(json(200, &Devices { devices }))
    }

    /// The record of the library's key that signed `request`, refused once that key was
    /// removed. A request served moves the key's `last_seen` to the start of the hour.
    fn member(&mut self, request: &Request, id: LibraryId) -> Result<DeviceRecord, ErrorCode> {
        let device = DeviceId::from_hex(header(request, HEADER_DEVICE)?)
            .ok_or(ErrorCode::Unauthenticated)?;
        let record = self
            .libraries
            .get_mut(&id)
            .ok_or(ErrorCode::LibraryNotFound)?
            .devices
            .iter_mut()
            .find(|d| DeviceId::of(&d.public_key) == device)
            .ok_or(ErrorCode::UnknownDevice)?;
        authenticate(request, &record.public_key)?;
        if record.removed {
            return Err(ErrorCode::DeviceRemoved);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        record.last_seen = Some(now - now % 3600);
        Ok(record.clone())
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            protocol_version: self
                .protocols
                .as_ref()
                .and_then(|v| v.last().copied())
                .unwrap_or(PROTOCOL_VERSION),
            protocol_versions: self
                .protocols
                .clone()
                .unwrap_or_else(|| vec![PROTOCOL_VERSION]),
            blobs: self.blobs,
            notifications: false,
            skew_secs: SKEW,
            max_batch_bytes: Some(self.max_batch_bytes.unwrap_or(1 << 20)),
            max_library_bytes: None,
            max_devices: Some(self.max_devices.unwrap_or(8)),
            max_page_batches: Some(PAGE_BATCHES),
            max_page_bytes: None,
            max_blob_bytes: None,
            max_query_ids: Some(64),
            blob_wait_days: None,
            blob_incomplete_days: None,
            device_removal: self.offers_removal,
        }
    }

    fn handle(&mut self, request: &Request) -> Result<Response, ErrorCode> {
        let (route, query) = Route::parse(&request.target).ok_or(ErrorCode::NotFound)?;
        match (route, request.method) {
            (Route::Capabilities, Method::Get) => Ok(json(200, &self.capabilities())),
            (Route::Libraries, Method::Post) => {
                let create: CreateLibrary = serde_json::from_slice(&request.body)
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                authenticate(request, &create.device_key)?;
                if !create.verify() {
                    return Err(ErrorCode::InvalidProof);
                }
                if self.libraries.contains_key(&create.library) {
                    return Err(ErrorCode::LibraryExists);
                }
                if self.requires_entitlement
                    && !create
                        .entitlement
                        .as_ref()
                        .is_some_and(|t| self.tokens.contains(t))
                {
                    return Err(ErrorCode::NotEntitled);
                }
                let devices = vec![
                    record(create.device_key, create.wrap, create.member_proof),
                    DeviceRecord {
                        recovery: true,
                        ..record(create.recovery_key, None, None)
                    },
                ];
                self.libraries.insert(
                    create.library,
                    Library {
                        devices: devices.clone(),
                        ..Library::default()
                    },
                );
                Ok(json(201, &Devices { devices }))
            }
            (Route::Devices(id), Method::Get) => {
                let asker = self.member(request, id)?.public_key;
                let mut devices = self.libraries[&id].devices.clone();
                match self.hides_asker {
                    Some(false) => devices.retain(|d| d.public_key != asker),
                    Some(true) => devices
                        .iter_mut()
                        .filter(|d| d.public_key == asker)
                        .for_each(|d| d.removed = true),
                    None => {}
                }
                Ok(json(200, &Devices { devices }))
            }
            (Route::Devices(id), Method::Post) => {
                self.member(request, id)?;
                let add: AddDevice = serde_json::from_slice(&request.body)
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                if let Some(code) = self.refuse_adds {
                    return Err(code);
                }
                self.add_device(add, id)
            }
            (Route::Batches(id), Method::Post) => {
                if self.member(request, id)?.recovery {
                    return Err(ErrorCode::Forbidden);
                }
                if let Some(code) = self.refuse_appends {
                    return Err(code);
                }
                if self.libraries[&id].lapsed {
                    return Err(ErrorCode::NotEntitled);
                }
                let log = &mut self.libraries.get_mut(&id).unwrap().log;
                log.push(request.body.clone());
                Ok(json(
                    200,
                    &Appended {
                        seq: log.len() as u64,
                    },
                ))
            }
            (Route::Batches(id), Method::Get) => {
                if self.member(request, id)?.recovery {
                    return Err(ErrorCode::Forbidden);
                }
                let read = ReadBatches::parse_query(query.unwrap_or(""))
                    .map_err(|_| ErrorCode::MalformedRequest)?;
                let limit = read.limit.unwrap_or(PAGE_BATCHES).min(PAGE_BATCHES) as usize;
                let log = &self.libraries[&id].log;
                let log = &log[..self.horizon.unwrap_or(log.len()).min(log.len())];
                let after = usize::try_from(read.after).unwrap().min(log.len());
                let batches: Vec<StoredBatch> = log[after..]
                    .iter()
                    .take(limit)
                    .enumerate()
                    .map(|(i, envelope)| StoredBatch {
                        seq: (after + i + 1) as u64,
                        envelope: envelope.clone(),
                    })
                    .collect();
                let page = BatchPage {
                    more: after + batches.len() < log.len(),
                    batches,
                };
                Ok(Response {
                    status: 200,
                    headers: vec![("content-type".into(), "application/octet-stream".into())],
                    body: page.encode(),
                })
            }
            (Route::RemoveDevice(id), Method::Post) => self.remove_device(request, id),
            (route, _) if file_route(&route) => {
                if !self.blobs {
                    return Err(ErrorCode::NotFound);
                }
                self.handle_file(request, route)
            }
            _ => Err(ErrorCode::MethodNotAllowed),
        }
    }
}
