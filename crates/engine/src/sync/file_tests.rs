//! Book files moving between real engines through [`TestServer`]: each device has its own data
//! directory, database and book store.

use std::path::{Path, PathBuf};

use super::test_server::TestServer;
use super::{
    DropOutcome, FetchOutcome, FileRefusal, FileTransfer, FilesFailure, FilesPaused, LetGo,
    Receiver,
};
use crate::config::EngineConfig;
use crate::storage::FileHome;
use crate::{Book, Engine, Presence, RecoveryCode, StoredFile, SyncOutcome};

use super::http::{HttpTransport, Origin};

struct Device {
    _dir: tempfile::TempDir,
    root: PathBuf,
    engine: Engine,
}

async fn device(home: FileHome) -> Device {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let engine = Engine::open(EngineConfig::rooted_at(&root)).await.unwrap();
    engine.set_file_home(home).await.unwrap();
    Device {
        _dir: dir,
        root,
        engine,
    }
}

fn origin() -> Origin {
    Origin::parse("https://sync.example.test").unwrap()
}

/// Two devices of one library, both keeping its files in the book store, and a server that takes
/// files.
async fn pair() -> (TestServer, Device, Device) {
    pair_homed(FileHome::Bookmole).await
}

async fn pair_homed(a_home: FileHome) -> (TestServer, Device, Device) {
    let server = TestServer::default();
    server.offer_files(true);
    let a = device(a_home).await;
    let b = device(FileHome::Bookmole).await;
    let code: RecoveryCode = a
        .engine
        .create_sync_library_via(origin(), "Study", &server)
        .await
        .unwrap();
    b.engine
        .join_sync_library_via(origin(), code.as_str(), "Reading chair", &server)
        .await
        .unwrap();
    (server, a, b)
}

async fn sync(d: &Device, server: &TestServer) -> SyncOutcome {
    d.engine
        .sync_now_with(|_| Ok(server.clone()), Receiver::default())
        .await
        .unwrap()
}

async fn add_book(d: &Device) -> i64 {
    let book = Book {
        title: Some("Middlemarch".into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    };
    d.engine.storage().upsert_book(&book, None).await.unwrap()
}

async fn book_on(d: &Device) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch'")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// A book with a file of `bytes` on `a`, synced to `b` with its record.
async fn shared(server: &TestServer, a: &Device, b: &Device, bytes: &[u8]) -> (i64, i64) {
    let book = add_book(a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, bytes).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(a, server).await;
    sync(b, server).await;
    let on_b = book_on(b).await;
    let file = only_file(b, on_b).await;
    (on_b, file.id)
}

async fn only_file(d: &Device, book: i64) -> StoredFile {
    let mut files = d.engine.stored_files(book).await.unwrap();
    assert_eq!(files.len(), 1, "{files:?}");
    files.pop().unwrap()
}

async fn fetch(d: &Device, server: &TestServer, file: i64) -> FetchOutcome {
    d.engine
        .fetch_stored_file_via(file, |_| Ok(server.clone()))
        .await
        .unwrap()
}

async fn transfer_of(d: &Device, file: i64) -> FileTransfer {
    let sync = d.engine.stored_file_sync(None).await.unwrap();
    sync.files
        .iter()
        .find(|f| f.file.id == file)
        .map(|f| f.transfer)
        .unwrap()
}

/// `None` too for a file sync does not list.
async fn let_go_of(d: &Device, file: i64) -> Option<LetGo> {
    let sync = d.engine.stored_file_sync(None).await.unwrap();
    sync.files
        .iter()
        .find(|f| f.file.id == file)
        .and_then(|f| f.let_go)
}

/// Every file under `root`, relative, but the store's own marker.
fn files_under(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                if rel != crate::book_store::MARKER {
                    out.push(rel);
                }
            }
        }
    }
    out.sort();
    out
}

fn bytes_of(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

/// More than one chunk: the protocol's chunks are 4 MiB.
const TWO_CHUNKS: usize = (4 << 20) + 1000;

#[tokio::test]
async fn a_file_added_on_one_device_is_elsewhere_on_another_and_fetched_on_demand() {
    let (server, a, b) = pair().await;
    let bytes = b"Middlemarch, a study of provincial life".to_vec();
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, &bytes).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();

    let sent = sync(&a, &server).await;
    let files = sent
        .files
        .expect("files move on a device whose home is the store");
    assert!(files.sent && !files.waiting, "{files:?}");
    assert_eq!(files.failed, None);
    assert_eq!(server.files(), 1);

    sync(&b, &server).await;
    let on_b = book_on(&b).await;
    let record = only_file(&b, on_b).await;
    assert_eq!(
        record.presence,
        Presence::NotHere,
        "the record came, the bytes did not"
    );
    assert_eq!(transfer_of(&b, record.id).await, FileTransfer::Idle);
    assert_eq!(
        let_go_of(&b, record.id).await,
        None,
        "no copy here to let go"
    );
    assert_eq!(server.count("chunk down"), 0, "nothing is fetched unasked");

    let FetchOutcome::Here(here) = fetch(&b, &server, record.id).await else {
        panic!("the file is fetched at once");
    };
    assert_eq!(here.presence, Presence::Present);
    assert_eq!(
        here.rel_path.as_deref(),
        Some("George Eliot/Middlemarch/Middlemarch.epub")
    );
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), bytes);
    assert_eq!(transfer_of(&b, record.id).await, FileTransfer::Idle);
    assert_eq!(let_go_of(&b, record.id).await, Some(LetGo::Ask));
    assert_eq!(
        files_under(&b.root.join("books")),
        ["George Eliot/Middlemarch/Middlemarch.epub"],
        "no partial file is left behind"
    );
}

