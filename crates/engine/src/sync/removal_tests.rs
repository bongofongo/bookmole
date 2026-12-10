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
        .storage()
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
    // The count began when the removal arrived, and stays where it was as days pass.
    pass(a, 5);
    pass(b, 5);
    assert_eq!(
        b.engine.removed_books().await.unwrap()[0].goes_after,
        listed[0].goes_after
    );
    assert_eq!(
        a.engine
            .book_removal(on_a)
            .await
            .unwrap()
            .unwrap()
            .goes_after,
        removed.goes_after
    );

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
    let before = a.engine.removal_now();
    sync(a, &server).await;
    let after = a.engine.removal_now();

    let on_a_now = a.engine.book_removal(on_a).await.unwrap().unwrap();
    assert!(on_a_now.newer_work);
    assert!(
        (before + REMOVAL_WAIT_SECS..=after + REMOVAL_WAIT_SECS).contains(&on_a_now.goes_after),
        "the count starts again when the work arrives"
    );
    pass(a, 5);
    assert_eq!(
        a.engine
            .book_removal(on_a)
            .await
            .unwrap()
            .unwrap()
            .goes_after,
        on_a_now.goes_after
    );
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
    let before = b.engine.removal_now();
    sync(b, &server).await;
    let after = b.engine.removal_now();
    let on_b = b.engine.removed_books().await.unwrap().remove(0);
    assert_eq!(on_b.removed_at, removed.removed_at);
    assert!((before + REMOVAL_WAIT_SECS..=after + REMOVAL_WAIT_SECS).contains(&on_b.goes_after));
    pass(b, 5);
    assert_eq!(
        b.engine.removed_books().await.unwrap()[0].goes_after,
        on_b.goes_after
    );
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

/// A fold leaves the book in the library, on the device that folds and on the one the fold
/// arrives at, whether one of the two was in Recently deleted or both: a fold of two removed
/// books comes back too. In a library that syncs, the two become one record, whose every field
/// shows its latest write, so the fold writes the removal last.
#[tokio::test]
async fn a_fold_with_a_removed_book_keeps_the_book_in_the_library() {
    use super::tests::{installed_pair, send};
    let book = |title: &str| Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    };
    for (removed_src, removed_dst) in [(true, false), (false, true), (true, true)] {
        let ((ra, a), (rb, b)) = installed_pair().await;
        let src = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
        let dst = a
            .upsert_book(&book("Middlemarch, a study"), None)
            .await
            .unwrap();
        a.insert_highlight(src, &passage("Kept through the fold."))
            .await
            .unwrap();
        send((&ra, &a), (&rb, &b)).await;
        if removed_src {
            a.remove_book(src, 1_000).await.unwrap();
        }
        if removed_dst {
            a.remove_book(dst, 1_001).await.unwrap();
        }
        send((&ra, &a), (&rb, &b)).await;
        let report = a.merge_books(src, dst).await.unwrap();
        send((&ra, &a), (&rb, &b)).await;
        let removed = false;
        assert_eq!(
            a.is_removed(report.remains).await.unwrap(),
            removed,
            "folding here: {removed_src} {removed_dst}"
        );
        assert_eq!(a.list_highlights(report.remains).await.unwrap().len(), 1);
        let on_b: Vec<i64> = sqlx::query_scalar("SELECT id FROM books")
            .fetch_all(b.pool())
            .await
            .unwrap();
        assert_eq!(on_b.len(), 1, "the fold arrived as one book");
        assert_eq!(
            b.is_removed(on_b[0]).await.unwrap(),
            removed,
            "the fold arriving: {removed_src} {removed_dst}"
        );
    }
}

