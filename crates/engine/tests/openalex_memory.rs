//! What reading an OpenAlex answer costs in memory, for the answers that cost most: each just
//! under the largest read, made of one list of millions of items in a field that is not read,
//! in an abstract's positions, or in the authors. The process's peak resident memory is reset
//! before the answer is read and read after it (Linux only: the peak is read from `/proc`).
//! nextest runs each test in a process of its own, so memory one answer freed and the allocator
//! kept cannot hide what the next costs; under `cargo test` they take turns.
#![cfg(target_os = "linux")]

use std::sync::Arc;

use bookmole::providers::openalex::OpenAlexProvider;
use bookmole::providers::{Manners, MetadataProvider};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The largest answer the provider reads, less room for the rest of the work.
const NEAR_THE_CAP: usize = 8 * 1024 * 1024 - 256;
/// The most reading one answer may add to the peak.
const MOST_ADDED: u64 = 30 * 1024 * 1024;

/// A work whose `field` holds `item`, repeated to fill the answer.
fn answer(field: &str, open: &str, item: &str, close: &str) -> Vec<u8> {
    let head = format!(r#"{{"title": "Provincial life in Middlemarch", "{field}": {open}"#);
    let tail = format!("{close}}}");
    let mut body = head.into_bytes();
    while body.len() + item.len() + 1 + tail.len() < NEAR_THE_CAP {
        body.extend_from_slice(item.as_bytes());
        body.push(b',');
    }
    body.extend_from_slice(item.as_bytes());
    body.extend_from_slice(tail.as_bytes());
    body
}

/// A field of this process's `/proc/self/status`, in bytes.
fn status_bytes(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|l| l.starts_with(field))
        .unwrap_or_else(|| panic!("no {field} in /proc/self/status"));
    let kb: u64 = line
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap();
    kb * 1024
}

/// Serves each connection `body`, from one buffer made before anything is measured.
async fn serve(body: Arc<Vec<u8>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut conn, _) = listener.accept().await.unwrap();
            let body = body.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match conn.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes()).await;
                let _ = conn.write_all(&body).await;
            });
        }
    });
    at
}

/// One measurement at a time: the peak is the process's.
static MEASURING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Reads `body` as the answer for a work, and fails if that added [`MOST_ADDED`] or more to the
/// process's peak resident memory.
async fn adds_little_to_the_peak(what: &str, body: Vec<u8>) {
    let _turn = MEASURING.lock().await;
    assert!(body.len() < NEAR_THE_CAP + 256, "{what}");
    let at = serve(Arc::new(body)).await;
    let p = OpenAlexProvider::at(at)
        .unwrap()
        .with_manners(Arc::new(Manners::unlimited()));
    // A small answer first, so what the client sets up for its first request is not counted.
    let warm = serve(Arc::new(br#"{"title": "Middlemarch"}"#.to_vec())).await;
    OpenAlexProvider::at(warm)
        .unwrap()
        .by_doi("10.5555/warm")
        .await
        .unwrap();

    std::fs::write("/proc/self/clear_refs", "5").expect("the peak can be reset");
    let before = status_bytes("VmRSS:");
    let record = p.by_doi("10.5555/middlemarch").await.unwrap().unwrap();
    let added = status_bytes("VmHWM:").saturating_sub(before);
    assert_eq!(
        record.book.title.as_deref(),
        Some("Provincial life in Middlemarch")
    );
    eprintln!("{what}: {} MB added to the peak", added >> 20);
    assert!(
        added < MOST_ADDED,
        "{what}: reading it added {} MB to the peak",
        added >> 20
    );
}

#[tokio::test(flavor = "current_thread")]
async fn millions_of_items_in_a_field_not_read_add_little() {
    adds_little_to_the_peak(
        "4M zeros in a field not read",
        answer("referenced_works", "[", "0", "]"),
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn millions_of_positions_of_an_abstract_add_little() {
    adds_little_to_the_peak(
        "4M positions of one word",
        answer("abstract_inverted_index", r#"{"word": ["#, "0", "]}"),
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn millions_of_authorships_add_little() {
    adds_little_to_the_peak(
        "4M authorships that are not objects",
        answer("authorships", "[", "0", "]"),
    )
    .await;
}