/// Through a server on a loopback port: the answer to a read of a full chunk is a sealed chunk,
/// larger than any JSON answer.
#[tokio::test]
async fn a_file_with_a_full_chunk_goes_up_and_comes_down_over_http() {
    let server = TestServer::default();
    server.offer_files(true);
    let http = server.serve().unwrap();
    let origin = Origin::parse(&http.url()).unwrap();
    let transport = || HttpTransport::new(origin.clone()).unwrap();
    let (a, b) = (
        device(FileHome::Bookmole).await,
        device(FileHome::Bookmole).await,
    );
    let code = a
        .engine
        .create_sync_library_via(origin.clone(), "Study", &transport())
        .await
        .unwrap();
    b.engine
        .join_sync_library_via(origin.clone(), code.as_str(), "Reading chair", &transport())
        .await
        .unwrap();
    let bytes = bytes_of(TWO_CHUNKS);
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, &bytes).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();

    let sent = a
        .engine
        .sync_now_with(HttpTransport::new, Receiver::default())
        .await
        .unwrap();
    let files = sent
        .files
        .expect("files move on a device whose home is the store");
    assert!(files.sent && !files.waiting, "{files:?}");
    assert_eq!(files.failed, None);
    b.engine
        .sync_now_with(HttpTransport::new, Receiver::default())
        .await
        .unwrap();
    let record = only_file(&b, book_on(&b).await).await;
    let fetched = b
        .engine
        .fetch_stored_file_via(record.id, HttpTransport::new)
        .await
        .unwrap();
    let FetchOutcome::Here(here) = fetched else {
        panic!("the file is fetched at once: {fetched:?}");
    };
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), bytes);
    assert_eq!(server.count("chunk down"), 2);
}

#[tokio::test]
async fn an_empty_file_travels_too() {
    let (server, a, b) = pair().await;
    let (_, file) = shared(&server, &a, &b, b"").await;
    let FetchOutcome::Here(here) = fetch(&b, &server, file).await else {
        panic!("an empty file is fetched");
    };
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), b"");
}

#[tokio::test]
async fn an_upload_cut_mid_file_resumes_without_sending_again_what_arrived() {
    let (server, a, b) = pair().await;
    let bytes = bytes_of(TWO_CHUNKS);
    server.drop_at("chunk up", 2);
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, &bytes).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();

    let cut = sync(&a, &server).await;
    let files = cut.files.unwrap();
    assert!(cut.sent, "the rows went up all the same");
    assert!(
        matches!(files.failed, Some(FilesFailure::Sync(_))),
        "{files:?}"
    );
    assert!(files.waiting);
    assert_eq!(server.files(), 0);
    let on_a = only_file(&a, book).await;
    assert!(matches!(
        transfer_of(&a, on_a.id).await,
        FileTransfer::ToSend { refused: None }
    ));

    let resumed = sync(&a, &server).await.files.unwrap();
    assert!(resumed.sent && resumed.failed.is_none(), "{resumed:?}");
    assert_eq!(server.files(), 1);
    assert_eq!(
        server.count("chunk up"),
        3,
        "the first chunk went once, the second was lost once and sent again"
    );

    sync(&b, &server).await;
    let record = only_file(&b, book_on(&b).await).await;
    let FetchOutcome::Here(here) = fetch(&b, &server, record.id).await else {
        panic!("the resumed upload is whole");
    };
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), bytes);
}

#[tokio::test]
async fn a_download_cut_mid_file_resumes_from_what_arrived() {
    let (server, a, b) = pair().await;
    let bytes = bytes_of(TWO_CHUNKS);
    let (book, file) = shared(&server, &a, &b, &bytes).await;
    server.drop_at("chunk down", 2);

    let FetchOutcome::Waiting { transfer, failed } = fetch(&b, &server, file).await else {
        panic!("the cut download is not here");
    };
    assert!(matches!(failed, Some(FilesFailure::Sync(_))), "{failed:?}");
    assert_eq!(
        transfer,
        FileTransfer::ToFetch {
            chunks_done: 1,
            chunks: 2,
            refused: None
        }
    );
    assert_eq!(only_file(&b, book).await.presence, Presence::NotHere);
    let cut = b.engine.sync_arrivals();

    let carried = sync(&b, &server).await;
    assert!(!carried.received, "{carried:?}");
    let carried = carried.files.unwrap();
    assert!(carried.fetched && !carried.waiting, "{carried:?}");
    assert_ne!(
        b.engine.sync_arrivals().mark,
        cut.mark,
        "a file that arrived moves the mark, with no row arriving"
    );
    assert_eq!(
        server.count("chunk down"),
        3,
        "the first chunk came once; only the lost one came again"
    );
    let here = only_file(&b, book).await;
    assert_eq!(here.presence, Presence::Present);
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), bytes);
}

/// A sync's pass ends a download and then cannot read where its files stand: it cannot say
/// which file was fetched, but the mark has moved, since the file is here to be shown.
#[tokio::test]
async fn a_file_fetched_by_a_pass_that_then_cannot_read_its_queues_moves_the_mark() {
    let (server, a, b) = pair().await;
    let bytes = bytes_of(TWO_CHUNKS);
    let (book, file) = shared(&server, &a, &b, &bytes).await;
    server.drop_at("chunk down", 2);
    assert!(matches!(
        fetch(&b, &server, file).await,
        FetchOutcome::Waiting { .. }
    ));
    let before = b.engine.sync_arrivals();
    let fails = &b.engine.sync.fail_statuses_after_transfer;
    fails.store(true, std::sync::atomic::Ordering::SeqCst);

    let carried = sync(&b, &server).await;
    assert!(!carried.received, "{carried:?}");
    let files = carried.files.unwrap();
    assert!(files.failed.is_some() && !files.fetched, "{files:?}");
    assert!(
        !fails.load(std::sync::atomic::Ordering::SeqCst),
        "the pass came to where it fails"
    );
    let here = only_file(&b, book).await;
    assert_eq!(here.presence, Presence::Present);
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), bytes);
    assert_ne!(b.engine.sync_arrivals().mark, before.mark);
}

/// A file the reader asked for moves the mark when it arrives: pages other than the one that
/// asked show whether it is here.
#[tokio::test]
async fn a_file_fetched_because_the_reader_asked_moves_the_mark() {
    let (server, a, b) = pair().await;
    let (_book, file) = shared(&server, &a, &b, &bytes_of(4096)).await;
    let before = b.engine.sync_arrivals();
    assert!(matches!(
        fetch(&b, &server, file).await,
        FetchOutcome::Here(_)
    ));
    assert_ne!(b.engine.sync_arrivals().mark, before.mark);
}

