//! Folding two books that hold the same bytes, between real engines through [`TestServer`]: the
//! record of the book that goes becomes a file of no book, and every file on a disk stays named
//! by a record.

use std::path::Path;

use super::FetchOutcome;
use super::removed_for_good_tests::{Device, device, library, middlemarch, pass, sync};
use super::test_server::TestServer;
use crate::{Book, Presence};

const SHARED: &[u8] = b"Middlemarch, the same bytes under both books";
const ONLY_X: &[u8] = b"Middlemarch, an edition only the first book holds";

/// `(book or none, sha256, has content, dated, held here)` of each record, sorted.
type Shape = Vec<(Option<String>, String, bool, bool, bool)>;

async fn shape(d: &Device) -> Shape {
    let mut rows: Shape = sqlx::query_as(
        "SELECT b.title, f.sha256, f.content IS NOT NULL, f.unreferenced_since IS NOT NULL,
                EXISTS (SELECT 1 FROM store_file_places p WHERE p.file_id = f.id)
           FROM store_files f LEFT JOIN books b ON b.id = f.book_id",
    )
    .fetch_all(d.engine.storage().pool())
    .await
    .unwrap();
    rows.sort();
    rows
}

/// Without whether each device holds each file, which differs between devices.
fn synced(shape: &Shape) -> Vec<(Option<String>, String, bool, bool)> {
    shape
        .iter()
        .map(|(book, sha, content, dated, _)| (book.clone(), sha.clone(), *content, *dated))
        .collect()
}

async fn save(d: &Device, title: &str) -> i64 {
    d.engine
        .save_book(&Book {
            title: Some(title.into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap()
}

async fn add_file(d: &Device, book: i64, name: &str, bytes: &[u8]) {
    let src = d.root.join(name);
    std::fs::write(&src, bytes).unwrap();
    d.engine.add_stored_file(book, &src).await.unwrap();
}

async fn id_of(d: &Device, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// Fetches, on `d`, the record of `bytes` that the book `title` holds.
async fn fetch(d: &Device, server: &TestServer, title: &str, bytes: &[u8]) {
    let sha = sha_hex(bytes);
    let file: i64 = sqlx::query_scalar(
        "SELECT f.id FROM store_files f JOIN books b ON b.id = f.book_id
          WHERE b.title = ? AND f.sha256 = ?",
    )
    .bind(title)
    .bind(sha)
    .fetch_one(d.engine.storage().pool())
    .await
    .unwrap();
    let fetched = d
        .engine
        .fetch_stored_file_via(file, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert!(matches!(fetched, FetchOutcome::Here(_)), "{fetched:?}");
}

fn sha_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every file under the store's folder is named by a record's place.
async fn every_file_named(d: &Device, label: &str) {
    let places: Vec<String> = sqlx::query_scalar("SELECT rel_path FROM store_file_places")
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap();
    let mut places = places;
    places.sort();
    assert_eq!(files_under(&d.root.join("books")), places, "{label}");
}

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
                    out.push(rel.replace('\\', "/"));
                }
            }
        }
    }
    out.sort();
    out
}

/// Two books holding the same bytes, the first also another file, on the first of `devices`, and
/// synced to the rest; the titles of the book that remains of a fold and the one that goes.
async fn twins(server: &TestServer, devices: &[Device]) -> (String, String) {
    let a = &devices[0];
    let x = a
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let y = save(a, "Middlemarch, a study").await;
    add_file(a, x, "x.epub", SHARED).await;
    add_file(a, x, "x2.epub", ONLY_X).await;
    add_file(a, y, "y.epub", SHARED).await;
    for d in devices {
        sync(d, server).await;
    }
    let mut conn = a.engine.storage().pool().acquire().await.unwrap();
    let (stays, _) = crate::storage::survivor(&mut conn, "books", y, x)
        .await
        .unwrap();
    let title = |id: i64| {
        if id == x {
            "Middlemarch".to_string()
        } else {
            "Middlemarch, a study".to_string()
        }
    };
    (title(stays), title(if stays == x { y } else { x }))
}

/// The record of the bytes the book that goes holds is a file of no book, dated, naming no
/// file sync carries; the book that remains, under the details it was folded into, holds both
/// files; nothing is deleted.
fn folded_shape(kept_title: &str) -> Vec<(Option<String>, String, bool, bool)> {
    let shared = sha_hex(SHARED);
    let only_x = sha_hex(ONLY_X);
    let mut want = vec![
        (None, shared.clone(), false, true),
        (Some(kept_title.to_string()), shared, true, false),
        (Some(kept_title.to_string()), only_x, true, false),
    ];
    want.sort();
    want
}

