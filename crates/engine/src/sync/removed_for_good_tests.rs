//! Removal for good between real engines through [`TestServer`]: each device has its own data
//! directory, database, vault and book store, and its own clock for removals.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use super::Receiver;
use super::http::Origin;
use super::test_server::TestServer;
use crate::config::EngineConfig;
use crate::notes::{NewNoteInput, NoteKind};
use crate::storage::{FileHome, NewHighlight};
use crate::{
    Book, Engine, FileKept, Presence, RecoveryCode, RemovalNoticeKind, RemovedNow, SyncOutcome,
};

/// A refusal of a file the reader asked to remove, for `reason`, as a pattern.
macro_rules! kept {
    ($reason:pat) => {
        crate::EngineError::FileKept {
            reason: $reason,
            ..
        }
    };
}

pub(super) const DAY: i64 = 86_400;

pub(super) struct Device {
    _dir: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) engine: Engine,
}

pub(super) async fn device() -> Device {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let engine = Engine::open(EngineConfig::rooted_at(&root)).await.unwrap();
    engine.set_file_home(FileHome::Bookmole).await.unwrap();
    Device {
        _dir: dir,
        root,
        engine,
    }
}

pub(super) fn origin() -> Origin {
    Origin::parse("https://sync.example.test").unwrap()
}

/// `n` devices of one library and a server that takes files.
pub(super) async fn library(n: usize) -> (TestServer, Vec<Device>) {
    let server = TestServer::default();
    server.offer_files(true);
    let first = device().await;
    let code: RecoveryCode = first
        .engine
        .create_sync_library_via(origin(), "Study", &server)
        .await
        .unwrap();
    let mut devices = vec![first];
    for i in 1..n {
        let d = device().await;
        d.engine
            .join_sync_library_via(origin(), code.as_str(), &format!("Device {i}"), &server)
            .await
            .unwrap();
        devices.push(d);
    }
    (server, devices)
}

pub(super) async fn sync(d: &Device, server: &TestServer) -> SyncOutcome {
    d.engine
        .sync_now_with(|_| Ok(server.clone()), Receiver::default())
        .await
        .unwrap()
}

/// Lets `days` pass on `d`'s clock for removals.
pub(super) fn pass(d: &Device, days: i64) {
    d.engine
        .storage()
        .clock_ahead
        .fetch_add(days * DAY, Ordering::Relaxed);
}

pub(super) fn middlemarch() -> Book {
    Book {
        title: Some("Middlemarch".into()),
        authors: vec!["George Eliot".into()],
        isbn_13: Some("9780141439549".into()),
        ..Default::default()
    }
}

pub(super) fn passage(text: &str) -> NewHighlight {
    NewHighlight {
        text: text.into(),
        chapter: None,
        page: None,
        pos0: None,
        pos1: None,
        ko_datetime: None,
        ko_datetime_updated: None,
        color: None,
        note: None,
        source: "manual".into(),
    }
}