#[tokio::test]
async fn over_its_allowance_a_library_still_syncs_rows_and_sends_no_file() {
    let (server, a, b) = pair().await;
    server.allowance(Some(10));
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, bytes_of(4096)).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();

    let out = sync(&a, &server).await;
    assert!(out.sent);
    let files = out.files.unwrap();
    assert_eq!(files.stopped, Some(FileRefusal::OverAllowance));
    assert!(files.waiting && !files.sent);
    assert_eq!(server.files(), 0);
    let on_a = only_file(&a, book).await;
    assert_eq!(
        transfer_of(&a, on_a.id).await,
        FileTransfer::ToSend {
            refused: Some(FileRefusal::OverAllowance)
        }
    );

    sync(&b, &server).await;
    let record = only_file(&b, book_on(&b).await).await;
    assert_eq!(record.presence, Presence::NotHere, "the row arrived");
    let FetchOutcome::Waiting { transfer, .. } = fetch(&b, &server, record.id).await else {
        panic!("nothing to fetch");
    };
    assert!(
        matches!(
            transfer,
            FileTransfer::ToFetch {
                refused: Some(FileRefusal::NotOnServer),
                ..
            }
        ),
        "{transfer:?}"
    );
}

#[tokio::test]
async fn a_server_asking_to_wait_is_reported_as_temporary_not_as_the_allowance() {
    for (status, code) in [
        (429, "rate_limited"),
        (507, "rate_limited"),
        (503, "unavailable"),
        (400, "a_code_from_a_later_server"),
    ] {
        let (server, a, _b) = pair().await;
        server.refuse_files(Some((status, code)));
        let book = add_book(&a).await;
        let src = a.root.join("Middlemarch.epub");
        std::fs::write(&src, bytes_of(100)).unwrap();
        a.engine.add_stored_file(book, &src).await.unwrap();

        let files = sync(&a, &server).await.files.unwrap();
        assert_eq!(
            files.failed,
            Some(FilesFailure::TryLater),
            "{status} {code}: {files:?}"
        );
        assert_eq!(files.stopped, None, "{status} {code}");
        assert!(files.waiting);
        let on_a = only_file(&a, book).await;
        assert_eq!(
            transfer_of(&a, on_a.id).await,
            FileTransfer::ToSend { refused: None }
        );

        server.refuse_files(None);
        let files = sync(&a, &server).await.files.unwrap();
        assert!(files.sent && files.failed.is_none(), "{files:?}");
    }
}

#[tokio::test]
async fn bytes_that_fail_their_check_are_thrown_away_and_reported_never_placed() {
    let (server, a, b) = pair().await;
    let (book, file) = shared(&server, &a, &b, b"Dorothea Brooke").await;
    server.tamper_chunks(true);

    let FetchOutcome::Waiting { transfer, .. } = fetch(&b, &server, file).await else {
        panic!("damaged bytes are never placed");
    };
    assert!(
        matches!(
            transfer,
            FileTransfer::ToFetch {
                refused: Some(FileRefusal::Damaged),
                ..
            }
        ),
        "{transfer:?}"
    );
    assert_eq!(only_file(&b, book).await.presence, Presence::NotHere);
    let books = b.root.join("books");
    for rel in files_under(&books) {
        assert!(
            rel.starts_with(".incoming/") && rel.ends_with(".fetch"),
            "only a partial file is there: {rel}"
        );
        assert_eq!(
            std::fs::metadata(books.join(&rel)).unwrap().len(),
            0,
            "no byte that failed its check was kept"
        );
    }

    server.tamper_chunks(false);
    assert!(matches!(
        fetch(&b, &server, file).await,
        FetchOutcome::Here(_)
    ));
}

#[tokio::test]
async fn a_download_never_lands_on_a_file_already_at_its_path() {
    let (server, a, b) = pair().await;
    let (_, file) = shared(&server, &a, &b, b"Middlemarch").await;
    let books = b.root.join("books");
    std::fs::create_dir_all(books.join("George Eliot/Middlemarch")).unwrap();
    std::fs::write(
        books.join("George Eliot/Middlemarch/Middlemarch.epub"),
        b"someone's own",
    )
    .unwrap();
    b.engine.set_store_location(None, true).await.unwrap();

    let FetchOutcome::Here(here) = fetch(&b, &server, file).await else {
        panic!("the file is fetched");
    };
    let rel = here.rel_path.unwrap();
    assert!(
        rel.starts_with("George Eliot/Middlemarch/Middlemarch (") && rel.ends_with(").epub"),
        "{rel}"
    );
    assert_eq!(std::fs::read(books.join(&rel)).unwrap(), b"Middlemarch");
    assert_eq!(
        std::fs::read(books.join("George Eliot/Middlemarch/Middlemarch.epub")).unwrap(),
        b"someone's own"
    );
}

