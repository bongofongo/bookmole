//! Covers no provider can give back moving between real engines through [`TestServer`], unasked,
//! whatever each device's file home.

use std::path::{Path, PathBuf};

use super::test_server::TestServer;
use super::{FileRefusal, FilesFailure, FilesOutcome, Receiver};
use crate::config::EngineConfig;
use crate::storage::{CoverRef, FileHome};
use crate::{Book, Engine, RecoveryCode, SyncOutcome};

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

/// Two devices of one library whose book files live in calibre, a server that takes files, and
/// Middlemarch on both.
async fn pair() -> (TestServer, Device, Device) {
    let server = TestServer::default();
    server.offer_files(true);
    let a = device(FileHome::Calibre).await;
    let b = device(FileHome::Calibre).await;
    let code: RecoveryCode = a
        .engine
        .create_sync_library_via(origin(), "Study", &server)
        .await
        .unwrap();
    b.engine
        .join_sync_library_via(origin(), code.as_str(), "Reading chair", &server)
        .await
        .unwrap();
    let book = Book {
        title: Some("Middlemarch".into()),
        authors: vec!["George Eliot".into()],
        cover_url: Some("https://covers.example.test/middlemarch.jpg".into()),
        ..Default::default()
    };
    a.engine.storage().upsert_book(&book, None).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    (server, a, b)
}

async fn sync(d: &Device, server: &TestServer) -> SyncOutcome {
    d.engine
        .sync_now_with(|_| Ok(server.clone()), Receiver::default())
        .await
        .unwrap()
}