#[tokio::test]
async fn a_fold_of_books_holding_the_same_bytes_keeps_every_file_recorded_on_three_devices() {
    let (server, devices) = library(3).await;
    let (a, b, c) = (&devices[0], &devices[1], &devices[2]);
    let (stays, goes) = twins(&server, &devices).await;
    // Each of the others holds one of the two records of the same bytes.
    fetch(b, &server, &stays, SHARED).await;
    fetch(c, &server, &goes, SHARED).await;

    let x = id_of(a, "Middlemarch").await;
    let y = id_of(a, "Middlemarch, a study").await;
    a.engine.merge_books(x, y).await.unwrap();
    let kept = "Middlemarch, a study";
    assert_eq!(synced(&shape(a).await), folded_shape(kept));
    assert!(shape(a).await.iter().all(|r| r.4), "{:?}", shape(a).await);
    every_file_named(a, "a").await;

    sync(a, &server).await;
    server.repeat_last(2);
    for d in [c, b, a, c, b] {
        sync(d, &server).await;
    }
    for (d, label) in [(a, "a"), (b, "b"), (c, "c")] {
        assert_eq!(synced(&shape(d).await), folded_shape(kept), "{label}");
        every_file_named(d, label).await;
        let book = id_of(d, kept).await;
        let held: Vec<Presence> = d
            .engine
            .stored_files(book)
            .await
            .unwrap()
            .into_iter()
            .filter(|f| f.sha256 == sha_hex(SHARED))
            .map(|f| f.presence)
            .collect();
        assert_eq!(
            held,
            [Presence::Present],
            "{label}: the book's record of the bytes this device holds is here"
        );
    }

    let log = server.log_len();
    for d in [a, b, c] {
        sync(d, &server).await;
    }
    assert_eq!(server.log_len(), log, "a later sync sent something");
    let replica = super::replica().unwrap();
    for d in [a, b, c] {
        let mut conn = d.engine.storage().pool().acquire().await.unwrap();
        assert_eq!(replica.collect(&mut conn).await.unwrap(), 0);
    }
}

/// The record that remains takes the place of the one that goes where it has none here.
#[tokio::test]
async fn folding_where_only_the_book_that_goes_has_its_file_here_keeps_it_the_books() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let (_, goes) = twins(&server, &devices).await;
    fetch(b, &server, &goes, SHARED).await;
    let x = id_of(b, "Middlemarch").await;
    let y = id_of(b, "Middlemarch, a study").await;
    b.engine.merge_books(y, x).await.unwrap();
    let kept = "Middlemarch";
    let shared = sha_hex(SHARED);
    let rows = shape(b).await;
    assert_eq!(synced(&rows), folded_shape(kept));
    assert!(
        rows.contains(&(Some(kept.into()), shared.clone(), true, false, true)),
        "{rows:?}"
    );
    assert!(
        rows.contains(&(None, shared, false, true, false)),
        "{rows:?}"
    );
    every_file_named(b, "b").await;
    for d in [b, a, b] {
        sync(d, &server).await;
    }
    assert_eq!(synced(&shape(a).await), folded_shape(kept));
    every_file_named(a, "a").await;
}

/// An ask here for the record of the book that goes becomes the ask of the record that remains,
/// where that one has none, so a download under way is placed as the book's.
#[tokio::test]
async fn an_ask_for_the_file_of_the_book_that_goes_is_the_book_kepts() {
    let (server, devices) = library(2).await;
    let b = &devices[1];
    let (_, goes) = twins(&server, &devices).await;
    let asked: i64 = sqlx::query_scalar(
        "SELECT f.id FROM store_files f JOIN books b ON b.id = f.book_id
          WHERE b.title = ? AND f.sha256 = ?",
    )
    .bind(&goes)
    .bind(sha_hex(SHARED))
    .fetch_one(b.engine.storage().pool())
    .await
    .unwrap();
    b.engine.storage().ask_store_file(asked).await.unwrap();
    let x = id_of(b, "Middlemarch").await;
    let y = id_of(b, "Middlemarch, a study").await;
    b.engine.merge_books(y, x).await.unwrap();
    let asks: Vec<(Option<String>, String)> = sqlx::query_as(
        "SELECT b.title, f.sha256 FROM store_file_asks a JOIN store_files f ON f.id = a.file_id
           LEFT JOIN books b ON b.id = f.book_id",
    )
    .fetch_all(b.engine.storage().pool())
    .await
    .unwrap();
    assert_eq!(asks, [(Some("Middlemarch".to_string()), sha_hex(SHARED))]);
}