#[tokio::test]
async fn a_copy_is_let_go_only_when_sync_can_promise_it_back() {
    let (server, a, b) = pair().await;
    server.offer_files(false);
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the only copy").unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(&a, &server).await;
    let file = only_file(&a, book).await;
    assert_eq!(let_go_of(&a, file.id).await, Some(LetGo::NotSent));

    let kept = a
        .engine
        .drop_stored_file_copy_via(file.id, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert_eq!(kept, DropOutcome::Kept, "the server does not hold it");
    assert_eq!(
        std::fs::read(file.path.as_ref().unwrap()).unwrap(),
        b"the only copy"
    );

    server.offer_files(true);
    sync(&a, &server).await;
    sync(&b, &server).await;
    sync(&a, &server).await;
    assert_eq!(let_go_of(&a, file.id).await, Some(LetGo::Ask));
    let dropped = a
        .engine
        .drop_stored_file_copy_via(file.id, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert_eq!(dropped, DropOutcome::Dropped);
    assert!(!file.path.as_ref().unwrap().exists());
    assert_eq!(only_file(&a, book).await.presence, Presence::NotHere);
    assert_eq!(let_go_of(&a, file.id).await, None);

    let FetchOutcome::Here(back) = fetch(&a, &server, file.id).await else {
        panic!("a dropped copy is fetched back");
    };
    assert_eq!(std::fs::read(back.path.unwrap()).unwrap(), b"the only copy");
}

#[tokio::test]
async fn a_library_whose_files_live_in_calibre_sends_no_file() {
    let (server, a, b) = pair_homed(FileHome::Calibre).await;
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, b"in calibre's care").unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();

    let out = sync(&a, &server).await;
    assert!(out.sent);
    assert_eq!(out.files, None);
    assert_eq!(server.files(), 0);
    assert_eq!(server.count("begin") + server.count("whole"), 0);
    assert_eq!(
        a.engine.stored_file_sync(None).await.unwrap().paused,
        Some(FilesPaused::CalibreHome)
    );
    let file = only_file(&a, book).await;
    assert_eq!(let_go_of(&a, file.id).await, Some(LetGo::FilesDoNotMove));

    sync(&b, &server).await;
    assert_eq!(
        only_file(&b, book_on(&b).await).await.presence,
        Presence::NotHere,
        "the record syncs as any row does"
    );
}

#[tokio::test]
async fn the_same_file_added_on_two_devices_is_one_record_held_on_both() {
    let (server, a, b) = pair().await;
    let on_a = add_book(&a).await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    let on_b = book_on(&b).await;
    for (d, book) in [(&a, on_a), (&b, on_b)] {
        let src = d.root.join("Middlemarch.epub");
        std::fs::write(&src, b"one edition").unwrap();
        d.engine.add_stored_file(book, &src).await.unwrap();
    }
    for _ in 0..2 {
        for d in [&a, &b] {
            let out = sync(d, &server).await;
            assert!(out.held.is_empty(), "{:?}", out.held);
        }
    }
    for (d, book) in [(&a, on_a), (&b, on_b)] {
        let file = only_file(d, book).await;
        assert_eq!(file.presence, Presence::Present, "{file:?}");
        assert_eq!(std::fs::read(file.path.unwrap()).unwrap(), b"one edition");
    }
    assert_eq!(server.files(), 1);
}

#[tokio::test]
async fn a_copy_whose_bytes_are_not_the_records_is_never_let_go() {
    let (server, a, _b) = pair().await;
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the recorded bytes").unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(&a, &server).await;
    let file = only_file(&a, book).await;
    let path = file.path.clone().unwrap();
    std::fs::write(&path, b"someone else's!!!!").unwrap();
    assert_eq!(
        let_go_of(&a, file.id).await,
        Some(LetGo::Ask),
        "bytes of the record's size are not read until it is asked"
    );

    let refused = a
        .engine
        .drop_stored_file_copy_via(file.id, |_| Ok(server.clone()))
        .await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"someone else's!!!!");
    std::fs::write(&path, b"someone else's, and longer").unwrap();
    assert_eq!(let_go_of(&a, file.id).await, Some(LetGo::BytesDiffer));
}

async fn book_titled(d: &Device, title: &str) -> i64 {
    let book = Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    };
    d.engine.storage().upsert_book(&book, None).await.unwrap()
}

async fn add_file(d: &Device, book: i64, name: &str, bytes: &[u8]) {
    let src = d.root.join(name);
    std::fs::write(&src, bytes).unwrap();
    d.engine.add_stored_file(book, &src).await.unwrap();
}

async fn records(d: &Device) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM store_files")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// Two books on `a` with the same bytes, both records on `b`, in id order there.
async fn twins(server: &TestServer, a: &Device, b: &Device, bytes: &[u8]) -> (i64, i64) {
    let one = book_titled(a, "Middlemarch").await;
    let two = book_titled(a, "Daniel Deronda").await;
    add_file(a, one, "m.epub", bytes).await;
    add_file(a, two, "d.epub", bytes).await;
    sync(a, server).await;
    sync(b, server).await;
    let mut ids: Vec<i64> = b
        .engine
        .stored_file_sync(None)
        .await
        .unwrap()
        .files
        .iter()
        .map(|f| f.file.id)
        .collect();
    ids.sort_unstable();
    let [first, second] = ids[..] else {
        panic!("{ids:?}");
    };
    (first, second)
}

async fn presence_of(d: &Device, file: i64) -> Presence {
    d.engine
        .stored_file_sync(None)
        .await
        .unwrap()
        .files
        .into_iter()
        .find(|f| f.file.id == file)
        .unwrap()
        .file
        .presence
}

#[tokio::test]
async fn a_copy_from_another_book_here_is_checked_and_never_makes_a_record() {
    let (server, a, b) = pair().await;
    let (first, second) = twins(&server, &a, &b, b"Dorothea Brooke").await;
    let FetchOutcome::Here(here) = fetch(&b, &server, first).await else {
        panic!("fetched");
    };
    std::fs::write(here.path.unwrap(), b"Rosamond Vincy!").unwrap();

    let out = fetch(&b, &server, second).await;
    let FetchOutcome::Here(second_here) = out else {
        panic!("the damaged copy was refused and the file fetched instead: {out:?}");
    };
    assert_eq!(second_here.presence, Presence::Present);
    assert_eq!(
        std::fs::read(second_here.path.unwrap()).unwrap(),
        b"Dorothea Brooke"
    );
    assert_eq!(records(&b).await, 2, "a fetch never makes a record");
    assert_eq!(
        presence_of(&b, first).await,
        Presence::Damaged,
        "the copy found to be other bytes is marked so"
    );
    sync(&b, &server).await;
    assert_eq!(server.files(), 1, "no file was made from damaged bytes");
    assert_eq!(
        files_under(&b.root.join("books"))
            .iter()
            .filter(|p| p.starts_with(".incoming"))
            .count(),
        0,
        "the refused copy's temp file went at once"
    );
}

#[tokio::test]
async fn a_fetch_resumed_by_a_sync_lands_under_the_record_asked_for_after_a_restart() {
    let (server, a, mut b) = pair().await;
    let (_, asked) = twins(&server, &a, &b, &bytes_of(TWO_CHUNKS)).await;
    server.drop_at("chunk down", 2);
    let cut = fetch(&b, &server, asked).await;
    assert!(matches!(cut, FetchOutcome::Waiting { .. }), "{cut:?}");
    b.engine = Engine::open(EngineConfig::rooted_at(&b.root))
        .await
        .unwrap();

    sync(&b, &server).await;
    let after = b.engine.stored_file_sync(None).await.unwrap().files;
    for f in &after {
        if f.file.id == asked {
            assert_eq!(
                f.file.presence,
                Presence::Present,
                "the asked record arrived"
            );
            let title = b
                .engine
                .get_book(f.file.book_id.unwrap())
                .await
                .unwrap()
                .unwrap()
                .title
                .unwrap();
            assert_eq!(
                f.file.rel_path,
                Some(format!("George Eliot/{title}/{title}.epub")),
                "in its own book's folder"
            );
        } else {
            assert_eq!(f.file.presence, Presence::NotHere, "nothing placed unasked");
        }
        assert_eq!(f.transfer, FileTransfer::Idle);
    }
}

