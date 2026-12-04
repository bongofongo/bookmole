//! A library synced under a kernel that recorded nothing of its collections' shapes, as every
//! kernel before the one that checks the tables at install left it. The first open under this
//! one reconciles each collection that declares identities, once; nothing it finds is sent.

use super::engine_tests::{
    Device, add_book, converge, converge_past_clashes, create, device, join, reopen, rows, sync,
};
use super::test_server::TestServer;
use crate::storage::{NewHighlight, NewNoteMeta};

/// What the kernel records of a collection at install and an earlier kernel did not.
const RECORDED_SINCE: &str =
    "SELECT count(*) FROM fongo_meta WHERE key LIKE 'shape:%' OR key LIKE 'greatest:%'";

/// `d` as a kernel that recorded no shapes left it, opened again: the open installs the registry
/// over it.
async fn from_the_earlier_kernel(d: Device) -> Device {
    let recorded: i64 = sqlx::query_scalar(RECORDED_SINCE)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap();
    assert!(recorded > 0, "this kernel recorded no shapes");
    sqlx::query("DELETE FROM fongo_meta WHERE key LIKE 'shape:%' OR key LIKE 'greatest:%'")
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
    let d = reopen(d).await;
    let again: i64 = sqlx::query_scalar(RECORDED_SINCE)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(again, recorded, "the open did not install over it");
    d
}

async fn book_id(d: &Device, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

async fn page_count(d: &Device, book: i64, pages: i64) {
    sqlx::query("UPDATE books SET page_count = ? WHERE id = ?")
        .bind(pages)
        .bind(book)
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
}

/// A book with an ISBN, a passage marked in it, a word card from it, a note on it with a review
/// rating, a tag, a finished reading and a list: a row of every collection that declares an
/// identity, and of those that hang from them.
async fn fill(d: &Device, title: &str, isbn: &str, passage: &str, word: &str) {
    let storage = d.engine.storage();
    let book = add_book(d, title).await;
    sqlx::query("UPDATE books SET isbn_13 = ? WHERE id = ?")
        .bind(isbn)
        .bind(book)
        .execute(storage.pool())
        .await
        .unwrap();
    let highlight = storage
        .insert_highlight(
            book,
            &NewHighlight {
                text: passage.into(),
                chapter: Some("Prelude".into()),
                page: Some(1),
                pos0: None,
                pos1: None,
                ko_datetime: None,
                ko_datetime_updated: None,
                color: None,
                note: None,
                source: "koreader".into(),
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        storage
            .insert_flashcard(book, Some(highlight), word, Some(passage))
            .await
            .unwrap()
    );
    let reading = storage.open_reading(book, None, "manual").await.unwrap();
    let note = storage
        .insert_note(
            NewNoteMeta {
                book_id: Some(book),
                reading_id: Some(reading),
                highlight_id: Some(highlight),
                page: None,
                location: None,
                file_path: &format!("{title}/review.md"),
                title,
                kind: "review",
            },
            &format!("{title}, read again."),
            &[],
        )
        .await
        .unwrap();
    let scale = storage
        .rating_scale_by_name("default")
        .await
        .unwrap()
        .unwrap();
    storage.set_review_rating(note, &scale, 4.0).await.unwrap();
    sqlx::query("INSERT INTO book_tags (book_id, tag, source) VALUES (?, 'to-read', 'goodreads')")
        .bind(book)
        .execute(storage.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO readings (book_id, started_at, finished_at, status, source, created_at,
                               last_modified)
         VALUES (?, 1600000000, 1600500000, 'finished', 'manual', 1600000000, 1600500000)",
    )
    .bind(book)
    .execute(storage.pool())
    .await
    .unwrap();
    let list = d.engine.create_list(title, None).await.unwrap().id;
    d.engine.add_to_list(list, book, None).await.unwrap();
}

/// What the reader would see of the library, in words, without any id local to a device.
async fn library(d: &Device) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT title || ' ' || COALESCE(isbn_13, '-') || ' ' || COALESCE(page_count, '-')
         FROM books ORDER BY 1",
        "SELECT b.title || ': ' || h.text || ' / ' || COALESCE(h.annotation, '-')
         FROM highlights h JOIN books b ON b.id = h.book_id ORDER BY 1",
        "SELECT b.title || ': ' || f.word FROM flashcards f JOIN books b ON b.id = f.book_id
         ORDER BY 1",
        "SELECT n.file_path || ' ' || n.kind || ' ' || COALESCE(nb.body, '-')
         FROM notes n LEFT JOIN note_bodies nb ON nb.note_id = n.id ORDER BY 1",
        "SELECT n.file_path || ' ' || r.value FROM review_ratings r JOIN notes n ON n.id = r.note_id
         ORDER BY 1",
        "SELECT name || ' ' || is_default FROM rating_scales ORDER BY 1",
        "SELECT b.title || ' ' || t.tag || ' ' || t.source FROM book_tags t
         JOIN books b ON b.id = t.book_id ORDER BY 1",
        "SELECT b.title || ' ' || r.status || ' ' || COALESCE(r.finished_at, '-') FROM readings r
         JOIN books b ON b.id = r.book_id ORDER BY 1",
        "SELECT l.name || ': ' || b.title FROM book_list_entries e
         JOIN book_lists l ON l.id = e.list_id JOIN books b ON b.id = e.book_id ORDER BY 1",
    ] {
        out.extend(rows(d, sql).await);
    }
    out
}