pub(super) async fn scalar(d: &Device, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

pub(super) async fn book_on(d: &Device) -> Option<i64> {
    sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch' ORDER BY id LIMIT 1")
        .fetch_optional(d.engine.storage().pool())
        .await
        .unwrap()
}

pub(super) async fn note_on(d: &Device, book: i64, title: &str) -> i64 {
    d.engine
        .create_note(NewNoteInput {
            book_id: Some(book),
            reading_id: None,
            highlight_id: None,
            page: None,
            location: None,
            kind: NoteKind::Note,
            title: Some(title.into()),
            body: format!("{title}: a provincial life, carefully observed."),
        })
        .await
        .unwrap()
        .id
}

/// Middlemarch on the first device with a copy, a reading, a passage, a card, a day read, a
/// note, a place on a list and a file in the book store, synced to every device; every device
/// holds the stored file.
pub(super) async fn furnished(server: &TestServer, devices: &[Device]) -> i64 {
    let a = &devices[0];
    let book = a
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    a.engine.ensure_unrecorded_copy(book).await.unwrap();
    a.engine
        .update_progress(book, Some(40), None)
        .await
        .unwrap();
    a.engine
        .storage()
        .insert_highlight(
            book,
            &passage("A provincial town is a place of small events."),
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO flashcards (book_id, word, context, created_at) VALUES (?, 'ardent', '', 1)",
    )
    .bind(book)
    .execute(a.engine.storage().pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO reading_events (book_id, day, source, confidence, created_at)
         VALUES (?, '2026-11-02', 'local', 'measured', 1)",
    )
    .bind(book)
    .execute(a.engine.storage().pool())
    .await
    .unwrap();
    note_on(a, book, "On Dorothea").await;
    let list = a.engine.create_list("Eliot", None).await.unwrap();
    a.engine.add_to_list(list.id, book, None).await.unwrap();
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the whole of Middlemarch").unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(a, server).await;
    for d in &devices[1..] {
        sync(d, server).await;
        let on_d = book_on(d).await.unwrap();
        let file = d.engine.stored_files(on_d).await.unwrap()[0].id;
        d.engine
            .fetch_stored_file_via(file, |_| Ok(server.clone()))
            .await
            .unwrap();
    }
    book
}

/// Rows of the book's own work left on `d`, by table.
async fn work_left(d: &Device) -> Vec<(&'static str, i64)> {
    let mut out = Vec::new();
    for table in [
        "highlights",
        "readings",
        "copies",
        "flashcards",
        "reading_events",
        "book_list_entries",
    ] {
        let n = scalar(d, &format!("SELECT count(*) FROM {table}")).await;
        if n > 0 {
            out.push((table, n));
        }
    }
    out
}

/// A note file's bytes and modification time.
fn file_state(path: &std::path::Path) -> (Vec<u8>, std::time::SystemTime) {
    (
        std::fs::read(path).unwrap(),
        std::fs::metadata(path).unwrap().modified().unwrap(),
    )
}

fn note_path(d: &Device, rel: &str) -> PathBuf {
    d.engine.vault_dir().join(rel)
}

async fn note_file_of(d: &Device, title: &str) -> String {
    sqlx::query_scalar("SELECT file_path FROM notes WHERE title = ?")
        .bind(title)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn thirty_days_on_one_device_remove_the_book_for_good_on_both() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    // A file of the content store, which an older version kept there.
    let kept = crate::storage::BookFile {
        sha256: "ab".repeat(32),
        book_id: on_a,
        format: "epub".into(),
        original_name: Some("Middlemarch.epub".into()),
        size: 8,
        added_at: 1,
    };
    a.engine.storage().add_book_file(&kept).await.unwrap();
    let kept_path = a.engine.file_path(&kept);
    std::fs::create_dir_all(kept_path.parent().unwrap()).unwrap();
    std::fs::write(&kept_path, b"the book").unwrap();
    let rel = note_file_of(a, "On Dorothea").await;
    let note_a = file_state(&note_path(a, &rel));
    let note_b = file_state(&note_path(b, &rel));

    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    pass(a, 29);
    pass(b, 29);
    assert!(sync(a, &server).await.removed_for_good.is_empty());
    assert!(book_on(a).await.is_some(), "not before its 30 days");

    pass(a, 1);
    let outcome = sync(a, &server).await;
    assert_eq!(outcome.removed_for_good.len(), 1);
    assert_eq!(outcome.removed_for_good[0].title, "Middlemarch");
    assert!(book_on(a).await.is_none());
    assert!(book_on(b).await.is_some(), "B has not synced");
    let outcome = sync(b, &server).await;
    assert!(outcome.removed_for_good.is_empty());
    assert!(
        outcome.removed_elsewhere.is_empty(),
        "it was in Recently deleted on B"
    );

    for d in [a, b] {
        assert!(book_on(d).await.is_none());
        assert_eq!(work_left(d).await, Vec::new());
        // The note stays a note, with no book.
        let notes: Vec<(String, Option<i64>, String)> =
            sqlx::query_as("SELECT title, book_id, kind FROM notes")
                .fetch_all(d.engine.storage().pool())
                .await
                .unwrap();
        assert_eq!(
            scalar(d, "SELECT count(*) FROM notes WHERE book_id IS NULL").await,
            1,
            "{notes:?}"
        );
        // The stored file stays on disk, a file of no book that no synced field names.
        let files = d.engine.unreferenced_stored_files().await.unwrap();
        assert_eq!(files.len(), 1, "{files:?}");
        let held = files
            .iter()
            .find(|f| f.original_name.as_deref() == Some("Middlemarch.epub"))
            .unwrap();
        assert_eq!(held.presence, Presence::Present);
        assert!(held.path.as_ref().unwrap().is_file());
        assert_eq!(
            scalar(
                d,
                "SELECT count(*) FROM store_files WHERE content IS NOT NULL"
            )
            .await,
            0
        );
    }
    assert_eq!(
        file_state(&note_path(a, &rel)),
        note_a,
        "A's note file untouched"
    );
    assert_eq!(
        file_state(&note_path(b, &rel)),
        note_b,
        "B's note file untouched"
    );
    // The content store's file stays on disk, listed.
    let left = a.engine.left_book_files().await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].sha256, kept.sha256);
    assert_eq!(left[0].title, "Middlemarch");
    assert_eq!(a.engine.left_book_file_path(&left[0]), kept_path);
    assert_eq!(std::fs::read(&kept_path).unwrap(), b"the book");
    // A said what it did.
    let notices = a.engine.removal_notices().await.unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, RemovalNoticeKind::Removed);
    assert!(b.engine.removal_notices().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_clock_a_month_ahead_cannot_remove_a_book_restored_a_minute_ago() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;

    b.engine
        .restore_book(book_on(b).await.unwrap())
        .await
        .unwrap();
    sync(b, &server).await;
    pass(a, 31);
    let outcome = sync(a, &server).await;
    assert!(outcome.removed_for_good.is_empty());
    assert!(a.engine.removed_books().await.unwrap().is_empty());
    assert_eq!(
        book_on(a).await,
        Some(on_a),
        "the sync before it showed the restore"
    );
    sync(b, &server).await;
    assert!(book_on(b).await.is_some());
}

#[tokio::test]
async fn newer_work_on_day_29_keeps_the_book_past_day_30_everywhere() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    pass(a, 29);
    pass(b, 29);
    // B's e-reader, which had not heard of the removal, brings a passage.
    let on_b = book_on(b).await.unwrap();
    b.engine
        .storage()
        .insert_highlight(
            on_b,
            &passage("Who can quit young lives after being long in company with them?"),
        )
        .await
        .unwrap();
    b.engine
        .storage()
        .newer_work_on(on_b, b.engine.removal_now())
        .await
        .unwrap();
    sync(b, &server).await;
    sync(a, &server).await;
    pass(a, 1);
    pass(b, 1);
    for d in [a, b, a] {
        assert!(sync(d, &server).await.removed_for_good.is_empty());
        assert!(book_on(d).await.is_some());
    }
    pass(a, 29);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    sync(b, &server).await;
    assert!(book_on(b).await.is_none());
}

#[tokio::test]
async fn a_restore_that_reaches_the_server_after_the_removal_loses_and_says_which_book() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    pass(a, 30);
    b.engine
        .restore_book(book_on(b).await.unwrap())
        .await
        .unwrap();
    let log = server.log_len();
    let outcome = sync(a, &server).await;
    assert_eq!(outcome.removed_for_good.len(), 1);
    assert!(
        server.log_len() > log,
        "the removal was sent in the same sync"
    );

    let outcome = sync(b, &server).await;
    assert!(book_on(b).await.is_none(), "the removal wins");
    assert_eq!(outcome.removed_elsewhere.len(), 1);
    assert_eq!(outcome.removed_elsewhere[0].title, "Middlemarch");
    let notices = b.engine.removal_notices().await.unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, RemovalNoticeKind::RemovedElsewhere);
    assert_eq!(notices[0].book.title, "Middlemarch");
    assert!(
        b.engine
            .dismiss_removal_notice(notices[0].id)
            .await
            .unwrap()
    );
    assert!(b.engine.removal_notices().await.unwrap().is_empty());
    sync(a, &server).await;
    assert!(book_on(a).await.is_none());
}

/// The one book a sync says it moved work to from Middlemarch, removed for good elsewhere.
fn moved_from_middlemarch(outcome: &SyncOutcome) -> i64 {
    assert_eq!(outcome.late_work_moved.len(), 1, "{outcome:?}");
    let moved = &outcome.late_work_moved[0];
    assert_eq!(moved.title, "Middlemarch");
    assert_eq!(
        moved.original,
        crate::GoneBook {
            title: "Middlemarch".into(),
            authors: vec!["George Eliot".into()],
        }
    );
    moved.book_id
}