#[tokio::test]
async fn every_record_asked_for_one_content_is_filled_by_one_download() {
    let (server, a, b) = pair().await;
    let (first, second) = twins(&server, &a, &b, b"Gwendolen Harleth").await;
    for file in [first, second] {
        server.drop_at("chunk down", 1);
        let cut = fetch(&b, &server, file).await;
        assert!(matches!(cut, FetchOutcome::Waiting { .. }), "{cut:?}");
    }
    sync(&b, &server).await;
    for file in [first, second] {
        assert_eq!(presence_of(&b, file).await, Presence::Present);
    }
    assert_eq!(server.count("chunk down"), 3, "two lost, then one download");
}

#[tokio::test]
async fn a_copy_of_a_removed_books_file_is_never_let_go() {
    let (server, a, b) = pair().await;
    shared(&server, &a, &b, b"Casaubon").await;
    let book = book_on(&a).await;
    let file = only_file(&a, book).await;
    a.engine
        .delete_book_via(book, |_| Ok(server.clone()))
        .await
        .unwrap();
    sync(&a, &server).await;
    assert_eq!(
        let_go_of(&a, file.id).await,
        None,
        "sync no longer carries it"
    );
    let refused = a
        .engine
        .drop_stored_file_copy_via(file.id, |_| Ok(server.clone()))
        .await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(std::fs::read(file.path.unwrap()).unwrap(), b"Casaubon");
}

#[tokio::test]
async fn a_device_whose_files_live_in_calibre_fetches_nothing() {
    let (server, a, b) = pair().await;
    let (_, file) = shared(&server, &a, &b, b"Middlemarch").await;
    b.engine.set_file_home(FileHome::Calibre).await.unwrap();
    let refused = b
        .engine
        .fetch_stored_file_via(file, |_| Ok(server.clone()))
        .await;
    assert!(
        matches!(refused, Err(crate::EngineError::InvalidInput(_))),
        "{refused:?}"
    );
    assert_eq!(sync(&b, &server).await.files, None);
    assert_eq!(server.count("chunk down"), 0);
}

/// Folding two books keeps both files on the folding device and on the other, each fetchable.
async fn fold_keeps_both_files(fold_on_b: bool) {
    let (server, a, b) = pair().await;
    let keep = book_titled(&a, "Middlemarch").await;
    let goes = book_titled(&a, "Middlemarch (copy)").await;
    add_file(&a, keep, "one.epub", b"first edition").await;
    add_file(&a, goes, "two.epub", b"second edition").await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    if fold_on_b {
        let kb = book_on(&b).await;
        let gb: i64 = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch (copy)'")
            .fetch_one(b.engine.storage().pool())
            .await
            .unwrap();
        b.engine.merge_books(gb, kb).await.unwrap();
    } else {
        a.engine.merge_books(goes, keep).await.unwrap();
    }
    for _ in 0..2 {
        sync(&a, &server).await;
        sync(&b, &server).await;
    }
    let on_a = a.engine.stored_files(book_on(&a).await).await.unwrap();
    assert_eq!(on_a.len(), 2, "{on_a:?}");
    assert!(on_a.iter().all(|f| f.presence == Presence::Present));
    let on_b = b.engine.stored_files(book_on(&b).await).await.unwrap();
    assert_eq!(on_b.len(), 2, "{on_b:?}");
    for f in on_b {
        assert!(
            matches!(fetch(&b, &server, f.id).await, FetchOutcome::Here(_)),
            "{f:?}"
        );
    }
}

#[tokio::test]
async fn folding_two_books_here_keeps_both_files_on_every_device() {
    fold_keeps_both_files(false).await;
}

#[tokio::test]
async fn a_fold_from_another_device_keeps_both_files() {
    fold_keeps_both_files(true).await;
}

#[tokio::test]
async fn leaving_waits_for_a_transfer_under_way() {
    let (server, a, _b) = pair().await;
    let book = add_book(&a).await;
    add_file(&a, book, "Middlemarch.epub", b"Middlemarch").await;
    server.hold_on("whole");
    let syncing = sync(&a, &server);
    let leaving = async {
        server.held().await;
        let leave = a.engine.leave_sync_library();
        tokio::pin!(leave);
        let early = tokio::time::timeout(std::time::Duration::from_millis(300), &mut leave).await;
        assert!(early.is_err(), "leaving did not wait for the upload");
        server.release();
        leave.await
    };
    let (synced, left) = tokio::join!(syncing, leaving);
    assert!(synced.files.unwrap().sent);
    left.unwrap();
}

/// A download asked for whose ask went away before it finished: the sync that finishes it keeps
/// the verified bytes and ends it, and nothing is fetched again.
async fn settled_within_two_syncs(d: &Device, server: &TestServer) {
    let mut waiting = true;
    for _ in 0..2 {
        let files = sync(d, server).await.files.unwrap();
        assert_eq!(files.failed, None);
        waiting = files.waiting;
        if !waiting {
            break;
        }
    }
    assert!(!waiting, "the download ended");
    let partials: Vec<String> = files_under(&d.root.join("books"))
        .into_iter()
        .filter(|p| p.ends_with(".fetch"))
        .collect();
    assert!(partials.is_empty(), "{partials:?}");
}

