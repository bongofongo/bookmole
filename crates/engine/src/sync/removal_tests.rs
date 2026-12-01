//! Recently deleted between real engines through [`TestServer`]: each device has its own data
//! directory, database and book store.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use super::Receiver;
use super::http::Origin;
use super::test_server::TestServer;
use crate::config::EngineConfig;
use crate::lists::{EntryShow, EntrySort, ListSort};
use crate::notes::{NewNoteInput, NoteKind};
use crate::storage::{FileHome, NewHighlight, NoteScope, REMOVAL_WAIT_SECS};
use crate::{Book, BookFilter, BookQuery, Engine, RecoveryCode, SyncOutcome};

const DAY: i64 = 86_400;

struct Device {
    _dir: tempfile::TempDir,
    root: PathBuf,
    engine: Engine,
}

async fn device() -> Device {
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

fn origin() -> Origin {
    Origin::parse("https://sync.example.test").unwrap()
}

/// `n` devices of one library and a server that takes files.
async fn library(n: usize) -> (TestServer, Vec<Device>) {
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

async fn sync(d: &Device, server: &TestServer) -> SyncOutcome {
    d.engine
        .sync_now_with(|_| Ok(server.clone()), Receiver::default())
        .await
        .unwrap()
}

/// Lets `days` pass on `d`'s clock for removals.
fn pass(d: &Device, days: i64) {
    d.engine
        .clock_ahead
        .fetch_add(days * DAY, Ordering::Relaxed);
}

fn middlemarch() -> Book {
    Book {
        title: Some("Middlemarch".into()),
        authors: vec!["George Eliot".into()],
        isbn_13: Some("9780141439549".into()),
        ..Default::default()
    }
}

fn passage(text: &str) -> NewHighlight {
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

async fn book_on(d: &Device) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch'")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// Middlemarch on `a` with a copy, a reading, a highlight, a note, a place on a list and a file
/// in the book store; synced to every other device.
async fn furnished(server: &TestServer, devices: &[Device]) -> i64 {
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
    a.engine
        .create_note(NewNoteInput {
            book_id: Some(book),
            reading_id: None,
            highlight_id: None,
            page: None,
            location: None,
            kind: NoteKind::Note,
            title: Some("On Dorothea".into()),
            body: "Her ardour is the book's engine.".into(),
        })
        .await
        .unwrap();
    let list = a.engine.create_list("Eliot", None).await.unwrap();
    a.engine.add_to_list(list.id, book, None).await.unwrap();
    let src = a.root.join("Middlemarch.epub");
    std::fs::write(&src, b"the whole of Middlemarch").unwrap();
    a.engine.add_stored_file(book, &src).await.unwrap();
    sync(a, server).await;
    for d in &devices[1..] {
        sync(d, server).await;
    }
    book
}

/// What the library shows of Middlemarch on `d`, each place by name.
async fn shown(d: &Device) -> Vec<&'static str> {
    let e = &d.engine;
    let mut out = Vec::new();
    if !e
        .list_books(&BookQuery::default())
        .await
        .unwrap()
        .is_empty()
    {
        out.push("list");
    }
    if e.count_books(&BookFilter::default()).await.unwrap() > 0 {
        out.push("count");
    }
    if !e.search_library("Middlemarch", 5).await.unwrap().is_empty() {
        out.push("search");
    }
    if !e.resolve_books("Middlemarch").await.unwrap().is_empty() {
        out.push("resolve");
    }
    if !e.currently_reading(5).await.unwrap().is_empty() {
        out.push("reading");
    }
    if !e
        .search_marks("provincial", None, None, 5)
        .await
        .unwrap()
        .is_empty()
    {
        out.push("passages");
    }
    let lists = e.list_lists(ListSort::Name, 3).await.unwrap();
    if lists.iter().any(|l| l.book_count > 0) {
        out.push("lists");
    }
    for l in &lists {
        if !e
            .list_entries(l.list.id, EntryShow::All, EntrySort::Yours)
            .await
            .unwrap()
            .is_empty()
        {
            out.push("entries");
        }
    }
    if !e.all_stored_files(-1, 0).await.unwrap().is_empty() {
        out.push("files");
    }
    if !e.stored_file_sync(None).await.unwrap().files.is_empty() {
        out.push("file sync");
    }
    if e.export_goodreads()
        .await
        .unwrap()
        .0
        .contains("Middlemarch")
    {
        out.push("export");
    }
    if !e.library_copies().await.unwrap().rows.is_empty() {
        out.push("copies");
    }
    out
}

const EVERYWHERE: [&str; 12] = [
    "list",
    "count",
    "search",
    "resolve",
    "reading",
    "passages",
    "lists",
    "entries",
    "files",
    "file sync",
    "export",
    "copies",
];

async fn shown_everywhere(d: &Device) -> bool {
    let shown = shown(d).await;
    EVERYWHERE.iter().all(|p| shown.contains(p))
}

#[tokio::test]
async fn a_removal_on_one_device_hides_the_book_on_both_and_keeps_all_it_had() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    let on_b = book_on(b).await;
    assert!(shown_everywhere(a).await, "{:?}", shown(a).await);
    assert!(shown_everywhere(b).await, "{:?}", shown(b).await);

    let removed = a.engine.remove_book(on_a).await.unwrap();
    assert!(!removed.newer_work);
    assert_eq!(removed.goes_after, removed.removed_at + REMOVAL_WAIT_SECS);
    assert_eq!(shown(a).await, Vec::<&str>::new());
    sync(a, &server).await;
    sync(b, &server).await;
    assert_eq!(shown(b).await, Vec::<&str>::new());

    let listed = b.engine.removed_books().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].book.id, Some(on_b));
    assert_eq!(listed[0].removed_at, removed.removed_at);

    // Everything stays: the note is still a note of the book, and the file is on disk and on
    // the server.
    let notes = b
        .engine
        .list_notes(NoteScope::of_book(Some(on_b)), None)
        .await
        .unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(b.engine.list_highlights(on_b).await.unwrap().len(), 1);
    let file = &a.engine.stored_files(on_a).await.unwrap()[0];
    assert_eq!(file.presence, crate::Presence::Present);
    assert_eq!(server.files(), 1);
}

