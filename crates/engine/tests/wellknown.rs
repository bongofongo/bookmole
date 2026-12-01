//! The one test that opens the real embedded index of well-known works: checks its bytes
//! against `wellknown.json`, the disk budget, and how much building, reopening and each lookup
//! read and write.

#![cfg(feature = "wellknown")]

use std::time::{Duration, Instant};

use bookmole::search::wellknown::{
    WellKnown, embedded_bytes, embedded_record, gunzip, parse_works,
};
use sha2::{Digest, Sha256};

const DISK: u64 = 100 * 1024 * 1024;
const EMBEDDED: usize = 12 * 1024 * 1024;
/// Most bytes one lookup asks the file system for, whether or not its page cache serves them, so
/// SQLite's own cache is what keeps this down. The largest, on a connection that has not read
/// its pages yet, asks for about 1.6 MB; a scan of any table or index but `ol` asks for more.
const LOOKUP_READ: u64 = 3 * 1024 * 1024;
/// Building writes the file about four times over.
const BUILD_WRITES: u64 = 8;

/// Bytes this process has read and written through system calls, page-cache hits included
/// (`/proc/self/io`), or `None` where the system does not say.
fn io() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/self/io").ok()?;
    let field = |key: &str| -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(key))?
            .trim()
            .parse()
            .ok()
    };
    Some((field("rchar:")?, field("wchar:")?))
}

/// Each file in `dir`, with its length and when it was last written.
fn files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| {
            let meta = e.metadata().unwrap();
            (e.path(), meta.len(), meta.modified().unwrap())
        })
        .collect()
}

/// What was read and written since `before`.
fn since(before: Option<(u64, u64)>) -> Option<(u64, u64)> {
    let ((r0, w0), (r1, w1)) = (before?, io()?);
    Some((r1 - r0, w1 - w0))
}

#[tokio::test]
async fn the_embedded_index_is_the_recorded_file_and_opens_within_budget() {
    let bytes = embedded_bytes().expect("the wellknown feature embeds a file");
    let record = embedded_record().expect("wellknown.json parses");
    let sha: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        sha, record.sha256,
        "the embedded file is not the one recorded"
    );
    assert_eq!(bytes.len(), record.bytes);
    assert!(
        bytes.len() <= EMBEDDED,
        "{} bytes embedded, over the 12 MB budget",
        bytes.len()
    );
    let works = parse_works(&gunzip(bytes).unwrap()).unwrap();
    assert_eq!(works.len(), record.works, "the file holds what it says");
    assert!(works.windows(2).all(|w| w[0].wikidata < w[1].wikidata));

    let dir = tempfile::tempdir().unwrap();
    let (before, started) = (io(), Instant::now());
    let wk = WellKnown::on_disk(dir.path(), &record, bytes)
        .await
        .unwrap();
    let build = started.elapsed();
    let built = since(before);
    assert_eq!(wk.count().await.unwrap() as usize, record.works);
    let index = files(dir.path());
    let disk: u64 = index.iter().map(|(_, len, _)| len).sum();
    if let Some((_, written)) = built {
        assert!(
            written <= BUILD_WRITES * disk,
            "building wrote {written} bytes for a {disk}-byte index"
        );
    }

    let (before, started) = (io(), Instant::now());
    let wk = WellKnown::on_disk(dir.path(), &record, bytes)
        .await
        .unwrap();
    let reopen = started.elapsed();
    let reopened = since(before);
    assert_eq!(index, files(dir.path()), "reopening built the index again");
    if let Some((read, written)) = reopened {
        assert!(
            read <= LOOKUP_READ && written <= 64 * 1024,
            "reopening read {read} and wrote {written} bytes"
        );
    }

    let words = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    let mut slowest: Vec<(&str, Duration)> = Vec::new();
    let mut reads: Vec<(String, u64)> = Vec::new();
    let mut time = |kind: &'static str, t: Instant, before: Option<(u64, u64)>, what: &str| {
        let d = t.elapsed();
        if let Some((read, _)) = since(before) {
            reads.push((format!("{kind} {what}"), read));
        }
        match slowest.iter_mut().find(|(k, _)| *k == kind) {
            Some(e) => e.1 = e.1.max(d),
            None => slowest.push((kind, d)),
        }
    };
    for q in [
        "dnue herbrt",
        "the brothrs karamazov",
        "frankenstien",
        "jane eyer",
        "the",
    ] {
        let (before, t) = (io(), Instant::now());
        wk.candidates(&words(q), 40).await.unwrap();
        time("candidates", t, before, q);
    }
    for p in ["d", "the", "harry pot", "tolkien", "der wüsten"] {
        let (before, t) = (io(), Instant::now());
        wk.suggest(p, 8).await.unwrap();
        time("suggest", t, before, p);
    }
    for _ in 0..3 {
        let (before, t) = (io(), Instant::now());
        wk.notability(&[
            ("/works/OL893415W".into(), "Dune".into(), None),
            (
                "/works/OL1W".into(),
                "The Hobbit".into(),
                Some("J. R. R. Tolkien".into()),
            ),
        ])
        .await
        .unwrap();
        time("notability", t, before, "dune, the hobbit");
        let (before, t) = (io(), Instant::now());
        wk.authors_named(&words("frank herbert")).await.unwrap();
        time("names", t, before, "frank herbert");
    }
    let most = reads.iter().max_by_key(|(_, n)| *n);
    println!(
        "offline index: {} works, {} bytes embedded, {} bytes on disk, built in {:.2?} ({:?} bytes read and written), reopened in {:.2?}, slowest lookups {:?}, most read {:?} ({} build)",
        record.works,
        bytes.len(),
        disk,
        build,
        built,
        reopen,
        slowest,
        most,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );
    assert!(disk <= DISK, "{disk} bytes on disk, over the 100 MB budget");
    if let Some((what, read)) = most {
        assert!(*read <= LOOKUP_READ, "{what} read {read} bytes: {reads:?}");
    }

    let dune = wk.suggest("dune", 3).await.unwrap();
    assert!(
        dune.iter()
            .any(|h| h.author.as_deref() == Some("Frank Herbert"))
    );
}