async fn book_on(d: &Device) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch'")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// A PNG of its own for each `seed`.
fn png(seed: u8) -> Vec<u8> {
    let img = image::RgbImage::from_fn(6, 9, |x, y| {
        image::Rgb([seed, (x * 40) as u8, (y * 25) as u8])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// The reader on `d` makes `bytes` Middlemarch's cover.
async fn set_cover(d: &Device, bytes: &[u8]) {
    let src = d.root.join("chosen.png");
    std::fs::write(&src, bytes).unwrap();
    d.engine
        .set_book_cover(book_on(d).await, &src)
        .await
        .unwrap();
}

/// The bytes of the cover `d` shows for Middlemarch, if any.
async fn shown(d: &Device) -> Option<Vec<u8>> {
    let book = d
        .engine
        .storage()
        .get_book(book_on(d).await)
        .await
        .unwrap()
        .unwrap();
    book.cover_path.map(|p| std::fs::read(p).unwrap())
}

async fn shown_cover(d: &Device) -> Option<Vec<u8>> {
    d.engine
        .storage()
        .shown_cover_of(book_on(d).await)
        .await
        .unwrap()
}

fn sha(bytes: &[u8]) -> String {
    crate::storage::sha256_hex(&fongo_sync_client::protocol::FileRef::of(bytes).hash)
}

/// Every file in the covers folder and below it.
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
                out.push(p.strip_prefix(root).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn a_readers_cover_set_on_one_device_shows_on_another_unasked() {
    let (server, a, b) = pair().await;
    let cover = png(1);
    set_cover(&a, &cover).await;

    let sent = sync(&a, &server).await;
    let covers = sent.covers.expect("a cover sync carries");
    assert!(covers.sent && !covers.waiting, "{covers:?}");
    assert_eq!(server.files(), 1);
    assert_eq!(sent.files, None, "book files do not move from calibre");

    let got = sync(&b, &server).await;
    let covers = got.covers.expect("a cover sync carries");
    assert!(covers.fetched && !covers.waiting, "{covers:?}");
    assert_eq!(covers.failed, None);
    assert_eq!(shown(&b).await, Some(cover.clone()), "no request was made");
    assert_eq!(shown_cover(&b).await, shown_cover(&a).await);
    assert!(
        !got.covers_to_fetch.contains(&book_on(&b).await),
        "its URL's cover would replace the reader's"
    );
    let path = b
        .engine
        .storage()
        .get_book(book_on(&b).await)
        .await
        .unwrap()
        .unwrap()
        .cover_path
        .unwrap();
    assert!(Path::new(&path).starts_with(b.engine.images_dir()));
    assert!(
        !files_under(b.engine.images_dir())
            .iter()
            .any(|f| f.starts_with(".incoming/") && f.ends_with(".part")),
        "no partial file is left behind"
    );

    let again = sync(&b, &server).await;
    assert_eq!(
        again.covers,
        Some(FilesOutcome::default()),
        "a cover held is not fetched again"
    );
}

#[tokio::test]
async fn replacing_a_cover_replaces_it_on_the_other_device() {
    let (server, a, b) = pair().await;
    set_cover(&a, &png(1)).await;
    sync(&a, &server).await;
    sync(&b, &server).await;

    let second = png(2);
    set_cover(&a, &second).await;
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(got.covers.unwrap().fetched);
    assert_eq!(shown(&b).await, Some(second));
}

#[tokio::test]
async fn a_damaged_cover_is_thrown_away_and_never_shown() {
    let (server, a, b) = pair().await;
    set_cover(&a, &png(1)).await;
    sync(&a, &server).await;
    server.tamper_chunks(true);

    let got = sync(&b, &server).await;
    let covers = got.covers.unwrap();
    assert!(covers.waiting && !covers.fetched, "{covers:?}");
    assert_eq!(shown(&b).await, None);
    let left = files_under(b.engine.images_dir());
    for rel in &left {
        assert!(
            rel.starts_with(".incoming/"),
            "only a partial file may be there: {left:?}"
        );
        assert_eq!(
            std::fs::metadata(b.engine.images_dir().join(rel))
                .unwrap()
                .len(),
            0,
            "no byte that failed its check was kept"
        );
    }
}

#[tokio::test]
async fn over_its_allowance_a_library_syncs_the_cover_row_and_sends_no_cover() {
    let (server, a, b) = pair().await;
    server.allowance(Some(10));
    set_cover(&a, &png(1)).await;

    let out = sync(&a, &server).await;
    assert!(out.sent, "the row went");
    let covers = out.covers.unwrap();
    assert_eq!(covers.stopped, Some(FileRefusal::OverAllowance));
    assert!(covers.waiting && !covers.sent);
    assert_eq!(server.files(), 0);

    let got = sync(&b, &server).await;
    assert_eq!(
        shown_cover(&b).await,
        shown_cover(&a).await,
        "the row arrived"
    );
    assert_eq!(shown(&b).await, None);
    assert!(got.covers.unwrap().waiting);
    assert!(
        got.covers_to_fetch.is_empty(),
        "the URL's cover is not fetched over the reader's: {:?}",
        got.covers_to_fetch
    );
}

#[tokio::test]
async fn a_server_asking_to_wait_is_reported_as_temporary_for_covers() {
    for (status, code) in [(429, "rate_limited"), (503, "unavailable")] {
        let (server, a, _b) = pair().await;
        server.refuse_files(Some((status, code)));
        set_cover(&a, &png(1)).await;

        let covers = sync(&a, &server).await.covers.unwrap();
        assert_eq!(covers.failed, Some(FilesFailure::TryLater), "{status}");
        assert_eq!(covers.stopped, None, "{status}: not the allowance");
        assert!(covers.waiting);

        server.refuse_files(None);
        let covers = sync(&a, &server).await.covers.unwrap();
        assert!(covers.sent && covers.failed.is_none(), "{covers:?}");
    }
}

#[tokio::test]
async fn a_device_that_already_holds_the_bytes_downloads_nothing() {
    let (server, a, b) = pair().await;
    let cover = png(1);
    // Another book on `b` already has this image as its cover.
    let other = b
        .engine
        .storage()
        .upsert_book(
            &Book {
                title: Some("Romola".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let src = b.root.join("same.png");
    std::fs::write(&src, &cover).unwrap();
    b.engine.set_book_cover(other, &src).await.unwrap();

    set_cover(&a, &cover).await;
    sync(&a, &server).await;
    let before = server.count("chunk down");
    sync(&b, &server).await;
    assert_eq!(server.count("chunk down"), before, "nothing was downloaded");
    assert_eq!(shown(&b).await, Some(cover));
}

#[tokio::test]
async fn a_cover_never_lands_on_another_file_at_its_name() {
    let (server, a, b) = pair().await;
    let cover = png(1);
    set_cover(&a, &cover).await;
    sync(&a, &server).await;
    let images = b.engine.images_dir().to_path_buf();
    std::fs::create_dir_all(&images).unwrap();
    let squatter = images.join(format!("{}.png", sha(&cover)));
    std::fs::write(&squatter, b"something else entirely").unwrap();

    sync(&b, &server).await;
    assert_eq!(
        std::fs::read(&squatter).unwrap(),
        b"something else entirely",
        "the file there is kept as it was"
    );
    assert_eq!(shown(&b).await, Some(cover.clone()));
    assert!(images.join(format!("{}.1.png", sha(&cover))).is_file());
}

#[tokio::test]
async fn a_cover_from_a_url_is_never_sent_and_a_cover_let_go_elsewhere_is_fetched_from_its_url() {
    let (server, a, b) = pair().await;
    set_cover(&a, &png(1)).await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert!(shown(&b).await.is_some());

    // The reader on `a` takes the cover from the book's URL instead.
    let images = a.engine.images_dir().to_path_buf();
    let downloaded = tokio::task::spawn_blocking(move || {
        crate::images::store_cover_from(&png(3), &images, crate::images::CoverOrigin::Url)
    })
    .await
    .unwrap()
    .unwrap();
    a.engine
        .storage()
        .set_cover_as(book_on(&a).await, &downloaded, None, CoverRef::Provider)
        .await
        .unwrap();
    let files = server.files();
    sync(&a, &server).await;
    assert_eq!(server.files(), files, "a cover from a URL is not sent");

    let got = sync(&b, &server).await;
    assert_eq!(shown_cover(&b).await, None);
    assert_eq!(shown(&b).await, None, "the cover let go of is not shown");
    assert_eq!(got.covers_to_fetch, [book_on(&b).await]);
}

#[tokio::test]
async fn a_cover_held_before_covers_synced_travels_but_never_replaces_one_named_elsewhere() {
    let (server, a, b) = pair().await;
    // `a` held a cover from the book's own file before this version.
    let held = png(4);
    let images = a.engine.images_dir().to_path_buf();
    let stored = {
        let held = held.clone();
        tokio::task::spawn_blocking(move || crate::images::store_cover(&held, &images))
            .await
            .unwrap()
            .unwrap()
    };
    let on_a = book_on(&a).await;
    a.engine
        .storage()
        .set_cover(on_a, &stored, None)
        .await
        .unwrap();
    // And so did `b`, a different one, while `a` named the first cover as the book's.
    let other = png(5);
    let images = b.engine.images_dir().to_path_buf();
    let stored_b = tokio::task::spawn_blocking(move || crate::images::store_cover(&other, &images))
        .await
        .unwrap()
        .unwrap();
    let on_b = book_on(&b).await;
    b.engine
        .storage()
        .set_cover(on_b, &stored_b, None)
        .await
        .unwrap();
    for (d, id) in [(&a, on_a), (&b, on_b)] {
        sqlx::query("INSERT INTO cover_backfill (book_id, kind) VALUES (?, 'file')")
            .bind(id)
            .execute(d.engine.storage().pool())
            .await
            .unwrap();
    }

    sync(&a, &server).await;
    sync(&a, &server).await;
    assert!(shown_cover(&a).await.is_some(), "the held cover is named");
    sync(&b, &server).await;
    sync(&b, &server).await;
    sync(&a, &server).await;
    assert_eq!(shown(&b).await, Some(held.clone()));
    assert_eq!(
        shown(&a).await,
        Some(held),
        "b's older cover replaced nothing"
    );
    assert_eq!(shown_cover(&a).await, shown_cover(&b).await);
}

#[tokio::test]
async fn covers_move_whatever_the_file_home() {
    let server = TestServer::default();
    server.offer_files(true);
    let a = device(FileHome::Bookmole).await;
    let b = device(FileHome::Calibre).await;
    let code = a
        .engine
        .create_sync_library_via(origin(), "Study", &server)
        .await
        .unwrap();
    b.engine
        .join_sync_library_via(origin(), code.as_str(), "Reading chair", &server)
        .await
        .unwrap();
    a.engine
        .storage()
        .upsert_book(
            &Book {
                title: Some("Middlemarch".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    let cover = png(6);
    set_cover(&b, &cover).await;
    sync(&b, &server).await;
    let got = sync(&a, &server).await;
    assert!(got.files.is_some() && got.covers.unwrap().fetched);
    assert_eq!(shown(&a).await, Some(cover));
}

#[tokio::test]
async fn a_cover_of_this_devices_own_is_kept_when_another_lets_go_of_a_cover_it_never_showed() {
    let (server, a, b) = pair().await;
    // `b` shows a cover downloaded from the book's URL, and the reader's cover never arrives.
    let images = b.engine.images_dir().to_path_buf();
    let own = tokio::task::spawn_blocking(move || {
        crate::images::store_cover_from(&png(7), &images, crate::images::CoverOrigin::Url)
    })
    .await
    .unwrap()
    .unwrap();
    b.engine
        .storage()
        .set_cover(book_on(&b).await, &own, None)
        .await
        .unwrap();
    server.allowance(Some(10));
    set_cover(&a, &png(1)).await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert!(shown_cover(&b).await.is_some());
    assert_eq!(
        shown(&b).await,
        Some(png(7)),
        "kept until the cover arrives"
    );

    let images = a.engine.images_dir().to_path_buf();
    let downloaded = tokio::task::spawn_blocking(move || {
        crate::images::store_cover_from(&png(3), &images, crate::images::CoverOrigin::Url)
    })
    .await
    .unwrap()
    .unwrap();
    a.engine
        .storage()
        .set_cover_as(book_on(&a).await, &downloaded, None, CoverRef::Provider)
        .await
        .unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert_eq!(shown_cover(&b).await, None);
    assert_eq!(
        shown(&b).await,
        Some(png(7)),
        "a cover sync never carried stays"
    );
}

#[tokio::test]
async fn folding_two_books_keeps_the_cover_sync_carries() {
    let d = device(FileHome::Calibre).await;
    let s = d.engine.storage();
    let mut ids = Vec::new();
    for title in ["Middlemarch", "Middlemarch, a study"] {
        let book = Book {
            title: Some(title.into()),
            ..Default::default()
        };
        ids.push(s.upsert_book(&book, None).await.unwrap());
    }
    let src = d.root.join("chosen.png");
    std::fs::write(&src, png(1)).unwrap();
    d.engine.set_book_cover(ids[1], &src).await.unwrap();
    let named = s.shown_cover_of(ids[1]).await.unwrap();
    assert!(named.is_some());

    let report = s.merge_books(ids[1], ids[0]).await.unwrap();
    assert_eq!(s.shown_cover_of(report.remains).await.unwrap(), named);
}

/// Another build's device naming `bytes` as Middlemarch's cover on `a`, with no check of what
/// they are, and the server holding them.
async fn planted(server: &TestServer, a: &Device, bytes: &[u8]) {
    use fongo_sync_client::protocol::FileRef;
    let file = FileRef::of(bytes);
    sqlx::query("UPDATE books SET reader_cover = ? WHERE id = ?")
        .bind(file.encode())
        .bind(book_on(a).await)
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    sync(a, server).await;
    let super::identity::Stored::Found(identity) = a.engine.identities().read().await.unwrap()
    else {
        panic!("a syncs");
    };
    let mut conn = a.engine.storage().pool().acquire().await.unwrap();
    // `a`'s own store holds no such file and set it aside; the other build's sends it now.
    sqlx::query("UPDATE fongo_client_uploads SET retry_at = 0, refusal = NULL")
        .execute(&mut *conn)
        .await
        .unwrap();
    let sent = fongo_sync_client::upload(
        &mut conn,
        &super::replica().unwrap(),
        server,
        &identity.credentials,
        &Unchecked(bytes.to_vec()),
        super::session::now,
        4,
    )
    .await
    .unwrap();
    assert_eq!(sent.done, 1, "{sent:?}");
}

/// A store of one file, as a build that checked nothing would hold it.
struct Unchecked(Vec<u8>);

struct UncheckedReader(std::io::Cursor<Vec<u8>>);

impl fongo_sync_client::FileReader for UncheckedReader {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, fongo_sync_client::StoreError> {
        Ok(std::io::Read::read(&mut self.0, buf).unwrap())
    }
}

impl fongo_sync_client::FileStore for Unchecked {
    type Reader = UncheckedReader;
    type Partial = super::file_store::Partial;

    async fn open(
        &self,
        file: &fongo_sync_client::protocol::FileRef,
    ) -> Result<Option<UncheckedReader>, fongo_sync_client::StoreError> {
        let mine = fongo_sync_client::protocol::FileRef::of(&self.0);
        Ok((mine == *file).then(|| UncheckedReader(std::io::Cursor::new(self.0.clone()))))
    }

    async fn partial(
        &self,
        _: &fongo_sync_client::protocol::FileRef,
        _: &fongo_sync_client::PartialToken,
    ) -> Result<super::file_store::Partial, fongo_sync_client::StoreError> {
        Err(fongo_sync_client::StoreError::new("sends only"))
    }

    async fn accept(
        &self,
        _: &fongo_sync_client::protocol::FileRef,
        _: &fongo_sync_client::PartialToken,
    ) -> Result<(), fongo_sync_client::StoreError> {
        Err(fongo_sync_client::StoreError::new("sends only"))
    }

    async fn discard(
        &self,
        _: &fongo_sync_client::protocol::FileRef,
        _: &fongo_sync_client::PartialToken,
    ) -> Result<(), fongo_sync_client::StoreError> {
        Ok(())
    }
}

/// A one-pixel PNG whose header claims `width` by `height`.
fn png_claiming(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(1, 1)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    let mut bytes = out.into_inner();
    let ihdr = 8 + 4;
    bytes[ihdr + 4..ihdr + 8].copy_from_slice(&width.to_be_bytes());
    bytes[ihdr + 8..ihdr + 12].copy_from_slice(&height.to_be_bytes());
    let crc = crc32(&bytes[ihdr..ihdr + 4 + 13]);
    bytes[ihdr + 4 + 13..ihdr + 4 + 17].copy_from_slice(&crc.to_be_bytes());
    bytes
}

/// What a device that refused a cover reports and keeps: nothing shown, nothing in the covers
/// folder, nothing left to wait for.
async fn refused_on(b: &Device, got: &SyncOutcome) {
    let covers = got.covers.clone().unwrap();
    assert!(covers.declined, "{covers:?}");
    assert!(!covers.waiting && !covers.fetched, "{covers:?}");
    assert_eq!(shown(b).await, None);
    assert_eq!(
        files_under(b.engine.images_dir()),
        Vec::<String>::new(),
        "nothing of it is kept"
    );
}

#[tokio::test]
async fn a_cover_larger_than_a_cover_may_be_is_never_downloaded() {
    let (server, a, b) = pair().await;
    planted(&server, &a, &vec![7u8; crate::images::COVER_LIMIT + 1]).await;

    let before = server.count("chunk down");
    let got = sync(&b, &server).await;
    assert_eq!(server.count("chunk down"), before, "not a byte was fetched");
    refused_on(&b, &got).await;
    let again = sync(&b, &server).await;
    assert_eq!(server.count("chunk down"), before);
    assert!(!again.covers.unwrap().declined, "said once");
}

#[tokio::test]
async fn bytes_that_are_not_a_cover_are_thrown_away_reported_and_not_fetched_again() {
    for bytes in [b"not a picture at all".to_vec(), png_claiming(5_000, 5_000)] {
        let (server, a, b) = pair().await;
        planted(&server, &a, &bytes).await;

        let got = sync(&b, &server).await;
        refused_on(&b, &got).await;
        let fetched = server.count("chunk down");
        assert!(fetched > 0, "these were looked at");
        let again = sync(&b, &server).await;
        assert_eq!(server.count("chunk down"), fetched, "and not fetched again");
        assert!(!again.covers.unwrap().declined, "said once");
        assert_eq!(refusals(&b).await, 1);

        sqlx::query("UPDATE books SET reader_cover = NULL")
            .execute(a.engine.storage().pool())
            .await
            .unwrap();
        sync(&a, &server).await;
        sync(&b, &server).await;
        assert_eq!(refusals(&b).await, 0, "no book names it any more");
    }
}

async fn refusals(d: &Device) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM declined_covers")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_cover_another_device_would_refuse_is_not_sent() {
    let (server, a, _b) = pair().await;
    let src = a.root.join("huge.png");
    std::fs::write(&src, png_claiming(5_000, 5_000)).unwrap();
    let refused = a
        .engine
        .set_book_cover(book_on(&a).await, &src)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("pixels"), "{refused}");
    assert_eq!(shown_cover(&a).await, None);
    sync(&a, &server).await;
    assert_eq!(server.files(), 0);
}

/// Middlemarch's cover taken from its book file on `d`, as an import fills an empty cover.
async fn file_cover_on(d: &Device, bytes: &[u8]) {
    let images = d.engine.images_dir().to_path_buf();
    let held = bytes.to_vec();
    let cover = tokio::task::spawn_blocking(move || crate::images::store_cover(&held, &images))
        .await
        .unwrap()
        .unwrap();
    let reference = crate::images::reference(bytes).unwrap();
    d.engine
        .storage()
        .set_cover_as(
            book_on(d).await,
            &cover,
            Some(crate::storage::Source::Epub),
            CoverRef::File(&reference),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_cover_a_reader_chose_elsewhere_wins_over_one_an_import_fills_here() {
    let (server, a, b) = pair().await;
    let chosen = png(1);
    set_cover(&a, &chosen).await;
    sync(&a, &server).await;
    // `b` has not synced since: its import fills what it sees as an empty cover.
    let from_file = png(8);
    file_cover_on(&b, &from_file).await;
    sync(&b, &server).await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert_eq!(shown(&a).await, Some(chosen.clone()));
    assert_eq!(shown(&b).await, Some(chosen));

    // Letting go of the reader's cover shows the file's, on both.
    a.engine.clear_book_cover(book_on(&a).await).await.unwrap();
    assert_eq!(shown(&a).await, Some(from_file.clone()));
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert_eq!(shown(&b).await, Some(from_file));
}

/// A device whose cover downloads reach a local server serving `bytes`, and the URL that serves
/// them.
async fn serving(d: &mut Device, bytes: Vec<u8>) -> (wiremock::MockServer, String) {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let origin = MockServer::start().await;
    Mock::given(path("/cover.png"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(&origin)
        .await;
    d.engine.covers = crate::images::CoverClient::loopback();
    let url = format!(
        "http://covers.example.test:{}/cover.png",
        origin.address().port()
    );
    (origin, url)
}

#[tokio::test]
async fn adding_a_book_again_by_isbn_keeps_its_cover_and_only_fetch_cover_replaces_it() {
    let mut d = device(FileHome::Calibre).await;
    let (_origin, url) = serving(&mut d, png(9)).await;
    let book = Book {
        title: Some("Middlemarch".into()),
        isbn_13: Some("9780141439549".into()),
        cover_url: Some(url.clone()),
        ..Default::default()
    };
    d.engine.storage().upsert_book(&book, None).await.unwrap();
    let chosen = png(1);
    set_cover(&d, &chosen).await;

    // What adding by ISBN and adding a search result do: download the cover, then save.
    let mut found = book.clone();
    let downloaded = d.engine.download_cover(&mut found).await.unwrap();
    assert_eq!(downloaded, None, "the reader's cover is kept");
    d.engine
        .save_search_result_unrecorded(&found, &[])
        .await
        .unwrap();
    assert_eq!(shown(&d).await, Some(chosen));
    assert!(shown_cover(&d).await.is_some());

    d.engine.fetch_cover(book_on(&d).await).await.unwrap();
    assert_eq!(
        shown(&d).await,
        Some(png(9)),
        "asked for, the URL's cover replaces it"
    );
    assert_eq!(shown_cover(&d).await, None);
}

#[tokio::test]
async fn enrichment_never_fetches_a_cover_over_one_sync_carries_that_has_not_arrived() {
    let mut d = device(FileHome::Calibre).await;
    let (origin, url) = serving(&mut d, png(9)).await;
    *d.engine.providers.write().unwrap() = std::sync::Arc::new(Vec::new());
    let book = Book {
        title: Some("Middlemarch".into()),
        isbn_13: Some("9780141439549".into()),
        cover_url: Some(url),
        ..Default::default()
    };
    let id = d.engine.storage().upsert_book(&book, None).await.unwrap();
    name_unarrived(&d, id).await;

    d.engine.enrich_book_from_providers(id).await.unwrap();
    assert_eq!(shown(&d).await, None);
    assert!(origin.received_requests().await.unwrap().is_empty());
}

/// Names, as Middlemarch's reader's cover, bytes this device does not hold.
async fn name_unarrived(d: &Device, id: i64) {
    let elsewhere = crate::images::reference(&png(2)).unwrap();
    sqlx::query("UPDATE books SET reader_cover = ? WHERE id = ?")
        .bind(elsewhere)
        .bind(id)
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
}

/// An EPUB of Middlemarch, with its ISBN and `cover` as its cover image.
fn epub_with_cover(dir: &Path, cover: &[u8]) -> PathBuf {
    use std::io::Write;
    let container = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = r#"<?xml version="1.0" encoding="UTF-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">urn:isbn:9780141439549</dc:identifier><dc:title>Middlemarch</dc:title><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="img" href="c.png" media-type="image/png" properties="cover-image"/></manifest><spine><itemref idref="ch1"/></spine></package>"#;
    let path = dir.join("Middlemarch.epub");
    let mut w = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (entry, bytes) in [
        ("mimetype", &b"application/epub+zip"[..]),
        ("META-INF/container.xml", container.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/ch1.xhtml", b"<html/>"),
        ("OEBPS/c.png", cover),
    ] {
        w.start_file(entry, opts).unwrap();
        w.write_all(bytes).unwrap();
    }
    w.finish().unwrap();
    path
}

#[tokio::test]
async fn an_epub_import_never_fills_a_cover_over_one_sync_carries_that_has_not_arrived() {
    let d = device(FileHome::Calibre).await;
    *d.engine.providers.write().unwrap() = std::sync::Arc::new(Vec::new());
    let book = Book {
        title: Some("Middlemarch".into()),
        isbn_13: Some("9780141439549".into()),
        ..Default::default()
    };
    let id = d.engine.storage().upsert_book(&book, None).await.unwrap();
    name_unarrived(&d, id).await;
    let before = shown_cover(&d).await;

    let epub = epub_with_cover(&d.root, &png(8));
    let imported = d.engine.import_epub(&epub).await.unwrap();
    assert_eq!(imported.id, Some(id), "the same book");
    assert_eq!(shown(&d).await, None);
    assert_eq!(shown_cover(&d).await, before);
    let file_cover: Option<Vec<u8>> = sqlx::query_scalar("SELECT file_cover FROM books")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(file_cover, None);

    // Where nothing is named, the same import fills the cover and names it as the file's.
    sqlx::query("UPDATE books SET reader_cover = NULL")
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
    d.engine.import_epub(&epub).await.unwrap();
    assert_eq!(shown(&d).await, Some(png(8)));
    let (reader, file): (Option<Vec<u8>>, Option<Vec<u8>>) =
        sqlx::query_as("SELECT reader_cover, file_cover FROM books")
            .fetch_one(d.engine.storage().pool())
            .await
            .unwrap();
    assert_eq!(reader, None, "an import never writes the reader's cover");
    assert_eq!(file, crate::images::reference(&png(8)));
}

#[tokio::test]
async fn a_cover_is_set_only_from_a_regular_file() {
    let d = device(FileHome::Calibre).await;
    d.engine
        .storage()
        .upsert_book(
            &Book {
                title: Some("Middlemarch".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let fifo = d.root.join("cover.fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let set = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        d.engine.set_book_cover(book_on(&d).await, &fifo),
    )
    .await;
    let Ok(set) = set else {
        // Lets the read that waits on the pipe end, so that the test fails rather than hangs.
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::File::options()
            .write(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(&fifo)
            .ok();
        panic!("a read waited on the pipe");
    };
    let refused = set.unwrap_err();
    assert!(refused.to_string().contains("not one"), "{refused}");
}

#[test]
fn a_still_partial_no_process_holds_is_swept_and_one_being_written_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let incoming = dir.path().join(".incoming");
    std::fs::create_dir_all(&incoming).unwrap();
    let old = std::time::SystemTime::now()
        - crate::book_store::FETCH_STRAY_AFTER
        - std::time::Duration::from_secs(60);
    let age = |p: &Path| {
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(old)
            .unwrap();
    };
    let stray = incoming.join(format!("{}.{}.part", "0f".repeat(32), "00".repeat(16)));
    let held = incoming.join(format!("{}.{}.part", "0e".repeat(32), "00".repeat(16)));
    let fresh = incoming.join(format!("{}.{}.part", "0d".repeat(32), "00".repeat(16)));
    for p in [&stray, &held, &fresh] {
        std::fs::write(p, b"half").unwrap();
    }
    age(&stray);
    age(&held);
    let _writing = crate::store_fs::hold(std::fs::File::options().write(true).open(&held).unwrap());
    super::cover_store::sweep_partials(dir.path());
    assert!(!stray.exists());
    assert!(held.exists() && fresh.exists());
}

#[tokio::test]
async fn a_device_with_no_cover_work_and_no_book_store_makes_no_transfer_run() {
    let (server, a, b) = pair().await;
    let runs = || server.count("capabilities");
    let before = runs();
    sync(&b, &server).await;
    let idle = runs() - before;

    set_cover(&a, &png(1)).await;
    sync(&a, &server).await;
    let before = runs();
    sync(&b, &server).await;
    assert!(runs() - before > idle, "a cover to fetch makes runs");
    let before = runs();
    sync(&b, &server).await;
    assert_eq!(runs() - before, idle, "nothing left to move makes none");
}

/// Makes the file of `bytes` in `d`'s covers folder look written long before a sweep's margin,
/// by its time and in this process's own record of what it wrote, which every library in the
/// process shares by file name: only a test that alone uses these bytes may rely on this.
async fn long_ago(d: &Device, bytes: &[u8]) -> PathBuf {
    let path = d.engine.images_dir().join(format!("{}.png", sha(bytes)));
    let old = std::time::SystemTime::now() - 2 * super::COVER_SETTLE;
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    crate::images::forget_written(&path);
    path
}

#[tokio::test]
async fn a_file_cover_hidden_by_the_readers_is_kept_sent_and_shown_once_that_goes() {
    let (server, a, b) = pair().await;
    let from_file = png(31);
    file_cover_on(&a, &from_file).await;
    let path = long_ago(&a, &from_file).await;
    set_cover(&a, &png(32)).await;
    sync(&a, &server).await;
    assert!(path.is_file(), "a cover a book names is never swept");

    a.engine.clear_book_cover(book_on(&a).await).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert_eq!(shown(&a).await, Some(from_file.clone()));
    assert_eq!(shown(&b).await, Some(from_file));
}

#[tokio::test]
async fn a_cover_named_here_whose_file_was_lost_is_fetched_again() {
    let (server, a, _b) = pair().await;
    let from_file = png(33);
    file_cover_on(&a, &from_file).await;
    sync(&a, &server).await;
    set_cover(&a, &png(34)).await;
    sync(&a, &server).await;
    let path = long_ago(&a, &from_file).await;
    sync(&a, &server).await;
    assert!(
        path.is_file(),
        "a cover a book names, shown or not, is never swept"
    );
    std::fs::remove_file(&path).unwrap();

    a.engine.clear_book_cover(book_on(&a).await).await.unwrap();
    let before = a.engine.sync_arrivals();
    let got = sync(&a, &server).await;
    assert!(!got.received, "{got:?}");
    assert!(got.covers.unwrap().fetched);
    assert_eq!(shown(&a).await, Some(from_file));
    assert_ne!(
        a.engine.sync_arrivals().mark,
        before.mark,
        "a cover that arrived moves the mark, with no row arriving"
    );
}

/// A book of `title` on `d` with a cover from its file and one the reader chose.
async fn book_with_covers(
    d: &Device,
    title: &str,
    from_file: Option<&[u8]>,
    chosen: Option<&[u8]>,
) -> i64 {
    let id = d
        .engine
        .storage()
        .upsert_book(
            &Book {
                title: Some(title.into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    if let Some(bytes) = from_file {
        let images = d.engine.images_dir().to_path_buf();
        let held = bytes.to_vec();
        let cover = tokio::task::spawn_blocking(move || crate::images::store_cover(&held, &images))
            .await
            .unwrap()
            .unwrap();
        let reference = crate::images::reference(bytes).unwrap();
        d.engine
            .storage()
            .set_cover_as(id, &cover, None, CoverRef::File(&reference))
            .await
            .unwrap();
    }
    if let Some(bytes) = chosen {
        let src = d.root.join(format!("{title}.png"));
        std::fs::write(&src, bytes).unwrap();
        d.engine.set_book_cover(id, &src).await.unwrap();
    }
    id
}

async fn references(d: &Device, title: &str) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    sqlx::query_as("SELECT reader_cover, file_cover FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_fold_made_elsewhere_keeps_the_kept_books_covers_and_fills_its_gaps() {
    let (server, a, b) = pair().await;
    let reference = |bytes: &[u8]| crate::images::reference(bytes);
    // Each book of the first fold has both covers; the kept book of the second has only its
    // file's, and takes the reader's from the other.
    let kept = book_with_covers(&a, "Romola", Some(&png(10)), Some(&png(11))).await;
    let folded = book_with_covers(&a, "Romola, a romance", Some(&png(12)), Some(&png(13))).await;
    let gap = book_with_covers(&a, "Felix Holt", Some(&png(20)), None).await;
    let filler = book_with_covers(
        &a,
        "Felix Holt, the radical",
        Some(&png(22)),
        Some(&png(23)),
    )
    .await;
    sync(&a, &server).await;
    sync(&b, &server).await;

    a.engine.merge_books(folded, kept).await.unwrap();
    a.engine.merge_books(filler, gap).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    sync(&a, &server).await;

    for d in [&a, &b] {
        let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM books ORDER BY title")
            .fetch_all(d.engine.storage().pool())
            .await
            .unwrap();
        assert!(!titles.iter().any(|t| t.contains(", ")), "{titles:?}");
        assert_eq!(
            references(d, "Romola").await,
            (reference(&png(11)), reference(&png(10)))
        );
        assert_eq!(
            references(d, "Felix Holt").await,
            (reference(&png(23)), reference(&png(20)))
        );
    }
    let shows = async |d: &Device, title: &str| -> Vec<u8> {
        let path: String = sqlx::query_scalar("SELECT cover_path FROM books WHERE title = ?")
            .bind(title)
            .fetch_one(d.engine.storage().pool())
            .await
            .unwrap();
        std::fs::read(path).unwrap()
    };
    assert_eq!(shows(&b, "Romola").await, png(11));
    assert_eq!(shows(&b, "Felix Holt").await, png(23));
}

#[tokio::test]
async fn a_cover_still_to_be_sent_is_never_swept() {
    let (server, a, _b) = pair().await;
    server.allowance(Some(10));
    let first = png(35);
    set_cover(&a, &first).await;
    sync(&a, &server).await;
    set_cover(&a, &png(36)).await;
    let path = long_ago(&a, &first).await;
    sync(&a, &server).await;
    assert!(path.is_file(), "the server may still be asked for it");
}