#[tokio::test]
async fn a_restore_from_the_other_device_brings_everything_back() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;

    let on_b = book_on(b).await;
    assert!(b.engine.restore_book(on_b).await.unwrap());
    assert!(!b.engine.restore_book(on_b).await.unwrap());
    sync(b, &server).await;
    sync(a, &server).await;
    assert!(shown_everywhere(a).await, "{:?}", shown(a).await);
    assert!(shown_everywhere(b).await, "{:?}", shown(b).await);
    assert!(a.engine.removed_books().await.unwrap().is_empty());
    assert!(a.engine.book_removal(on_a).await.unwrap().is_none());
    let file = &a.engine.stored_files(on_a).await.unwrap()[0];
    assert_eq!(file.presence, crate::Presence::Present);
}

#[tokio::test]
async fn removing_twice_keeps_the_first_removal_and_an_unknown_book_is_not_found() {
    let (_server, devices) = library(1).await;
    let a = &devices[0];
    let book = a
        .engine
        .save_book(&middlemarch())
        .await
        .unwrap()
        .id
        .unwrap();
    let first = a.engine.remove_book(book).await.unwrap();
    pass(a, 3);
    let again = a.engine.remove_book(book).await.unwrap();
    assert_eq!(again.removed_at, first.removed_at);
    assert_eq!(again.goes_after, first.goes_after);
    assert!(matches!(
        a.engine.remove_book(book + 100).await,
        Err(crate::EngineError::NotFound(_))
    ));
    assert!(matches!(
        a.engine.book_removal(book + 100).await,
        Err(crate::EngineError::NotFound(_))
    ));
}

/// A book added again by its ISBN is the removed book brought back, with all it had, rather than
/// a second book.
#[tokio::test]
async fn a_removed_book_added_again_by_isbn_is_restored() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;

    assert_eq!(b.engine.shelf_of(&middlemarch()).await.unwrap(), None);
    let saved = b.engine.save_book(&middlemarch()).await.unwrap();
    assert_eq!(saved.id, Some(book_on(b).await));
    sync(b, &server).await;
    sync(a, &server).await;
    assert!(shown_everywhere(a).await, "{:?}", shown(a).await);
    assert_eq!(a.engine.list_highlights(on_a).await.unwrap().len(), 1);
}