async fn an_ask_whose_book_goes(removed_on_a: bool) {
    let (server, a, b) = pair().await;
    let bytes = bytes_of(TWO_CHUNKS);
    let (book, file) = shared(&server, &a, &b, &bytes).await;
    server.drop_at("chunk down", 2);
    let cut = fetch(&b, &server, file).await;
    assert!(matches!(cut, FetchOutcome::Waiting { .. }), "{cut:?}");
    if removed_on_a {
        a.engine
            .delete_book_via(book_on(&a).await, |_| Ok(server.clone()))
            .await
            .unwrap();
        sync(&a, &server).await;
    } else {
        b.engine
            .delete_book_via(book, |_| Ok(server.clone()))
            .await
            .unwrap();
    }
    // Removed for good, the book names its file no more: what was asked for is forgotten, and
    // the partial download goes, since this device never held the file.
    settled_within_two_syncs(&b, &server).await;
    let unreferenced = b.engine.unreferenced_stored_files().await.unwrap();
    let [record] = unreferenced.as_slice() else {
        panic!("{unreferenced:?}");
    };
    assert_eq!(record.id, file);
    assert_ne!(record.presence, Presence::Present);
}

#[tokio::test]
async fn a_download_whose_book_was_removed_here_ends() {
    an_ask_whose_book_goes(false).await;
}

#[tokio::test]
async fn a_download_whose_book_was_removed_elsewhere_ends() {
    an_ask_whose_book_goes(true).await;
}

#[tokio::test]
async fn a_download_asked_for_a_book_folded_away_goes_to_the_book_it_was_folded_into() {
    let (server, a, b) = pair().await;
    let bytes = bytes_of(TWO_CHUNKS);
    let (_, asked) = twins(&server, &a, &b, &bytes).await;
    server.drop_at("chunk down", 2);
    let cut = fetch(&b, &server, asked).await;
    assert!(matches!(cut, FetchOutcome::Waiting { .. }), "{cut:?}");
    let records = b.engine.stored_file_sync(None).await.unwrap().files;
    let book_of = |id: i64| {
        records
            .iter()
            .find(|f| f.file.id == id)
            .and_then(|f| f.file.book_id)
            .unwrap()
    };
    let folded = book_of(asked);
    let other = records.iter().find(|f| f.file.id != asked).unwrap().file.id;
    let kept_book = book_of(other);
    let kept_book = b
        .engine
        .merge_books(folded, kept_book)
        .await
        .unwrap()
        .remains;

    settled_within_two_syncs(&b, &server).await;
    let held: Vec<StoredFile> = b
        .engine
        .stored_files(kept_book)
        .await
        .unwrap()
        .into_iter()
        .filter(|f| f.presence == Presence::Present)
        .collect();
    let [here] = held.as_slice() else {
        panic!("{held:?}");
    };
    assert_eq!(std::fs::read(here.path.as_ref().unwrap()).unwrap(), bytes);
}

/// The reader on `d` makes a small image Middlemarch's cover, so that `d` has cover work.
async fn a_cover_to_send(d: &Device) {
    let src = d.root.join("chosen.png");
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(4, 6, |x, y| image::Rgb([9, (x * 50) as u8, (y * 30) as u8]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    std::fs::write(&src, out.into_inner()).unwrap();
    d.engine
        .set_book_cover(book_on(d).await, &src)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_upload_queued_while_the_store_is_away_is_sent_by_the_first_sync_after_it_is_back() {
    let (server, a, _b) = pair().await;
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, bytes_of(300)).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    let (store, away) = (a.root.join("books"), a.root.join("books-away"));
    std::fs::rename(&store, &away).unwrap();
    a_cover_to_send(&a).await;

    let out = sync(&a, &server).await;
    assert!(out.covers.unwrap().sent, "covers move all the same");
    let files = out.files.unwrap();
    assert!(!files.sent && files.waiting, "{files:?}");
    let on_a = only_file(&a, book).await;
    assert_eq!(
        transfer_of(&a, on_a.id).await,
        FileTransfer::ToSend { refused: None },
        "the row is left as it was"
    );

    std::fs::rename(&away, &store).unwrap();
    let files = sync(&a, &server).await.files.unwrap();
    assert!(files.sent && !files.waiting, "{files:?}");
}

#[tokio::test]
async fn a_fetch_asked_for_before_the_store_went_away_is_carried_on_once_it_is_back() {
    let (server, a, b) = pair().await;
    let bytes = bytes_of(TWO_CHUNKS);
    let (book, file) = shared(&server, &a, &b, &bytes).await;
    // A folder the reader chose: gone, it is missing, not merely not made yet.
    let shelf = tempfile::tempdir().unwrap();
    let store = shelf.path().join("Books");
    std::fs::create_dir(&store).unwrap();
    b.engine
        .set_store_location(Some(&store), false)
        .await
        .unwrap();
    server.drop_at("chunk down", 1);
    assert!(matches!(
        fetch(&b, &server, file).await,
        FetchOutcome::Waiting { .. }
    ));
    let away = shelf.path().join("Books-away");
    std::fs::rename(&store, &away).unwrap();
    a_cover_to_send(&b).await;

    let out = sync(&b, &server).await;
    assert!(out.covers.unwrap().sent, "covers move all the same");
    assert!(
        matches!(
            transfer_of(&b, file).await,
            FileTransfer::ToFetch { refused: None, .. }
        ),
        "the row is left as it was: {:?}",
        transfer_of(&b, file).await
    );

    std::fs::rename(&away, &store).unwrap();
    let files = sync(&b, &server).await.files.unwrap();
    assert!(files.fetched, "{files:?}");
    let here = only_file(&b, book).await;
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), bytes);
}

#[tokio::test]
async fn files_queued_while_calibre_was_the_home_are_sent_once_bookmole_is_again() {
    let (server, a, _b) = pair().await;
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, bytes_of(300)).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    a.engine.set_file_home(FileHome::Calibre).await.unwrap();
    a_cover_to_send(&a).await;

    let out = sync(&a, &server).await;
    assert!(out.covers.unwrap().sent);
    assert_eq!(out.files, None);
    let on_a = only_file(&a, book).await;
    assert_eq!(
        transfer_of(&a, on_a.id).await,
        FileTransfer::ToSend { refused: None }
    );

    a.engine.set_file_home(FileHome::Bookmole).await.unwrap();
    let files = sync(&a, &server).await.files.unwrap();
    assert!(files.sent && !files.waiting, "{files:?}");
}