fn png() -> Vec<u8> {
    let img =
        image::RgbImage::from_fn(6, 9, |x, y| image::Rgb([7, (x * 40) as u8, (y * 25) as u8]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Rule 2: while a book is in Recently deleted its files keep moving as any book's do. Its file
/// goes up from the device that holds it, a fetch asked for before the removal completes, its
/// cover reaches the other device, and its note's file is written there.
#[tokio::test]
async fn a_removed_books_files_cover_and_notes_still_move() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    server.offer_files(false);
    let on_a = furnished(&server, &devices).await;
    let chosen = a.root.join("chosen.png");
    std::fs::write(&chosen, png()).unwrap();
    a.engine.set_book_cover(on_a, &chosen).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let on_b = book_on(b).await;
    let file = b.engine.stored_files(on_b).await.unwrap()[0].id;
    let asked = b
        .engine
        .fetch_stored_file_via(file, |_| Ok(server.clone()))
        .await
        .unwrap();
    assert!(
        matches!(asked, super::FetchOutcome::Waiting { .. }),
        "{asked:?}"
    );

    a.engine.remove_book(on_a).await.unwrap();
    server.offer_files(true);
    sync(a, &server).await;
    assert_eq!(server.files(), 2, "the book's file and its cover went up");
    sync(b, &server).await;
    assert!(b.engine.book_removal(on_b).await.unwrap().is_some());
    let held = &b.engine.stored_files(on_b).await.unwrap()[0];
    assert_eq!(
        held.presence,
        crate::Presence::Present,
        "the fetch asked for completed"
    );
    let cover = b.engine.get_book(on_b).await.unwrap().unwrap().cover_path;
    assert!(
        cover.is_some_and(|p| std::fs::read(p).unwrap() == png()),
        "the cover arrived"
    );
    let note = &b
        .engine
        .list_notes(NoteScope::of_book(Some(on_b)), None)
        .await
        .unwrap()[0];
    let body = std::fs::read_to_string(b.engine.note_path(note).unwrap()).unwrap();
    assert!(body.contains("Her ardour"), "{body}");
}

/// A later removal of a book already removed (another device removed it too, unaware) restarts
/// its count but never unsays newer work that arrived.
#[tokio::test]
async fn a_later_removal_arriving_keeps_newer_work() {
    let s = crate::Storage::open("sqlite::memory:").await.unwrap();
    let book = s.upsert_book(&middlemarch(), None).await.unwrap();
    s.remove_book(book, 1_000).await.unwrap();
    s.newer_work_on(book, 2_000).await.unwrap();
    sqlx::query("UPDATE books SET removed_at = 1500 WHERE id = ?")
        .bind(book)
        .execute(s.pool())
        .await
        .unwrap();
    s.settle_removals(3_000).await.unwrap();
    let now = s.book_removal(book, 3_000).await.unwrap().unwrap();
    assert!(now.newer_work);
    assert_eq!(now.goes_after, 3_000 + REMOVAL_WAIT_SECS);
}

/// An edit to a note already there is not newer work: it may come from a device that knew of the
/// removal. A note new to the book is.
#[tokio::test]
async fn an_edited_note_arriving_is_not_newer_work_and_a_new_note_is() {
    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = furnished(&server, &devices).await;
    let removed = a.engine.remove_book(on_a).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let on_b = book_on(b).await;
    let note = b
        .engine
        .list_notes(NoteScope::of_book(Some(on_b)), None)
        .await
        .unwrap()
        .remove(0);
    b.engine
        .update_note_body(&note, "Her ardour, reconsidered.")
        .await
        .unwrap();
    sync(b, &server).await;
    sync(a, &server).await;
    let after = a.engine.book_removal(on_a).await.unwrap().unwrap();
    assert!(!after.newer_work, "an edit is not newer work");
    assert_eq!(after.goes_after, removed.goes_after);

    sqlx::query(
        "INSERT INTO notes (book_id, file_path, title, kind, created_at, last_modified)
         VALUES (?, 'Middlemarch/later.md', 'Later', 'note', 0, 0)",
    )
    .bind(on_b)
    .execute(b.engine.storage().pool())
    .await
    .unwrap();
    sync(b, &server).await;
    sync(a, &server).await;
    assert!(
        a.engine
            .book_removal(on_a)
            .await
            .unwrap()
            .unwrap()
            .newer_work
    );
}

/// A clock set back never moves the end of a book's 30 days earlier: not by newer work, not by
/// a later removal arriving.
#[tokio::test]
async fn a_clock_set_back_never_moves_the_end_earlier() {
    let s = crate::Storage::open("sqlite::memory:").await.unwrap();
    let book = s.upsert_book(&middlemarch(), None).await.unwrap();
    s.remove_book(book, 10_000).await.unwrap();
    let end = s
        .book_removal(book, 10_000)
        .await
        .unwrap()
        .unwrap()
        .goes_after;
    s.newer_work_on(book, 5_000).await.unwrap();
    let after_work = s
        .book_removal(book, 5_000)
        .await
        .unwrap()
        .unwrap()
        .goes_after;
    assert!(after_work >= end, "{after_work} < {end}");
    sqlx::query("UPDATE books SET removed_at = 12000 WHERE id = ?")
        .bind(book)
        .execute(s.pool())
        .await
        .unwrap();
    s.settle_removals(4_000).await.unwrap();
    assert!(
        s.book_removal(book, 4_000)
            .await
            .unwrap()
            .unwrap()
            .goes_after
            >= after_work
    );
}

/// Work and the removal reaching a device in one apply. A removes Middlemarch; C, not yet aware,
/// writes a highlight or a note, `kind`, recorded `after` the removal or before it; then A, C, B
/// and A sync. Work recorded after the removal is newer work on all three; work recorded before
/// it is newer work only on A, where it arrived after the removal.
async fn work_arriving_with_the_removal(kind: &str, after: bool) {
    let (server, devices) = library(3).await;
    let (a, b, c) = (&devices[0], &devices[1], &devices[2]);
    let on_a = furnished(&server, &devices).await;
    let removed = a.engine.remove_book(on_a).await.unwrap();
    let on_c = book_on(c).await;
    let at = if after {
        removed.removed_at + 60
    } else {
        removed.removed_at - 60
    };
    let s = c.engine.storage();
    if kind == "highlight" {
        let id = s
            .insert_highlight(on_c, &passage("Written on the train."))
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE highlights SET created_at = ? WHERE id = ?")
            .bind(at)
            .bind(id)
            .execute(s.pool())
            .await
            .unwrap();
    } else {
        sqlx::query(
            "INSERT INTO notes (book_id, file_path, title, kind, created_at, last_modified)
             VALUES (?, 'Middlemarch/train.md', 'On the train', 'note', ?, ?)",
        )
        .bind(on_c)
        .bind(at)
        .bind(at)
        .execute(s.pool())
        .await
        .unwrap();
    }
    sync(a, &server).await;
    sync(c, &server).await;
    sync(b, &server).await;
    sync(a, &server).await;
    let newer = async |d: &Device| {
        d.engine
            .book_removal(book_on(d).await)
            .await
            .unwrap()
            .expect("still removed")
            .newer_work
    };
    assert!(newer(a).await, "{kind} {after}: A");
    assert_eq!(newer(b).await, after, "{kind} {after}: B");
    assert_eq!(newer(c).await, after, "{kind} {after}: C");
}

#[tokio::test]
async fn a_highlight_written_after_the_removal_is_newer_work_everywhere() {
    work_arriving_with_the_removal("highlight", true).await;
}

#[tokio::test]
async fn a_highlight_written_before_the_removal_is_newer_work_only_where_it_came_later() {
    work_arriving_with_the_removal("highlight", false).await;
}

#[tokio::test]
async fn a_note_written_after_the_removal_is_newer_work_everywhere() {
    work_arriving_with_the_removal("note", true).await;
}

#[tokio::test]
async fn a_note_written_before_the_removal_is_newer_work_only_where_it_came_later() {
    work_arriving_with_the_removal("note", false).await;
}