/// One fold made on two devices, either way round and delivered in either order, leaves one
/// file of no book.
#[tokio::test]
async fn one_fold_of_books_holding_the_same_bytes_made_on_two_devices_meets_in_one_shape() {
    for a_first in [true, false] {
        let (server, devices) = library(2).await;
        let (a, b) = (&devices[0], &devices[1]);
        twins(&server, &devices).await;
        fetch(b, &server, "Middlemarch", SHARED).await;
        fetch(b, &server, "Middlemarch, a study", SHARED).await;
        let (xa, ya) = (
            id_of(a, "Middlemarch").await,
            id_of(a, "Middlemarch, a study").await,
        );
        let (xb, yb) = (
            id_of(b, "Middlemarch").await,
            id_of(b, "Middlemarch, a study").await,
        );
        a.engine.merge_books(xa, ya).await.unwrap();
        b.engine.merge_books(xb, yb).await.unwrap();
        let order = if a_first { [a, b, a, b] } else { [b, a, b, a] };
        for d in order {
            sync(d, &server).await;
        }
        let kept = "Middlemarch, a study";
        for (d, label) in [(a, "a"), (b, "b")] {
            assert_eq!(
                synced(&shape(d).await),
                folded_shape(kept),
                "{label}, a_first={a_first}"
            );
            every_file_named(d, label).await;
        }
    }
}

/// A book removed for good on one device while another folds it with a book holding the same
/// bytes, the removed book the newer, so its row is the one the fold gives up: the book kept
/// keeps its record of them on both, delivered twice. With the removed book the older, its row
/// is kept, and nothing synced ties its record to it once the removal gave the record up.
#[tokio::test]
async fn a_book_removed_for_good_while_folded_elsewhere_leaves_the_book_kept_its_record() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let x = a
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let y = save(a, "Middlemarch, a study").await;
    add_file(a, x, "x.epub", SHARED).await;
    add_file(a, y, "y.epub", SHARED).await;
    let storage = a.engine.storage();
    storage
        .set_book_created_at(y, 20_000 * 86_400)
        .await
        .unwrap();
    storage
        .set_book_created_at(x, 20_000 * 86_400 + 1)
        .await
        .unwrap();
    for d in [a, b] {
        sync(d, &server).await;
    }
    a.engine.remove_book(x).await.unwrap();
    sync(a, &server).await;
    let (xb, yb) = (
        id_of(b, "Middlemarch").await,
        id_of(b, "Middlemarch, a study").await,
    );
    b.engine.merge_books(xb, yb).await.unwrap();
    pass(a, 31);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    sync(b, &server).await;
    server.repeat_last(1);
    for d in [a, b, a] {
        sync(d, &server).await;
    }
    let shared = sha_hex(SHARED);
    let mut want = vec![
        (None, shared.clone(), false, true),
        (
            Some("Middlemarch, a study".to_string()),
            shared,
            true,
            false,
        ),
    ];
    want.sort();
    for (d, label) in [(a, "a"), (b, "b")] {
        assert_eq!(synced(&shape(d).await), want, "{label}");
        every_file_named(d, label).await;
    }
}

/// In a library that does not sync, too.
#[tokio::test]
async fn a_fold_of_books_holding_the_same_bytes_in_a_library_that_does_not_sync() {
    let d = device().await;
    let x = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let y = save(&d, "Middlemarch, a study").await;
    add_file(&d, x, "x.epub", SHARED).await;
    add_file(&d, x, "x2.epub", ONLY_X).await;
    add_file(&d, y, "y.epub", SHARED).await;
    d.engine.merge_books(x, y).await.unwrap();
    assert_eq!(
        synced(&shape(&d).await),
        folded_shape("Middlemarch, a study")
    );
    assert!(shape(&d).await.iter().all(|r| r.4));
    every_file_named(&d, "d").await;
}

/// Romola, holding the same bytes, synced to every device before [`twins`], so that its record
/// of them is the oldest on each; what [`twins`] answers.
async fn romola_then_twins(server: &TestServer, devices: &[Device]) -> (String, String) {
    let a = &devices[0];
    let romola = save(a, "Romola").await;
    add_file(a, romola, "romola.epub", SHARED).await;
    for d in devices {
        sync(d, server).await;
    }
    twins(server, devices).await
}

/// Whether each record of the shared bytes the book `title` holds is here.
async fn held(d: &Device, title: &str) -> Vec<Presence> {
    d.engine
        .stored_files(id_of(d, title).await)
        .await
        .unwrap()
        .into_iter()
        .filter(|f| f.sha256 == sha_hex(SHARED))
        .map(|f| f.presence)
        .collect()
}

/// Folds, on `d`, the book titled `goes` into the one titled `stays`.
async fn fold(d: &Device, goes: &str, stays: &str) {
    let (goes, stays) = (id_of(d, goes).await, id_of(d, stays).await);
    d.engine.merge_books(goes, stays).await.unwrap();
}