/// Work written on a device that had not heard of the removal is kept under the book, which
/// shows that newer work came and starts its 30 days again from the work's arrival.
#[tokio::test]
async fn newer_work_from_a_device_that_had_not_heard_restarts_the_thirty_days() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    let on_b = book_on(b).await;
    let removed = a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;

    pass(a, 10);
    pass(b, 10);
    let written = b
        .engine
        .storage()
        .insert_highlight(on_b, &passage("Written on the train, ten days later."))
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE highlights SET created_at = ? WHERE id = ?")
        .bind(removed.removed_at + 10 * DAY)
        .bind(written)
        .execute(b.engine.storage().pool())
        .await
        .unwrap();
    sync(b, &server).await;
    sync(a, &server).await;

    let on_a_now = a.engine.book_removal(on_a).await.unwrap().unwrap();
    assert!(on_a_now.newer_work);
    assert!(on_a_now.goes_after >= removed.removed_at + 10 * DAY + REMOVAL_WAIT_SECS);
    assert_eq!(a.engine.list_highlights(on_a).await.unwrap().len(), 2);
    let on_b_now = b.engine.book_removal(on_b).await.unwrap().unwrap();
    assert!(on_b_now.newer_work, "the writer is told too");
}

/// A removal dated by a clock far ahead does not move the end another device shows later than
/// its own count, nor sooner than 30 days from when it learned of the removal.
#[tokio::test]
async fn a_removal_dated_ahead_counts_on_the_other_device_from_its_arrival() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    pass(a, 400);
    let removed = a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let on_b = b.engine.removed_books().await.unwrap().remove(0);
    assert_eq!(on_b.removed_at, removed.removed_at);
    let now = b.engine.removal_now();
    assert!(on_b.goes_after >= now + REMOVAL_WAIT_SECS - 60);
    assert!(on_b.goes_after <= now + REMOVAL_WAIT_SECS + 60);
}

/// A device on a build from before this version keeps showing a book removed elsewhere, and
/// hides it once updated.
#[tokio::test]
async fn a_library_that_synced_before_this_version_hides_the_book_once_updated() {
    use super::tests::send;
    let a = crate::Storage::open("sqlite::memory:").await.unwrap();
    let b = crate::Storage::open("sqlite::memory:").await.unwrap();
    let ra = super::replica().unwrap();
    ra.install(&mut a.pool().acquire().await.unwrap())
        .await
        .unwrap();
    // As a build of before this version declared the registry.
    let older = {
        let collections = super::registry()
            .unwrap()
            .collections()
            .iter()
            .cloned()
            .map(|mut c| {
                c.fields.retain(|f| f.name != "removed_at");
                c
            })
            .collect();
        let mut conn = b.pool().acquire().await.unwrap();
        let older = super::replica_of_columns(&mut conn, collections).await;
        older.install(&mut conn).await.unwrap();
        older
    };
    let book = a.upsert_book(&middlemarch(), None).await.unwrap();
    send((&ra, &a), (&older, &b)).await;
    a.remove_book(book, 1_000).await.unwrap();
    send((&ra, &a), (&older, &b)).await;
    assert_eq!(a.count_books(&BookFilter::default()).await.unwrap(), 0);
    assert_eq!(
        b.count_books(&BookFilter::default()).await.unwrap(),
        1,
        "a build that does not know the field cannot hide the book"
    );
    super::replica()
        .unwrap()
        .install(&mut b.pool().acquire().await.unwrap())
        .await
        .unwrap();
    assert_eq!(b.count_books(&BookFilter::default()).await.unwrap(), 0);
    assert_eq!(b.removed_books(2_000).await.unwrap().len(), 1);
}

/// Folding a removed book with one in the library leaves the book in the library; folding two
/// removed books leaves the one in Recently deleted.
#[tokio::test]
async fn a_fold_with_a_removed_book_keeps_the_book_in_the_library() {
    let s = crate::Storage::open("sqlite::memory:").await.unwrap();
    let book = |title: &str| Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    };
    for (removed_src, removed_dst) in [(true, false), (false, true), (true, true)] {
        let src = s.upsert_book(&book("Middlemarch"), None).await.unwrap();
        let dst = s
            .upsert_book(&book("Middlemarch, a study"), None)
            .await
            .unwrap();
        s.insert_highlight(src, &passage("Kept through the fold."))
            .await
            .unwrap();
        if removed_src {
            s.remove_book(src, 1_000).await.unwrap();
        }
        if removed_dst {
            s.remove_book(dst, 1_000).await.unwrap();
        }
        let report = s.merge_books(src, dst).await.unwrap();
        assert_eq!(
            s.is_removed(report.remains).await.unwrap(),
            removed_src && removed_dst,
            "{removed_src} {removed_dst}"
        );
        assert_eq!(s.list_highlights(report.remains).await.unwrap().len(), 1);
        sqlx::query("DELETE FROM books")
            .execute(s.pool())
            .await
            .unwrap();
    }
}