#[tokio::test]
async fn work_a_device_wrote_unseen_moves_to_a_new_book_and_only_that_work() {
    let (server, devices) = library(3).await;
    let (a, b, c) = (&devices[0], &devices[1], &devices[2]);
    let on_a = furnished(&server, &devices).await;
    let romola = c
        .engine
        .save_book(&Book {
            title: Some("Romola".into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    c.engine
        .storage()
        .insert_highlight(romola, &passage("Florence in the spring of 1492."))
        .await
        .unwrap();
    // A passage and a note C wrote that A sees before removing the book: the passage goes with
    // the book, and the note stays with no book.
    c.engine
        .storage()
        .insert_highlight(book_on(c).await.unwrap(), &passage("A finer kind of hope."))
        .await
        .unwrap();
    note_on(c, book_on(c).await.unwrap(), "Seen everywhere").await;
    sync(c, &server).await;
    sync(a, &server).await;
    sync(b, &server).await;

    // C goes offline; A removes Middlemarch, and C, unaware, writes about it.
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let on_c = book_on(c).await.unwrap();
    c.engine
        .storage()
        .insert_highlight(on_c, &passage("Her full nature spent itself in channels."))
        .await
        .unwrap();
    note_on(c, on_c, "Finale").await;
    // Written a minute after the removal, as the clocks see it.
    for table in ["highlights", "notes"] {
        sqlx::query(&format!(
            "UPDATE {table} SET created_at = created_at + 60 WHERE book_id = ?"
        ))
        .bind(on_c)
        .execute(c.engine.storage().pool())
        .await
        .unwrap();
    }
    pass(a, 30);
    pass(b, 30);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    sync(b, &server).await;

    let moved = moved_from_middlemarch(&sync(c, &server).await);
    let removed = c.engine.book_removal(moved).await.unwrap().unwrap();
    assert!(removed.newer_work);
    assert_eq!(removed.rescued_from.as_deref(), Some("Middlemarch"));
    assert_eq!(removed.book.title.as_deref(), Some("Middlemarch"));
    assert_eq!(removed.book.isbn_13, None);
    assert_eq!(removed.held_isbn.as_deref(), Some("9780141439549"));
    let highlights = c.engine.list_highlights(moved).await.unwrap();
    assert_eq!(
        highlights.len(),
        1,
        "only the work A never saw: {highlights:?}"
    );
    assert_eq!(
        highlights[0].text,
        "Her full nature spent itself in channels."
    );
    assert_eq!(
        scalar(
            c,
            &format!("SELECT count(*) FROM notes WHERE book_id = {moved}")
        )
        .await,
        1
    );
    assert_eq!(
        scalar(
            c,
            "SELECT count(*) FROM notes WHERE title = 'Seen everywhere' AND book_id IS NULL"
        )
        .await,
        1
    );
    for table in [
        "copies",
        "readings",
        "flashcards",
        "reading_events",
        "book_list_entries",
    ] {
        assert_eq!(
            scalar(
                c,
                &format!("SELECT count(*) FROM {table} WHERE book_id = {moved}")
            )
            .await,
            0,
            "{table}"
        );
    }
    let notices = c.engine.removal_notices().await.unwrap();
    assert!(
        notices
            .iter()
            .any(|n| n.kind == RemovalNoticeKind::Moved && n.book_id == Some(moved))
    );
    // C's other book is untouched.
    assert_eq!(c.engine.list_highlights(romola).await.unwrap().len(), 1);
    assert!(!c.engine.storage().is_removed(romola).await.unwrap());

    // The others see the new book in Recently deleted, as newer work, not yet due by their
    // clocks a month ahead.
    for d in [a, b] {
        sync(d, &server).await;
        let listed = d.engine.removed_books().await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert!(listed[0].newer_work);
        assert_eq!(listed[0].rescued_from.as_deref(), Some("Middlemarch"));
        let id = listed[0].book.id.unwrap();
        assert_eq!(d.engine.list_highlights(id).await.unwrap().len(), 1);
        assert!(sync(d, &server).await.removed_for_good.is_empty());
        assert!(d.engine.storage().get_book(id).await.unwrap().is_some());
    }
}

#[tokio::test]
async fn remove_now_ends_the_thirty_days_by_the_same_removal_on_every_device() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    let rel = note_file_of(b, "On Dorothea").await;
    let note_b = file_state(&note_path(b, &rel));
    // Not in Recently deleted yet: an older frontend's DeleteBook.
    let done = a
        .engine
        .delete_book_via(on_a, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert_eq!(done, RemovedNow::Removed);
    sync(b, &server).await;
    for d in [a, b] {
        assert!(book_on(d).await.is_none());
        assert_eq!(work_left(d).await, Vec::new());
        assert_eq!(
            scalar(d, "SELECT count(*) FROM notes WHERE book_id IS NULL").await,
            1
        );
        assert_eq!(d.engine.unreferenced_stored_files().await.unwrap().len(), 1);
    }
    assert_eq!(file_state(&note_path(b, &rel)), note_b);
    assert!(matches!(
        a.engine.delete_book_via(on_a, |_| Ok(server.clone())).await,
        Err(crate::EngineError::NotFound(_))
    ));
}

/// A server that said it deleted the library may yet serve it again, and a removal sent then would
/// undo a restore made elsewhere meanwhile; so a book asked to go waits in Recently deleted, and
/// so does one whose thirty days are over, while the schedule says what stopped. Leaving the
/// library ends the wait: both go at the next check, as in a library that does not sync.
#[tokio::test]
async fn in_a_library_the_server_deleted_a_removal_waits_until_it_is_left() {
    let (server, devices) = library(2).await;
    let a = &devices[0];
    let on_a = furnished(&server, &devices).await;
    let romola = a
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
    a.engine.remove_book(on_a).await.unwrap();
    server.refuse_appends(Some(super::test_server::RefusalCode::LibraryDeleted));
    let done = a
        .engine
        .delete_book_via(romola, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert_eq!(done, RemovedNow::AfterSync);
    assert_eq!(
        a.engine.sync_schedule().await.unwrap().stopped_by,
        Some(crate::SyncError::LibraryDeleted)
    );
    pass(a, 30);
    a.engine
        .sync_if_due_with(|_| Ok(server.clone()), Receiver::default())
        .await
        .unwrap();
    for book in [romola, on_a] {
        assert!(a.engine.storage().is_removed(book).await.unwrap());
    }

    a.engine.leave_sync_library().await.unwrap();
    a.engine
        .sync_if_due_with(|_| Ok(server.clone()), Receiver::default())
        .await
        .unwrap();
    for book in [romola, on_a] {
        assert!(a.engine.storage().get_book(book).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn remove_now_waits_for_a_sync_that_reads_the_whole_log() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    server.refuse_appends(Some(super::test_server::RefusalCode::RateLimited));
    let done = a
        .engine
        .delete_book_via(on_a, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert_eq!(done, RemovedNow::AfterSync);
    assert!(a.engine.storage().is_removed(on_a).await.unwrap());
    server.refuse_appends(None);
    sync(a, &server).await;
    assert!(book_on(a).await.is_none());
    sync(b, &server).await;
    assert!(book_on(b).await.is_none());
}

#[tokio::test]
async fn a_library_that_does_not_sync_removes_at_open_and_on_the_tick() {
    let d = device().await;
    let book = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    d.engine.remove_book(book).await.unwrap();
    pass(&d, 29);
    assert!(matches!(
        d.engine.sync_if_due().await.unwrap(),
        crate::SyncIfDue::Off
    ));
    assert!(book_on(&d).await.is_some());
    pass(&d, 1);
    d.engine.sync_if_due().await.unwrap();
    assert!(book_on(&d).await.is_none());

    // At open, by the real clock: a book whose 30 days began 31 days ago.
    let second = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    d.engine.remove_book(second).await.unwrap();
    sqlx::query("UPDATE book_removals SET since = unixepoch() - 31 * 86400")
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
    let again = Engine::open(EngineConfig::rooted_at(&d.root))
        .await
        .unwrap();
    assert!(again.storage().get_book(second).await.unwrap().is_none());
}

#[tokio::test]
async fn two_engines_on_one_data_directory_remove_a_book_once() {
    let d = device().await;
    let book = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    d.engine.remove_book(book).await.unwrap();
    let other = Engine::open(EngineConfig::rooted_at(&d.root))
        .await
        .unwrap();
    pass(&d, 30);
    other
        .storage()
        .clock_ahead
        .fetch_add(30 * DAY, Ordering::Relaxed);
    let (x, y) = tokio::join!(d.engine.remove_due_unsynced(), other.remove_due_unsynced());
    assert_eq!(x.unwrap().len() + y.unwrap().len(), 1);
    assert!(book_on(&d).await.is_none());
    assert_eq!(d.engine.removal_notices().await.unwrap().len(), 1);
    // And again, nothing.
    assert!(d.engine.remove_due_unsynced().await.unwrap().is_empty());
    assert!(other.remove_due_unsynced().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_removal_stopped_before_its_sync_is_sent_by_the_next() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    pass(a, 30);

    // A stop inside the removal's transaction leaves the book as it was.
    sqlx::query(
        "CREATE TRIGGER stop_here BEFORE DELETE ON books BEGIN SELECT RAISE(ABORT, 'stopped'); END",
    )
    .execute(a.engine.storage().pool())
    .await
    .unwrap();
    let outcome = sync(a, &server).await;
    assert!(outcome.removed_for_good.is_empty());
    assert_eq!(book_on(a).await, Some(on_a));
    assert_eq!(work_left(a).await.len(), 6, "nothing of it went");
    sqlx::query("DROP TRIGGER stop_here")
        .execute(a.engine.storage().pool())
        .await
        .unwrap();

    // A stop after the local removal and before the sync that sends it.
    {
        let _lock = a.engine.sync_lock().unwrap();
        assert_eq!(a.engine.remove_due().await.unwrap().len(), 1);
    }
    assert!(book_on(a).await.is_none());
    assert!(a.engine.storage().purge_owed().await.unwrap());
    sync(b, &server).await;
    assert!(book_on(b).await.is_some(), "not sent yet");
    let outcome = sync(a, &server).await;
    assert!(
        outcome.removed_for_good.is_empty(),
        "removed before this sync"
    );
    assert!(
        !a.engine.storage().purge_owed().await.unwrap(),
        "and purged after it"
    );
    sync(b, &server).await;
    assert!(book_on(b).await.is_none());

    // A sync that fails after the removal keeps it, and the next sends it.
    let second = a
        .engine
        .save_book(&Book {
            title: Some("Silas Marner".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    a.engine.remove_book(second).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    a.engine
        .storage()
        .ask_removal_now(second, a.engine.removal_now())
        .await
        .unwrap();
    server.refuse_appends(Some(super::test_server::RefusalCode::RateLimited));
    let outcome = sync(a, &server).await;
    assert_eq!(outcome.removed_for_good.len(), 1);
    assert!(a.engine.storage().get_book(second).await.unwrap().is_none());
    sync(b, &server).await;
    assert_eq!(
        scalar(b, "SELECT count(*) FROM books WHERE title = 'Silas Marner'").await,
        1,
        "its removal is not sent yet"
    );
    server.refuse_appends(None);
    sync(a, &server).await;
    assert!(a.engine.storage().get_book(second).await.unwrap().is_none());
    sync(b, &server).await;
    assert_eq!(
        scalar(b, "SELECT count(*) FROM books WHERE title = 'Silas Marner'").await,
        0
    );
}

#[tokio::test]
async fn the_servers_copy_goes_only_once_both_devices_settled_and_the_wait_passed() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    for d in [a, b, a, b] {
        sync(d, &server).await;
    }
    assert_eq!(
        server.sweep(),
        0,
        "a book in Recently deleted keeps its file"
    );
    assert_eq!(server.files(), 1);

    pass(a, 30);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    sync(a, &server).await;
    assert_eq!(server.sweep(), 0, "B has not settled past the removal");
    assert_eq!(server.files(), 1);
    for d in [b, a, b, a] {
        sync(d, &server).await;
    }
    assert_eq!(server.sweep(), 1);
    assert_eq!(server.files(), 0);
    // Each device's own copy stays.
    for d in [a, b] {
        let files = d.engine.unreferenced_stored_files().await.unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].path.as_ref().unwrap().is_file());
    }
}

#[tokio::test]
async fn the_covers_a_removed_book_named_are_cleared_so_the_server_can_let_them_go() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    let cover = fongo_sync_client::protocol::FileRef::of(b"a cover of Middlemarch").encode();
    sqlx::query("UPDATE books SET reader_cover = ? WHERE id = ?")
        .bind(&cover)
        .bind(on_a)
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let named = "SELECT count(*) FROM fongo_shadow
                  WHERE collection = 'books' AND field = 'reader_cover' AND value IS NOT NULL";
    assert_eq!(scalar(a, named).await, 1);
    pass(a, 30);
    sync(a, &server).await;
    assert_eq!(scalar(a, named).await, 0, "cleared on the remover");
    sync(b, &server).await;
    assert_eq!(scalar(b, named).await, 0, "and the clearing sent");
}

#[tokio::test]
async fn each_device_counts_from_when_it_learned_of_the_removal() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    // A's clock runs forty days behind: its removal is dated long before B hears of it.
    a.engine
        .storage()
        .clock_ahead
        .fetch_sub(40 * DAY, Ordering::Relaxed);
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    pass(b, 10);
    assert!(sync(b, &server).await.removed_for_good.is_empty());
    assert!(book_on(b).await.is_some());
    let listed = b.engine.removed_books().await.unwrap();
    assert!(listed[0].goes_after > b.engine.removal_now());
    assert_eq!(listed[0].rescued_from, None);
    assert!(!listed[0].now_asked);
    pass(b, 20);
    assert_eq!(sync(b, &server).await.removed_for_good.len(), 1);
}

#[tokio::test]
async fn work_another_device_wrote_is_left_to_that_device() {
    let (server, devices) = library(3).await;
    let (a, b, c) = (&devices[0], &devices[1], &devices[2]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    for d in [a, b, c] {
        sync(d, &server).await;
    }
    pass(a, 30);
    // A reads the whole log, but its removal is stopped there.
    sqlx::query(
        "CREATE TRIGGER stop_here BEFORE DELETE ON books BEGIN SELECT RAISE(ABORT, 'stopped'); END",
    )
    .execute(a.engine.storage().pool())
    .await
    .unwrap();
    sync(a, &server).await;
    sqlx::query("DROP TRIGGER stop_here")
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    // Meanwhile B's e-reader brings a passage, which C receives and A never reads.
    let on_b = book_on(b).await.unwrap();
    b.engine
        .storage()
        .insert_highlight(
            on_b,
            &passage("Every limit is a beginning as well as an ending."),
        )
        .await
        .unwrap();
    b.engine
        .storage()
        .newer_work_on(on_b, b.engine.removal_now())
        .await
        .unwrap();
    sync(b, &server).await;
    sync(c, &server).await;
    {
        let _lock = a.engine.sync_lock().unwrap();
        assert_eq!(a.engine.remove_due().await.unwrap().len(), 1);
    }
    sync(a, &server).await;

    let outcome = sync(c, &server).await;
    assert!(outcome.late_work_moved.is_empty(), "C wrote none of it");
    assert!(book_on(c).await.is_none());
    let outcome = sync(b, &server).await;
    assert_eq!(outcome.late_work_moved.len(), 1, "B wrote it");
    let moved = outcome.late_work_moved[0].book_id;
    assert_eq!(b.engine.list_highlights(moved).await.unwrap().len(), 1);
    for d in [a, c] {
        sync(d, &server).await;
        let listed = d.engine.removed_books().await.unwrap();
        assert_eq!(listed.len(), 1);
        let id = listed[0].book.id.unwrap();
        let texts: Vec<String> = d
            .engine
            .list_highlights(id)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.text)
            .collect();
        assert_eq!(
            texts,
            vec!["Every limit is a beginning as well as an ending."]
        );
    }
}

/// A device that does not sync, with Middlemarch removed for good and its stored file left as a
/// file of no book; the file's id and path.
async fn a_file_of_no_book() -> (Device, i64, PathBuf) {
    let d = device().await;
    let book = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let src = d.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the whole of Middlemarch").unwrap();
    let file = d.engine.add_stored_file(book, &src).await.unwrap().file;
    assert_eq!(
        d.engine.delete_book(book).await.unwrap(),
        RemovedNow::Removed
    );
    let listed = d.engine.unreferenced_stored_files().await.unwrap();
    assert_eq!(listed.len(), 1);
    let path = listed[0].path.clone().unwrap();
    assert!(path.is_file());
    (d, file.id, path)
}

#[tokio::test]
async fn the_reader_removes_a_file_of_no_book_only_when_its_bytes_are_the_recorded_ones() {
    let (d, file, path) = a_file_of_no_book().await;
    std::fs::write(&path, b"another book altogether!").unwrap();
    let refused = d.engine.remove_file_of_no_book(file).await;
    assert!(
        matches!(refused, Err(kept!(FileKept::NotTheRecordedBytes))),
        "{refused:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"another book altogether!");

    std::fs::write(&path, b"the whole of Middlemarch").unwrap();
    let removed = d.engine.remove_file_of_no_book(file).await.unwrap();
    assert_eq!(removed.path, path);
    assert!(!removed.still_named);
    assert!(!path.exists());
    // The record stays, held nowhere here; asking again is refused.
    let listed = d.engine.unreferenced_stored_files().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_ne!(listed[0].presence, Presence::Present);
    let again = d.engine.remove_file_of_no_book(file).await;
    assert!(matches!(again, Err(kept!(FileKept::NotHere))), "{again:?}");
}

#[tokio::test]
async fn a_file_of_no_book_no_longer_at_its_place_is_said_to_be_gone() {
    let (d, file, path) = a_file_of_no_book().await;
    std::fs::remove_file(&path).unwrap();
    let refused = d.engine.remove_file_of_no_book(file).await;
    assert!(matches!(refused, Err(kept!(FileKept::Gone))), "{refused:?}");
}

#[tokio::test]
async fn the_reader_never_removes_a_file_the_store_did_not_record_or_one_of_a_book() {
    let (d, file, path) = a_file_of_no_book().await;
    assert!(matches!(
        d.engine.remove_file_of_no_book(file + 100).await,
        Err(crate::EngineError::NotFound(_))
    ));
    // A file beside it with the same bytes, which the store did not record, is left.
    let beside = path.with_file_name("Middlemarch (a copy).epub");
    std::fs::write(&beside, b"the whole of Middlemarch").unwrap();
    d.engine.remove_file_of_no_book(file).await.unwrap();
    assert!(!path.exists());
    assert!(beside.is_file());

    let book = d
        .engine
        .save_book(&Book {
            title: Some("Romola".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    let src = d.root.join("Romola.epub");
    std::fs::write(&src, b"Romola").unwrap();
    let of_book = d.engine.add_stored_file(book, &src).await.unwrap().file;
    assert!(matches!(
        d.engine.remove_file_of_no_book(of_book.id).await,
        Err(kept!(FileKept::OfABook))
    ));
    assert!(of_book.path.unwrap().is_file());
}

/// A book with a file is removed for good on one device. On the other, which syncs the
/// removal, the file is a file of no book as it is where the removal was made, and is dated
/// there too: from when that device learned of it.
#[tokio::test]
async fn the_file_of_a_book_removed_for_good_elsewhere_is_listed_and_dated_here() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let book = a
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the whole of Middlemarch").unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    assert!(
        b.engine
            .unreferenced_stored_files()
            .await
            .unwrap()
            .is_empty()
    );

    a.engine.remove_book(book).await.unwrap();
    pass(a, 31);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    // A second later, so that no time the removal carries can read as this device's.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let before = crate::storage::now_unix();
    let outcome = sync(b, &server).await;
    let after = crate::storage::now_unix();
    assert_eq!(outcome.removed_elsewhere.len(), 1, "{outcome:?}");
    assert!(book_on(b).await.is_none());

    let listed = b.engine.unreferenced_stored_files().await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].book_id, None);
    assert!(
        listed[0]
            .unreferenced_since
            .is_some_and(|at| (before..=after).contains(&at)),
        "{listed:?}"
    );
    let listed = a.engine.unreferenced_stored_files().await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0].unreferenced_since.is_some_and(|at| at < before));
}

/// A file another device added to a book while it was being removed for good here arrives as a
/// file of no book and is dated. Moved there to a book of its own, it has a book again here and
/// no date; that book removed for good in turn, the file is dated from then.
#[tokio::test]
async fn a_file_of_no_book_given_a_book_elsewhere_is_dated_again_only_once_left_again() {
    let (server, devices) = library(3).await;
    let (a, c) = (&devices[0], &devices[2]);
    let book = a
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    for d in &devices {
        sync(d, &server).await;
    }
    a.engine.remove_book(book).await.unwrap();
    sync(a, &server).await;
    sync(c, &server).await;
    let on_c = book_on(c).await.unwrap();
    let src = c.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the whole of Middlemarch").unwrap();
    c.engine.add_stored_file(on_c, &src).await.unwrap();
    // The removal for good is sent while the file is on its way.
    pass(a, 31);
    server.hold_on("append");
    let removing = sync(a, &server);
    let adding = async {
        server.held().await;
        sync(c, &server).await;
        server.release();
    };
    let (removed, ()) = tokio::join!(removing, adding);
    assert_eq!(removed.removed_for_good.len(), 1);
    sync(a, &server).await;
    let file = |listed: Vec<crate::StoredFile>| {
        assert_eq!(listed.len(), 1, "{listed:?}");
        listed.into_iter().next().unwrap()
    };
    let left = file(a.engine.unreferenced_stored_files().await.unwrap());
    assert!(left.unreferenced_since.is_some(), "{left:?}");

    let moved = sync(c, &server).await;
    assert_eq!(moved.late_work_moved.len(), 1, "{moved:?}");
    let rescued = moved.late_work_moved[0].book_id;
    sync(a, &server).await;
    assert!(
        a.engine
            .unreferenced_stored_files()
            .await
            .unwrap()
            .is_empty()
    );
    let kept: Vec<(Option<i64>, Option<i64>)> =
        sqlx::query_as("SELECT book_id, unreferenced_since FROM store_files")
            .fetch_all(a.engine.storage().pool())
            .await
            .unwrap();
    assert!(
        matches!(kept[..], [(Some(_), None)]),
        "a file of a book is dated: {kept:?}"
    );

    let removed_again = crate::storage::now_unix();
    let waiting: Option<i64> = sqlx::query_scalar("SELECT removed_at FROM books WHERE id = ?")
        .bind(rescued)
        .fetch_one(c.engine.storage().pool())
        .await
        .unwrap();
    if waiting.is_none() {
        c.engine.remove_book(rescued).await.unwrap();
    }
    sync(c, &server).await;
    pass(c, 31);
    assert_eq!(sync(c, &server).await.removed_for_good.len(), 1);
    sync(a, &server).await;
    let left = file(a.engine.unreferenced_stored_files().await.unwrap());
    assert!(
        left.unreferenced_since
            .is_some_and(|at| at >= removed_again),
        "{left:?}"
    );
}

#[tokio::test]
async fn a_content_store_file_left_by_a_removed_book_goes_only_with_its_recorded_bytes() {
    let d = device().await;
    let book = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let kept = crate::storage::BookFile {
        sha256: crate::storage::sha256_hex(
            &fongo_sync_client::protocol::FileRef::of(b"the book").hash,
        ),
        book_id: book,
        format: "epub".into(),
        original_name: None,
        size: 8,
        added_at: 1,
    };
    d.engine.storage().add_book_file(&kept).await.unwrap();
    let path = d.engine.file_path(&kept);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"the bool").unwrap();
    d.engine.delete_book(book).await.unwrap();
    assert!(path.is_file(), "left on disk");
    assert!(matches!(
        d.engine.remove_left_book_file(&kept.sha256).await,
        Err(kept!(FileKept::NotTheRecordedBytes))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"the bool");
    std::fs::write(&path, b"the book").unwrap();
    assert_eq!(
        d.engine.remove_left_book_file(&kept.sha256).await.unwrap(),
        path
    );
    assert!(!path.exists());
    assert!(d.engine.left_book_files().await.unwrap().is_empty());
    assert!(matches!(
        d.engine.remove_left_book_file(&kept.sha256).await,
        Err(crate::EngineError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_sync_whose_pull_stops_short_removes_nothing() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    // A change only a newer version reads: the log past it cannot be read here.
    let mut later = server.envelopes()[0].clone();
    later[0] = fongo_sync_client::protocol::ENVELOPE_FORMAT + 1;
    server.append_raw(&later);
    pass(a, 31);
    let outcome = sync(a, &server).await;
    assert!(outcome.needs_update);
    assert!(outcome.removed_for_good.is_empty());
    assert_eq!(book_on(a).await, Some(on_a));
}

/// "Middlemarch" on `a` with a passage, and "Middlemarch, a study" on `b` with three passages
/// and a note, both synced to both. The two books on `b`, (X, Y).
async fn two_middlemarches(server: &TestServer, a: &Device, b: &Device) -> (i64, i64) {
    let x = a
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    a.engine
        .storage()
        .insert_highlight(
            x,
            &passage("Old provincial society had its share of this change."),
        )
        .await
        .unwrap();
    sync(a, server).await;
    sync(b, server).await;
    let y = b
        .engine
        .save_book(&Book {
            title: Some("Middlemarch, a study".into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    for text in ["One", "Two", "Three"] {
        b.engine
            .storage()
            .insert_highlight(y, &passage(&format!("{text}: a study of provincial life.")))
            .await
            .unwrap();
    }
    note_on(b, y, "On the study").await;
    sync(b, server).await;
    sync(a, server).await;
    let x_b = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch'")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    (x_b, y)
}

/// What stays of "Middlemarch, a study" on `d`: in the library, with its three passages and its
/// note, and nothing in Recently deleted.
async fn the_study_stays(d: &Device) {
    let shown: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM books WHERE removed_at IS NULL ORDER BY id")
            .fetch_all(d.engine.storage().pool())
            .await
            .unwrap();
    assert_eq!(shown.len(), 1, "{shown:?}");
    let study: Vec<String> = d
        .engine
        .list_highlights(shown[0])
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.text)
        .filter(|t| t.contains("a study"))
        .collect();
    assert_eq!(study.len(), 3, "{study:?}");
    assert_eq!(
        scalar(
            d,
            &format!("SELECT count(*) FROM notes WHERE book_id = {}", shown[0])
        )
        .await,
        1
    );
    assert!(d.engine.removed_books().await.unwrap().is_empty());
}

async fn a_fold_while_the_removal_is_in_flight(x_into_y: bool) {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let (x, y) = two_middlemarches(&server, a, b).await;
    let on_a = book_on(a).await.unwrap();
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    if x_into_y {
        b.engine.merge_books(x, y).await.unwrap();
    } else {
        b.engine.merge_books(y, x).await.unwrap();
    }
    pass(a, 31);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    let outcome = sync(b, &server).await;
    assert!(outcome.late_work_moved.is_empty(), "{outcome:?}");
    the_study_stays(b).await;
    sync(a, &server).await;
    the_study_stays(a).await;
}

#[tokio::test]
async fn a_fold_made_while_the_removal_is_in_flight_keeps_the_other_book_whole() {
    a_fold_while_the_removal_is_in_flight(true).await;
}

#[tokio::test]
async fn the_same_fold_the_other_way_round_keeps_the_other_book_whole() {
    a_fold_while_the_removal_is_in_flight(false).await;
}

#[tokio::test]
async fn a_fold_arriving_after_the_removal_keeps_the_other_book_whole() {
    let (server, devices) = library(3).await;
    let (a, b, c) = (&devices[0], &devices[1], &devices[2]);
    let (x, y) = two_middlemarches(&server, a, b).await;
    sync(c, &server).await;
    let x_c = book_on(c).await.unwrap();
    let y_c = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch, a study'")
        .fetch_one(c.engine.storage().pool())
        .await
        .unwrap();
    // C, offline from here, folds the two.
    c.engine.merge_books(x_c, y_c).await.unwrap();
    let _ = (x, y);
    let on_a = book_on(a).await.unwrap();
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    pass(a, 31);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    sync(b, &server).await;
    the_study_stays(b).await;
    let outcome = sync(c, &server).await;
    assert!(outcome.late_work_moved.is_empty(), "{outcome:?}");
    the_study_stays(c).await;
    for d in [a, b] {
        sync(d, &server).await;
        the_study_stays(d).await;
    }
}

#[tokio::test]
async fn a_reading_the_remover_saw_goes_with_the_book() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    // B reads the book and logs a day; A sees both before it removes the book.
    let on_b = book_on(b).await.unwrap();
    let read = b
        .engine
        .storage()
        .record_reading(
            on_b,
            Some(1_700_000_000),
            Some(1_700_900_000),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO reading_events (book_id, reading_id, day, source, confidence, created_at)
         VALUES (?, ?, '2026-11-20', 'koreader', 'measured', 2)",
    )
    .bind(on_b)
    .bind(read)
    .execute(b.engine.storage().pool())
    .await
    .unwrap();
    sync(b, &server).await;
    sync(a, &server).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    pass(a, 30);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    let outcome = sync(b, &server).await;
    assert!(outcome.late_work_moved.is_empty(), "{outcome:?}");
    assert_eq!(work_left(b).await, Vec::new());
    assert!(b.engine.removed_books().await.unwrap().is_empty());
}

#[tokio::test]
async fn rescued_work_is_never_joined_to_the_book_the_reader_added_again() {
    let (server, devices) = library(3).await;
    let (a, b, c) = (&devices[0], &devices[1], &devices[2]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let on_c = book_on(c).await.unwrap();
    c.engine
        .storage()
        .insert_highlight(on_c, &passage("Her full nature spent itself in channels."))
        .await
        .unwrap();
    pass(a, 30);
    sync(a, &server).await;
    sync(b, &server).await;
    let outcome = sync(c, &server).await;
    assert_eq!(outcome.late_work_moved.len(), 1);
    // The reader adds Middlemarch again on B, by its ISBN, and B receives the rescued work.
    let again = b
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let rescued = c
        .engine
        .book_removal(outcome.late_work_moved[0].book_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rescued.book.isbn_13, None);
    assert_eq!(rescued.held_isbn.as_deref(), Some("9780141439549"));
    sync(b, &server).await;
    assert!(
        !b.engine.storage().is_removed(again).await.unwrap(),
        "the book added again stays in the library"
    );
    let listed = b.engine.removed_books().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_ne!(listed[0].book.id, Some(again));
    assert_eq!(listed[0].held_isbn.as_deref(), Some("9780141439549"));
    sync(c, &server).await;
    assert_eq!(c.engine.removed_books().await.unwrap().len(), 1);
    // Restored where the ISBN is taken, the rescued book keeps holding it.
    b.engine
        .restore_book(listed[0].book.id.unwrap())
        .await
        .unwrap();
    let held: Option<String> = sqlx::query_scalar("SELECT held_isbn FROM books WHERE id = ?")
        .bind(listed[0].book.id.unwrap())
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(held.as_deref(), Some("9780141439549"));
}

#[tokio::test]
async fn a_device_joining_marks_no_newer_work_on_what_was_removed_before() {
    let (server, devices) = library(1).await;
    let a = &devices[0];
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    let code = a.engine.sync_recovery_code().await.unwrap();
    let c = device().await;
    c.engine
        .join_sync_library_via(origin(), code.as_str(), "Joined", &server)
        .await
        .unwrap();
    sync(&c, &server).await;
    let listed = c.engine.removed_books().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].newer_work, "{listed:?}");
}

#[tokio::test]
async fn a_file_left_and_recorded_again_is_never_removed_as_left() {
    let d = device().await;
    let first = d
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let file = |book| crate::storage::BookFile {
        sha256: "cd".repeat(32),
        book_id: book,
        format: "epub".into(),
        original_name: None,
        size: 8,
        added_at: 1,
    };
    d.engine
        .storage()
        .add_book_file(&file(first))
        .await
        .unwrap();
    let path = d.engine.file_path(&file(first));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"the book").unwrap();
    d.engine.delete_book(first).await.unwrap();
    assert_eq!(d.engine.left_book_files().await.unwrap().len(), 1);
    let second = d
        .engine
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    d.engine
        .storage()
        .add_book_file(&file(second))
        .await
        .unwrap();
    assert!(d.engine.left_book_files().await.unwrap().is_empty());
    assert!(matches!(
        d.engine.remove_left_book_file(&"cd".repeat(32)).await,
        Err(crate::EngineError::NotFound(_))
    ));
    assert!(path.is_file());
}

#[tokio::test]
async fn a_file_of_no_book_that_a_book_records_again_is_left() {
    let (d, file, path) = a_file_of_no_book().await;
    let book = d
        .engine
        .save_book(&Book {
            title: Some("Middlemarch, again".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    let src = d.root.join("again.epub");
    std::fs::write(&src, b"the whole of Middlemarch").unwrap();
    d.engine.add_stored_file(book, &src).await.unwrap();
    let refused = d.engine.remove_file_of_no_book(file).await;
    assert!(
        matches!(refused, Err(kept!(FileKept::OfABook))),
        "{refused:?}"
    );
    assert!(path.is_file());
}

#[tokio::test]
async fn rescued_work_reads_as_newer_work_wherever_it_arrives_however_it_is_dated() {
    let (server, devices) = library(3).await;
    let (a, b, c) = (&devices[0], &devices[1], &devices[2]);
    a.engine.save_book(&middlemarch()).await.unwrap();
    for d in [a, b, c] {
        sync(d, &server).await;
    }
    // C, offline from here, writes a passage an hour before A removes the book.
    let on_c = book_on(c).await.unwrap();
    c.engine
        .storage()
        .insert_highlight(
            on_c,
            &passage("Her finely touched spirit had still its fine issues."),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE highlights SET created_at = created_at - 3600 WHERE book_id = ?")
        .bind(on_c)
        .execute(c.engine.storage().pool())
        .await
        .unwrap();
    a.engine
        .remove_book(book_on(a).await.unwrap())
        .await
        .unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    pass(a, 30);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    sync(b, &server).await;
    assert!(book_on(b).await.is_none());

    let outcome = sync(c, &server).await;
    assert_eq!(outcome.late_work_moved.len(), 1);
    let rescued = c
        .engine
        .book_removal(outcome.late_work_moved[0].book_id)
        .await
        .unwrap()
        .unwrap();
    assert!(rescued.newer_work);

    pass(b, 12);
    for d in [a, b] {
        sync(d, &server).await;
        let listed = d.engine.removed_books().await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert!(listed[0].newer_work, "{listed:?}");
        assert_eq!(listed[0].rescued_from.as_deref(), Some("Middlemarch"));
        // Its 30 days start when it arrived here, as for any removal.
        let now = d.engine.removal_now();
        assert!(
            (now + 30 * DAY - 60..=now + 30 * DAY).contains(&listed[0].goes_after),
            "{listed:?}"
        );
    }
}

/// Work rescued from a paper removed for good keeps what the paper was, the providers' kind and
/// the reader's, but not its identifiers: they named the paper removed, and a book in the
/// library holding them again would otherwise be made one with the rescued book.
#[tokio::test]
async fn work_rescued_from_a_paper_keeps_its_kind_and_not_its_identifiers() {
    let (server, devices) = library(2).await;
    let (a, c) = (&devices[0], &devices[1]);
    let on_a = a
        .engine
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            kind: Some("Paper".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    a.engine
        .link_item_identifier(on_a, "doi", "10.5555/middlemarch")
        .await
        .unwrap();
    a.engine
        .storage()
        .enrich_book(
            on_a,
            &Book {
                kind: Some("article-journal".into()),
                ..Default::default()
            },
            Some(crate::storage::Source::Crossref),
        )
        .await
        .unwrap();
    sync(a, &server).await;
    sync(c, &server).await;

    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    let on_c = book_on(c).await.unwrap();
    assert_eq!(
        c.engine
            .storage()
            .item_identifiers(on_c)
            .await
            .unwrap()
            .len(),
        1
    );
    c.engine
        .storage()
        .insert_highlight(on_c, &passage("Her full nature spent itself in channels."))
        .await
        .unwrap();
    sqlx::query("UPDATE highlights SET created_at = created_at + 60 WHERE book_id = ?")
        .bind(on_c)
        .execute(c.engine.storage().pool())
        .await
        .unwrap();
    pass(a, 30);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);

    let moved = moved_from_middlemarch(&sync(c, &server).await);
    let rescued = c.engine.storage().get_book(moved).await.unwrap().unwrap();
    assert_eq!(
        (rescued.kind.as_deref(), rescued.shown_kind()),
        (Some("article-journal"), Some("paper"))
    );
    assert!(
        c.engine
            .storage()
            .item_identifiers(moved)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        scalar(c, "SELECT count(*) FROM item_identifiers").await,
        0,
        "the removed paper's identifier went with it"
    );
    sync(a, &server).await;
    let listed = a.engine.removed_books().await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].book.shown_kind(), Some("paper"));
}