/// A device holding only the record of the book that goes gives its place, once the fold
/// arrives, to the record of the book kept, never to another book's record of the same bytes.
#[tokio::test]
async fn a_fold_made_elsewhere_gives_the_place_to_the_book_kept_not_another_holding_the_bytes() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let (stays, goes) = romola_then_twins(&server, &devices).await;
    fetch(b, &server, &goes, SHARED).await;
    fold(a, &goes, &stays).await;
    sync(a, &server).await;
    sync(b, &server).await;
    assert_eq!(held(b, &stays).await, [Presence::Present]);
    assert_eq!(held(b, "Romola").await, [Presence::NotHere]);
    every_file_named(b, "b").await;
}

/// An ask on a device for the record of the book that goes becomes, once the fold arrives, the
/// ask of the book kept's record, as a fold made there does, so that file is the one fetched.
#[tokio::test]
async fn an_ask_for_the_record_of_the_book_that_goes_follows_a_fold_made_elsewhere() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let (stays, goes) = romola_then_twins(&server, &devices).await;
    let asked: i64 = sqlx::query_scalar(
        "SELECT f.id FROM store_files f JOIN books b ON b.id = f.book_id
          WHERE b.title = ? AND f.sha256 = ?",
    )
    .bind(&goes)
    .bind(sha_hex(SHARED))
    .fetch_one(b.engine.storage().pool())
    .await
    .unwrap();
    b.engine.storage().ask_store_file(asked).await.unwrap();
    fold(a, &goes, &stays).await;
    sync(a, &server).await;
    sync(b, &server).await;
    let asks: Vec<(Option<String>, String)> = sqlx::query_as(
        "SELECT b.title, f.sha256 FROM store_file_asks a JOIN store_files f ON f.id = a.file_id
           LEFT JOIN books b ON b.id = f.book_id",
    )
    .fetch_all(b.engine.storage().pool())
    .await
    .unwrap();
    assert_eq!(asks, [(Some(stays), sha_hex(SHARED))]);
}

/// Silas Marner and Middlemarch holding the same bytes on every device, the second holding
/// Silas Marner's file of them.
async fn silas_and_middlemarch(server: &TestServer, devices: &[Device]) {
    let a = &devices[0];
    let silas = save(a, "Silas Marner").await;
    let other = save(a, "Middlemarch").await;
    add_file(a, silas, "silas.epub", SHARED).await;
    add_file(a, other, "middlemarch.epub", SHARED).await;
    for d in devices {
        sync(d, server).await;
    }
    fetch(&devices[1], server, "Silas Marner", SHARED).await;
}

/// The record of the shared bytes that holds `d`'s file of them, if it is a file of no book.
async fn held_as_no_book(d: &Device) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM store_files f JOIN store_file_places p ON p.file_id = f.id
                         WHERE f.book_id IS NULL AND f.sha256 = ?)",
    )
    .bind(sha_hex(SHARED))
    .fetch_one(d.engine.storage().pool())
    .await
    .unwrap()
}

/// A book removed for good became no other book, so a device receiving the removal keeps the
/// file of its record as a file of no book, as the device that removed it does, and gives it to
/// no other book holding the same bytes.
#[tokio::test]
async fn a_removal_for_good_received_gives_the_removed_books_file_to_no_other_book() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    silas_and_middlemarch(&server, &devices).await;
    a.engine
        .remove_book(id_of(a, "Silas Marner").await)
        .await
        .unwrap();
    pass(a, 31);
    for d in [a, a, b] {
        sync(d, &server).await;
    }
    assert!(held_as_no_book(b).await, "{:?}", shape(b).await);
    assert_eq!(held(b, "Middlemarch").await, [Presence::NotHere]);
    every_file_named(b, "b").await;
}

/// A file of no book the device holds stays as it is through a later apply that does not touch
/// it, though a book's record of the same bytes has no place here.
#[tokio::test]
async fn a_file_of_no_book_an_apply_does_not_touch_keeps_its_place() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    silas_and_middlemarch(&server, &devices).await;
    b.engine
        .remove_book(id_of(b, "Silas Marner").await)
        .await
        .unwrap();
    pass(b, 31);
    for d in [b, b, a, b] {
        sync(d, &server).await;
    }
    assert!(held_as_no_book(b).await, "{:?}", shape(b).await);
    assert_eq!(held(b, "Middlemarch").await, [Presence::NotHere]);

    add_file(a, id_of(a, "Middlemarch").await, "more.epub", ONLY_X).await;
    sync(a, &server).await;
    sync(b, &server).await;
    let arrived: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM store_files WHERE sha256 = ?)")
            .bind(sha_hex(ONLY_X))
            .fetch_one(b.engine.storage().pool())
            .await
            .unwrap();
    assert!(arrived, "the apply touched the files");
    assert!(held_as_no_book(b).await, "{:?}", shape(b).await);
    assert_eq!(held(b, "Middlemarch").await, [Presence::NotHere]);
    every_file_named(b, "b").await;
}
