//! Book files moving between real engines through [`TestServer`]: each device has its own data
//! directory, database and book store.

use std::path::{Path, PathBuf};

use super::test_server::TestServer;
use super::{
    DropOutcome, FetchOutcome, FileRefusal, FileTransfer, FilesFailure, FilesPaused, Receiver,
};
use crate::config::EngineConfig;
use crate::storage::FileHome;
use crate::{Book, Engine, Presence, RecoveryCode, StoredFile, SyncOutcome};

use super::http::Origin;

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
    assert_eq!(
        files_under(&b.root.join("books")),
        ["George Eliot/Middlemarch/Middlemarch.epub"],
        "no partial file is left behind"
    );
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

    let carried = sync(&b, &server).await.files.unwrap();
    assert!(carried.fetched && !carried.waiting, "{carried:?}");
    assert_eq!(
        server.count("chunk down"),
        3,
        "the first chunk came once; only the lost one came again"
    );
    let here = only_file(&b, book).await;
    assert_eq!(here.presence, Presence::Present);
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), bytes);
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
    let (server, a, _b) = pair().await;
    server.refuse_files(Some((429, "rate_limited")));
    let book = add_book(&a).await;
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, bytes_of(100)).unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();

    let files = sync(&a, &server).await.files.unwrap();
    assert_eq!(files.failed, Some(FilesFailure::TryLater), "{files:?}");
    assert_eq!(files.stopped, None);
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
    let dropped = a
        .engine
        .drop_stored_file_copy_via(file.id, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert_eq!(dropped, DropOutcome::Dropped);
    assert!(!file.path.as_ref().unwrap().exists());
    assert_eq!(only_file(&a, book).await.presence, Presence::NotHere);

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

    let refused = a
        .engine
        .drop_stored_file_copy_via(file.id, |_| Ok(server.clone()))
        .await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"someone else's!!!!");
}