#[tokio::test]
async fn bytes_that_are_both_a_book_file_and_a_cover_land_in_both_places() {
    let (server, a, b) = pair().await;
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(4, 6, image::Rgb([30, 60, 90]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    let image = out.into_inner();
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.png");
    std::fs::write(&src, &image).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    a.engine.set_book_cover(book, &src).await.unwrap();
    sync(&a, &server).await;

    sync(&b, &server).await;
    let on_b = book_on(&b).await;
    let shown = b
        .engine
        .storage()
        .get_book(on_b)
        .await
        .unwrap()
        .unwrap()
        .cover_path
        .expect("the cover is shown");
    assert_eq!(std::fs::read(shown).unwrap(), image);
    let record = only_file(&b, on_b).await;
    assert_eq!(
        record.presence,
        Presence::Present,
        "and the book's file is held"
    );
}

#[tokio::test]
async fn bytes_held_only_as_a_cover_are_still_fetched_for_a_book_file_naming_them() {
    let (server, a, b) = pair().await;
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(4, 6, image::Rgb([90, 60, 30]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    let image = out.into_inner();
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.png");
    std::fs::write(&src, &image).unwrap();
    a.engine.set_book_cover(book, &src).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;

    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    let on_b = book_on(&b).await;
    let record = only_file(&b, on_b).await;
    // The ask is kept when the fetch is cut; a sync carries it on through the store of every kind.
    server.drop_at("chunk down", 1);
    assert!(matches!(
        fetch(&b, &server, record.id).await,
        FetchOutcome::Waiting { .. }
    ));
    sync(&b, &server).await;
    let here = only_file(&b, on_b).await;
    assert_eq!(
        here.presence,
        Presence::Present,
        "a copy as a cover is not the book's file"
    );
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), image);
}

/// While the book store cannot be used, a run asks of each book file once, leaves it due and goes
/// on. A kernel that asked again within the run, or set the file aside, would try book files over
/// and over, or keep them waiting long after the store is back.
#[tokio::test]
async fn a_run_without_the_book_store_asks_once_of_each_book_file_and_leaves_it_due() {
    use fongo_sync_client::protocol::FileRef;
    let (server, a, _b) = pair().await;
    let mut books = Vec::new();
    for n in 0..3 {
        let book = add_book(&a).await;
        let src = a.root.join(format!("Middlemarch-{n}.epub"));
        std::fs::write(&src, bytes_of(300 + n)).unwrap();
        a.engine.add_stored_file(book, &src).await.unwrap();
        books.push(book);
    }
    std::fs::rename(a.root.join("books"), a.root.join("books-away")).unwrap();
    a_cover_to_send(&a).await;
    assert!(sync(&a, &server).await.covers.unwrap().sent);
    let mut files: Vec<FileRef> = (0..3).map(|n| FileRef::of(&bytes_of(300 + n))).collect();
    let super::identity::Stored::Found(identity) = a.engine.identities().read().await.unwrap()
    else {
        panic!("a syncs");
    };
    let store = Asked {
        store: super::file_store::LibraryFiles {
            books: None,
            covers: super::cover_store::CoverFiles::new(
                a.engine.storage().clone(),
                a.engine.config.images_dir.clone(),
            ),
            book_files: files.iter().copied().collect(),
            answered_away: std::sync::Arc::default(),
        },
        asked: std::sync::Mutex::default(),
    };
    let mut conn = a.engine.storage().pool().acquire().await.unwrap();
    let run = fongo_sync_client::upload(
        &mut conn,
        &super::replica().unwrap(),
        &server,
        &identity.credentials,
        &store,
        super::session::now,
        16,
    )
    .await
    .unwrap();
    drop(conn);
    assert_eq!(
        (run.away, run.parked, run.done, run.waiting),
        (3, 0, 0, 3),
        "{run:?}"
    );
    let mut asked = store.asked.into_inner().unwrap();
    asked.sort_by_key(|f| f.hash.0);
    files.sort_by_key(|f| f.hash.0);
    assert_eq!(asked, files, "each book file once");
    for book in books {
        let file = only_file(&a, book).await;
        assert_eq!(
            transfer_of(&a, file.id).await,
            FileTransfer::ToSend { refused: None }
        );
    }
}

/// Without the book store, one sync asks of each book file once, however many other files queue
/// behind them: a run asks of every book file that waits before it reaches the rest, and so a
/// sync makes one run then, of as many files as its runs would take.
#[tokio::test]
async fn a_sync_without_the_book_store_asks_of_each_book_file_once() {
    let (server, a, _b) = pair().await;
    sync(&a, &server).await;
    for n in 0..3 {
        let book = add_book(&a).await;
        let src = a.root.join(format!("Middlemarch-{n}.epub"));
        std::fs::write(&src, bytes_of(300 + n)).unwrap();
        a.engine.add_stored_file(book, &src).await.unwrap();
    }
    std::fs::rename(a.root.join("books"), a.root.join("books-away")).unwrap();
    let asked = || {
        a.engine
            .sync
            .answered_away
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let cover = async |n: u8| {
        let book = add_book(&a).await;
        let src = a.root.join(format!("cover-{n}.png"));
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(4, 6, |x, y| image::Rgb([n, (x * 50) as u8, (y * 30) as u8]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&src, out.into_inner()).unwrap();
        a.engine.set_book_cover(book, &src).await.unwrap();
    };
    // The first file pass also walks every file into the queues, which asks of each once more.
    cover(0).await;
    sync(&a, &server).await;
    let before = asked();
    assert!(before > 0);
    for n in 1..=40 {
        cover(n).await;
    }

    let out = sync(&a, &server).await;
    assert!(out.covers.unwrap().sent);
    assert_eq!(asked() - before, 3);
}

/// The store a run is given, noting each file the run asks it to read or write.
struct Asked {
    store: super::file_store::LibraryFiles,
    asked: std::sync::Mutex<Vec<fongo_sync_client::protocol::FileRef>>,
}

impl fongo_sync_client::FileStore for Asked {
    type Reader = super::file_store::Reader;
    type Partial = super::file_store::Partial;

    async fn open(
        &self,
        file: &fongo_sync_client::protocol::FileRef,
    ) -> Result<Option<Self::Reader>, fongo_sync_client::StoreError> {
        self.asked.lock().unwrap().push(*file);
        fongo_sync_client::FileStore::open(&self.store, file).await
    }

    async fn partial(
        &self,
        file: &fongo_sync_client::protocol::FileRef,
        token: &fongo_sync_client::PartialToken,
    ) -> Result<Self::Partial, fongo_sync_client::StoreError> {
        self.asked.lock().unwrap().push(*file);
        fongo_sync_client::FileStore::partial(&self.store, file, token).await
    }

    async fn accept(
        &self,
        file: &fongo_sync_client::protocol::FileRef,
        token: &fongo_sync_client::PartialToken,
    ) -> Result<(), fongo_sync_client::StoreError> {
        fongo_sync_client::FileStore::accept(&self.store, file, token).await
    }

    async fn discard(
        &self,
        file: &fongo_sync_client::protocol::FileRef,
        token: &fongo_sync_client::PartialToken,
    ) -> Result<(), fongo_sync_client::StoreError> {
        fongo_sync_client::FileStore::discard(&self.store, file, token).await
    }
}

#[tokio::test]
async fn a_copy_on_a_device_that_does_not_sync_is_known_not_to_be_let_go_without_asking() {
    let d = device(FileHome::Bookmole).await;
    let book = add_book(&d).await;
    let src = d.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the only copy").unwrap();
    d.engine.add_stored_file(book, &src).await.unwrap();
    let file = only_file(&d, book).await;
    assert_eq!(
        d.engine.stored_file_sync(None).await.unwrap().paused,
        Some(FilesPaused::SyncOff)
    );
    assert_eq!(let_go_of(&d, file.id).await, Some(LetGo::FilesDoNotMove));

    sqlx::query("UPDATE store_files SET content = X'00' WHERE id = ?")
        .bind(file.id)
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(
        let_go_of(&d, file.id).await,
        Some(LetGo::NotCarried),
        "a reference sync cannot read is a file it does not carry"
    );
}

/// What letting go of `file` on `d` does, beside what `let_go` said of it just before.
async fn hint_then_drop(
    d: &Device,
    server: &TestServer,
    file: i64,
) -> (Option<LetGo>, std::result::Result<DropOutcome, String>) {
    let hint = let_go_of(d, file).await;
    let dropped = d
        .engine
        .drop_stored_file_copy_via(file, |_| Ok(server.clone()))
        .await
        .map_err(|e| e.to_string());
    (hint, dropped)
}

#[tokio::test]
async fn letting_a_copy_go_does_what_its_hint_said() {
    let mut seen = Vec::new();

    let (server, a, b) = pair().await;
    server.offer_files(false);
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the recorded bytes").unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(&a, &server).await;
    let file = only_file(&a, book).await;
    let path = file.path.clone().unwrap();
    seen.push(("not sent", hint_then_drop(&a, &server, file.id).await));

    std::fs::write(&path, b"someone else's, and longer").unwrap();
    seen.push(("other size", hint_then_drop(&a, &server, file.id).await));
    std::fs::write(&path, b"the recorded bytes").unwrap();

    server.offer_files(true);
    sync(&a, &server).await;
    sync(&b, &server).await;
    sync(&a, &server).await;
    a.engine.set_file_home(FileHome::Calibre).await.unwrap();
    seen.push(("calibre home", hint_then_drop(&a, &server, file.id).await));
    assert!(path.is_file(), "a copy nothing would fetch back is kept");
    a.engine.set_file_home(FileHome::Bookmole).await.unwrap();
    std::fs::write(&path, b"someone else's!!!!").unwrap();
    seen.push(("same size", hint_then_drop(&a, &server, file.id).await));
    std::fs::write(&path, b"the recorded bytes").unwrap();

    let on_b = book_on(&b).await;
    let held_elsewhere = only_file(&b, on_b).await;
    seen.push((
        "not here",
        hint_then_drop(&b, &server, held_elsewhere.id).await,
    ));
    seen.push(("on the server", hint_then_drop(&a, &server, file.id).await));

    let (server, a, b) = pair().await;
    shared(&server, &a, &b, b"Casaubon").await;
    let gone = book_on(&a).await;
    let file = only_file(&a, gone).await;
    a.engine
        .delete_book_via(gone, |_| Ok(server.clone()))
        .await
        .unwrap();
    sync(&a, &server).await;
    seen.push(("no book", hint_then_drop(&a, &server, file.id).await));

    let alone = device(FileHome::Bookmole).await;
    let book = add_book(&alone).await;
    let src = alone.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the only copy").unwrap();
    alone.engine.add_stored_file(book, &src).await.unwrap();
    let file = only_file(&alone, book).await;
    seen.push(("sync off", hint_then_drop(&alone, &server, file.id).await));
    sqlx::query("UPDATE store_files SET content = X'00' WHERE id = ?")
        .bind(file.id)
        .execute(alone.engine.storage().pool())
        .await
        .unwrap();
    seen.push((
        "not carried",
        hint_then_drop(&alone, &server, file.id).await,
    ));

    let hints: Vec<(&str, Option<LetGo>)> = seen.iter().map(|(s, (h, _))| (*s, *h)).collect();
    assert_eq!(
        hints,
        [
            ("not sent", Some(LetGo::NotSent)),
            ("other size", Some(LetGo::BytesDiffer)),
            ("calibre home", Some(LetGo::FilesDoNotMove)),
            ("same size", Some(LetGo::Ask)),
            ("not here", None),
            ("on the server", Some(LetGo::Ask)),
            ("no book", None),
            ("sync off", Some(LetGo::FilesDoNotMove)),
            ("not carried", Some(LetGo::NotCarried)),
        ]
    );
    for (state, (hint, dropped)) in &seen {
        match hint {
            Some(LetGo::NotSent) => assert_eq!(dropped, &Ok(DropOutcome::Kept), "{state}"),
            Some(LetGo::Ask) => {}
            _ => assert!(dropped.is_err(), "{state}: {hint:?} but {dropped:?}"),
        }
    }
    let asked: Vec<_> = seen
        .iter()
        .filter(|(_, (h, _))| *h == Some(LetGo::Ask))
        .map(|(s, (_, d))| (*s, d.is_ok()))
        .collect();
    assert_eq!(
        asked,
        [("same size", false), ("on the server", true)],
        "where only the server could say, the drop asked it; bytes of the record's size that are \
         not its bytes are refused by the drop's own check"
    );
}