/// Two of three devices find their databases as the earlier kernel left them and open them
/// under this one, one after a pull cut part-way; the third goes on as it was. The opens send
/// nothing and bring nothing, and every device then takes the others' writes both ways, with
/// changes delivered more than once, and shows one library.
#[tokio::test]
async fn a_library_synced_under_the_earlier_kernel_opens_sending_nothing_and_syncs_both_ways() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    fill(
        &a,
        "Middlemarch",
        "9780141439549",
        "Who can quit young lives after being long in company with them?",
        "quit",
    )
    .await;
    fill(
        &b,
        "Romola",
        "9780140434705",
        "The great river-courses which have shaped the lives of men",
        "courses",
    )
    .await;
    // The same book made on two devices before either sent it: one book by its ISBN.
    for d in [&a, &c] {
        fill(
            d,
            "Silas Marner",
            "9780141439754",
            "In the days when the spinning-wheels hummed busily",
            "hummed",
        )
        .await;
    }
    // Each opened a reading of it: the one made last stays open, by id within a second.
    let held = converge_past_clashes(&[&a, &b, &c], &server).await;
    assert!(held.iter().all(|r| r.collection == "readings"), "{held:?}");
    let synced = library(&a).await;
    assert_eq!(
        rows(&a, "SELECT title FROM books ORDER BY 1").await,
        ["Middlemarch", "Romola", "Silas Marner"]
    );
    let of_silas = "SELECT r.status FROM readings r JOIN books b ON b.id = r.book_id
                     WHERE b.title = 'Silas Marner' ORDER BY 1";
    for d in [&a, &b, &c] {
        assert_eq!(
            rows(d, of_silas).await,
            ["abandoned", "finished", "finished", "reading"]
        );
    }
    for d in [&b, &c] {
        assert_eq!(library(d).await, synced);
    }
    let sent = server.log_len();

    let a = from_the_earlier_kernel(a).await;
    let got = sync(&a, &server).await;
    assert!(!got.sent && !got.received, "{got:?}");
    assert_eq!(server.log_len(), sent, "the open sent what it reconciled");
    assert_eq!(library(&a).await, synced);

    // Changes on each side, each delivered three times.
    let middlemarch = book_id(&a, "Middlemarch").await;
    page_count(&a, middlemarch, 880).await;
    assert!(sync(&a, &server).await.sent);
    server.repeat_last(2);
    let romola = book_id(&c, "Romola").await;
    sqlx::query("UPDATE highlights SET annotation = 'Florence' WHERE book_id = ?")
        .bind(romola)
        .execute(c.engine.storage().pool())
        .await
        .unwrap();
    assert!(sync(&c, &server).await.sent);
    server.repeat_last(2);

    // B takes part of the log, then finds its database as the earlier kernel left it.
    server.lag_reads(Some(sent + 1));
    let got = sync(&b, &server).await;
    assert!(got.received, "{got:?}");
    server.lag_reads(None);
    let b = from_the_earlier_kernel(b).await;
    let before = server.log_len();
    let got = sync(&b, &server).await;
    assert!(!got.sent, "{got:?}");
    assert_eq!(server.log_len(), before, "the open sent what it reconciled");

    let silas = book_id(&b, "Silas Marner").await;
    page_count(&b, silas, 256).await;
    converge(&[&b, &c, &a], &server).await;
    let now = library(&a).await;
    assert!(
        now.contains(&"Middlemarch 9780141439549 880".to_string()),
        "{now:?}"
    );
    assert!(
        now.contains(&"Silas Marner 9780141439754 256".to_string()),
        "{now:?}"
    );
    assert!(
        now.iter()
            .any(|r| r.starts_with("Romola: The great river") && r.ends_with("/ Florence")),
        "{now:?}"
    );
    for d in [&b, &c] {
        assert_eq!(library(d).await, now);
    }
    for d in [&a, &b, &c] {
        let again = sync(d, &server).await;
        assert!(!again.received && !again.sent, "{again:?}");
    }
}
