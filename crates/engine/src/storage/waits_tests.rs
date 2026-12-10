//! A write that reads first, made while another connection holds the write lock, waits for it
//! and then succeeds. SQLite calls no busy handler when a transaction that has read asks to
//! write, so such a transaction must take the write lock when it begins.

use std::future::Future;
use std::time::{Duration, Instant};

use sqlx::Connection;

use super::Storage;
use crate::Book;
use crate::copies::{LearnedFrom, NewCopy, Tenure};
use crate::error::Result;

const HELD: Duration = Duration::from_millis(300);

async fn file_storage() -> (tempfile::TempDir, String, Storage) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let storage = Storage::open(&url).await.unwrap();
    (dir, url, storage)
}

fn book(title: &str, id: Option<i64>, isbn_13: Option<&str>) -> Book {
    Book {
        id,
        title: Some(title.into()),
        isbn_13: isbn_13.map(Into::into),
        ..Default::default()
    }
}

/// Runs `write` while another connection on `url` holds the write lock for [`HELD`]; panics
/// unless it succeeds, and only once the lock is let go.
async fn waits<T: std::fmt::Debug>(
    url: &str,
    what: &str,
    write: impl Future<Output = Result<T>>,
) -> T {
    let (written, took) = while_held(url, write).await;
    let written = written.unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(took >= HELD, "{what} did not wait: {took:?}");
    written
}

/// What `write` answered while another connection on `url` held the write lock for [`HELD`],
/// and how long after the lock was taken.
async fn while_held<T>(url: &str, write: impl Future<Output = Result<T>>) -> (Result<T>, Duration) {
    let mut other = sqlx::SqliteConnection::connect(url).await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut other)
        .await
        .unwrap();
    let began = Instant::now();
    let holder = async {
        tokio::time::sleep(HELD).await;
        sqlx::query("COMMIT").execute(&mut other).await.unwrap();
    };
    let writer = async {
        let written = write.await;
        (written, began.elapsed())
    };
    let ((written, took), ()) = tokio::join!(writer, holder);
    (written, took)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_of_a_book_waits_for_another_writer() {
    let (_dir, url, s) = file_storage().await;
    let stored = s
        .save_book_attributed(&book("Middlemarch", None, None), &[])
        .await
        .unwrap();
    let mut sent = s.get_book(stored).await.unwrap().unwrap();
    sent.page_count = Some(880);
    let by_id = waits(&url, "a save by id", s.save_book_attributed(&sent, &[])).await;
    assert_eq!(by_id, stored);
    let by_isbn = waits(
        &url,
        "a save with an ISBN",
        s.save_book_attributed(&book("Romola", None, Some("9780140434705")), &[]),
    )
    .await;
    assert_ne!(by_isbn, stored);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_book_saved_with_its_first_copy_waits_for_another_writer() {
    let (_dir, url, s) = file_storage().await;
    let first_copy = |id| NewCopy::new(id, None, Tenure::Unrecorded, LearnedFrom::User);
    let id = waits(
        &url,
        "a save with a first copy",
        s.upsert_book_with_first_copy(
            &book("Middlemarch", None, Some("9780141439549")),
            &[],
            first_copy,
        ),
    )
    .await;
    assert_eq!(s.copies_for_book(id).await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_noted_for_the_kernel_wait_for_another_writer() {
    use fongo_sync_client::protocol::{ContentHash, FileRef, LibraryId};
    use fongo_sync_client::sqlite::FileChanges;

    let (_dir, url, s) = file_storage().await;
    let library = LibraryId([7; 16]);
    let file = |n: u8| {
        let mut changes = FileChanges::default();
        changes.automatic.push(FileRef {
            hash: ContentHash([n; 32]),
            size: 10,
        });
        changes
    };
    let mut conn = s.pool().acquire().await.unwrap();
    crate::sync::note_files(&mut conn, library, &file(1), 1)
        .await
        .unwrap();
    waits(
        &url,
        "files noted",
        crate::sync::note_files(&mut conn, library, &file(2), 2),
    )
    .await;
}

/// Holds every connection of the pool once each is back in it, so the next write opens a new one.
/// A connection that has not used a search index yet, as each the pool opens, connects the index
/// at its first statement on a table the index follows, and the index reads its settings then.
async fn every_connection_held(s: &Storage) -> Vec<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
    for _ in 0..1000 {
        if s.pool().num_idle() as u32 == s.pool().size() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let mut held = Vec::new();
    for _ in 0..s.pool().size() {
        held.push(s.pool().acquire().await.unwrap());
    }
    held
}

/// A book saved on a new connection: begun deferred, it read before it wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_book_saved_on_a_new_connection_waits_for_another_writer() {
    let (_dir, url, s) = file_storage().await;
    let _held = every_connection_held(&s).await;
    waits(
        &url,
        "a save",
        s.upsert_book(&book("Middlemarch", None, None), None),
    )
    .await;
}

/// A book enriched on a new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_book_enriched_on_a_new_connection_waits_for_another_writer() {
    let (_dir, url, s) = file_storage().await;
    let id = s
        .upsert_book(&book("Middlemarch", None, None), None)
        .await
        .unwrap();
    let _held = every_connection_held(&s).await;
    let fuller = book("Middlemarch: A Study of Provincial Life", None, None);
    waits(
        &url,
        "an enrichment",
        s.enrich_book(id, &fuller, Some(super::Source::User)),
    )
    .await;
    let title = s.get_book(id).await.unwrap().and_then(|b| b.title);
    assert_eq!(
        title.as_deref(),
        Some("Middlemarch: A Study of Provincial Life")
    );
}

/// A note's body indexed again on a new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_note_indexed_on_a_new_connection_waits_for_another_writer() {
    let (_dir, url, s) = file_storage().await;
    let note = s
        .insert_note(
            super::NewNoteMeta {
                book_id: None,
                reading_id: None,
                highlight_id: None,
                page: None,
                location: None,
                file_path: "Middlemarch/Prelude.md",
                title: "Prelude",
                kind: "note",
            },
            "Saint Theresa.",
            &[],
        )
        .await
        .unwrap();
    let _held = every_connection_held(&s).await;
    waits(
        &url,
        "a note indexed again",
        s.refresh_note_body(note, "Prelude", "Saint Theresa, and the many Theresas."),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_readers_writes_that_read_first_wait_for_another_writer() {
    let (_dir, url, s) = file_storage().await;
    let middlemarch = s
        .upsert_book(&book("Middlemarch", None, None), None)
        .await
        .unwrap();
    let list = s.create_list("To read", None).await.unwrap();
    waits(
        &url,
        "adding to a list",
        s.add_to_list(list.id, middlemarch, None),
    )
    .await;
    waits(
        &url,
        "giving an identifier",
        s.link_item_identifier(middlemarch, "doi", "10.1000/182", super::Source::User),
    )
    .await;
    let note = waits(
        &url,
        "writing a note",
        s.insert_note(
            super::NewNoteMeta {
                book_id: Some(middlemarch),
                reading_id: None,
                highlight_id: None,
                page: None,
                location: None,
                file_path: "Middlemarch/Prelude.md",
                title: "Prelude",
                kind: "note",
            },
            "Saint Theresa.",
            &[],
        ),
    )
    .await;
    waits(&url, "deleting a note", s.delete_note(note)).await;
    let prelude = s
        .upsert_book(&book("Middlemarch: Prelude", None, None), None)
        .await
        .unwrap();
    let part = |source| s.set_part_of(prelude, middlemarch, Some(0), None, source);
    assert!(waits(&url, "making a part", part(super::Source::User)).await);
    assert!(
        waits(
            &url,
            "taking a part back",
            s.remove_part_of(prelude, middlemarch)
        )
        .await
    );
    assert!(waits(&url, "removing a book", s.remove_book(middlemarch, 1_000)).await);
}

type Write<'a> = std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

fn write<'a, T>(write: impl Future<Output = Result<T>> + Send + 'a) -> Write<'a> {
    Box::pin(async move { write.await.map(|_| ()) })
}

/// Every other write that reads before it writes, each run while another connection holds the
/// write lock: each waits for the lock and is not refused for it. Some find nothing to change
/// here and say so; what is asked of each is that it waited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_write_that_reads_first_waits_for_another_writer() {
    use crate::copies::{NewPlace, PlaceKind};

    let (_dir, url, s) = file_storage().await;
    let book_id = s
        .upsert_book(&book("Middlemarch", None, None), None)
        .await
        .unwrap();
    let list = s.create_list("To read", None).await.unwrap().id;
    s.add_to_list(list, book_id, None).await.unwrap();
    let copy = s
        .create_copy(&NewCopy::new(
            book_id,
            None,
            Tenure::Unrecorded,
            LearnedFrom::User,
        ))
        .await
        .unwrap()
        .id;
    let fuller = Book {
        page_count: Some(880),
        ..book("Middlemarch", None, None)
    };
    let shelf = NewPlace::new(PlaceKind::Path, "/library/Middlemarch.epub");
    let moved = NewPlace::new(PlaceKind::Path, "/library/George Eliot/Middlemarch.epub");
    let stale = [shelf.reference.clone()];
    let cases: Vec<(&str, Write)> = vec![
        ("filling a book", write(s.fill_book(book_id, &fuller, None))),
        (
            "refreshing sort keys",
            write(s.refresh_sort_keys_of(book_id)),
        ),
        (
            "settling declined covers",
            write(s.settle_declined_covers(&[])),
        ),
        ("attaching a place", write(s.attach_place(copy, &shelf))),
        (
            "setting a place's files",
            write(s.set_place_files(PlaceKind::Path, &shelf.reference, &[])),
        ),
        (
            "moving a path place",
            write(s.relocate_path_place(copy, &moved, &stale)),
        ),
        ("moving in a list", write(s.move_in_list(list, book_id, 0))),
        (
            "noting in a list",
            write(s.set_list_note(list, book_id, Some("Prelude first"))),
        ),
        (
            "removing from a list",
            write(s.remove_from_list(list, book_id)),
        ),
        (
            "a rating scale",
            write(s.put_rating_scale("tenths", 0.0, 10.0, 0.5)),
        ),
        ("refilling reading days", write(s.refill_reading_events())),
        (
            "reading days from highlights",
            write(s.fill_events_from_highlights()),
        ),
        ("reading days from notes", write(s.fill_events_from_notes())),
        (
            "reading days from readings",
            write(s.fill_events_from_readings()),
        ),
        (
            "recording reading days",
            write(s.record_reading_events(&[])),
        ),
        (
            "promoting an alternative",
            write(s.promote_annotation_alternative(1, "Prelude")),
        ),
        (
            "removing an alternative",
            write(s.remove_annotation_alternative(1, "Prelude")),
        ),
        (
            "removing an imported highlight",
            write(s.remove_imported_highlight_row(1)),
        ),
        (
            "finishing a move in the store",
            write(s.finish_store_move(1)),
        ),
        ("removing a book for good", write(s.delete_book(book_id))),
    ];
    let mut refused = Vec::new();
    for (what, write) in cases {
        match while_held(&url, write).await {
            (Err(e), _) if e.to_string().contains("locked") => refused.push(format!("{what}: {e}")),
            (_, took) if took < HELD => refused.push(format!("{what} did not wait: {took:?}")),
            _ => {}
        }
    }
    assert!(refused.is_empty(), "{refused:#?}");
}

/// An import's highlights, written and removed in batches, wait for another writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imports_highlights_wait_for_another_writer() {
    use crate::highlight_origin::{HighlightOrigin, ImportedHighlight, ImportedOutcome};

    let (_dir, url, s) = file_storage().await;
    let middlemarch = s
        .upsert_book(&book("Middlemarch", None, None), None)
        .await
        .unwrap();
    let marks = [ImportedHighlight::new(
        HighlightOrigin::Preview,
        "prelude",
        "Who that cares much to know the history of man",
    )];
    let answers = waits(
        &url,
        "writing an import's highlights",
        s.upsert_imported_highlights(middlemarch, &marks),
    )
    .await;
    let [Ok(ImportedOutcome::Inserted(id))] = answers[..] else {
        panic!("{answers:?}");
    };
    let removed = waits(
        &url,
        "removing an import's highlights",
        s.remove_imported_highlight_rows(&[id]),
    )
    .await;
    assert_eq!(removed, [true]);
}

/// A writer that waits as a sync does, one second in SQLite's busy handler and no more, gets the
/// write lock every time it asks while a long import writes: the import leaves the lock free
/// often enough, whether it writes one book's many highlights or many books' few, and however long
/// its transactions' highlights take to write.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_writer_that_waits_as_a_sync_does_gets_in_during_a_long_import() {
    a_writer_that_waits_as_a_sync_does_gets_in(10_000, None, Importers::One).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_writer_that_waits_as_a_sync_does_gets_in_during_an_import_of_many_books() {
    a_writer_that_waits_as_a_sync_does_gets_in(50, None, Importers::One).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_writer_that_waits_as_a_sync_does_gets_in_whatever_a_transaction_may_hold() {
    a_writer_that_waits_as_a_sync_does_gets_in(10_000, Some(10_000), Importers::One).await;
}

/// Two imports at once take turns, the second saying it waits, and leave the lock as free as one
/// does: each would otherwise take the lock in the other's pause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_that_waits_as_a_sync_does_gets_in_during_two_imports_at_once() {
    a_writer_that_waits_as_a_sync_does_gets_in(5_000, None, Importers::TwoInOne).await;
}

/// As two imports at once, each from a library opened on its own, as two processes open it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_that_waits_as_a_sync_does_gets_in_during_two_imports_from_two_processes() {
    a_writer_that_waits_as_a_sync_does_gets_in(5_000, None, Importers::TwoApart).await;
}

/// How many imports write at once, and whether each has the library open on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Importers {
    One,
    TwoInOne,
    TwoApart,
}

/// 10,000 highlights of each import imported `each` at a time, as an import of books of `each`
/// highlights does, with transactions that may take `batch` highlights where it is given.
async fn a_writer_that_waits_as_a_sync_does_gets_in(
    each: usize,
    batch: Option<usize>,
    importers: Importers,
) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use sqlx::ConnectOptions;

    use crate::highlight_origin::{HighlightOrigin, ImportedHighlight};

    let (_dir, url, s) = file_storage().await;
    let other = match importers {
        Importers::One => None,
        Importers::TwoInOne => Some(s.clone()),
        Importers::TwoApart => Some(Storage::open(&url).await.unwrap()),
    };
    let libraries: Vec<&Storage> = std::iter::once(&s).chain(other.as_ref()).collect();
    for library in &libraries {
        library.import_pace().batch = batch;
    }
    let mut books = Vec::new();
    for title in ["Middlemarch", "Romola"].iter().take(libraries.len()) {
        books.push(s.upsert_book(&book(title, None, None), None).await.unwrap());
    }
    let marks: Vec<ImportedHighlight> = (0..10_000)
        .map(|i| {
            let mut h = ImportedHighlight::new(
                HighlightOrigin::Preview,
                format!("mark {i}"),
                format!("Passage {i}: who that cares much to know the history of man"),
            );
            h.page = Some(i);
            h
        })
        .collect();
    let running = AtomicUsize::new(libraries.len());
    let saw_waiting = AtomicBool::new(false);
    let writer = async {
        let mut conn = (*s.pool().connect_options())
            .clone()
            .busy_timeout(Duration::from_secs(1))
            .connect()
            .await
            .unwrap();
        let mut asked = Vec::new();
        tokio::time::sleep(Duration::from_millis(100)).await;
        while running.load(Ordering::SeqCst) > 0 {
            if libraries.iter().any(|l| l.import_waiting()) {
                saw_waiting.store(true, Ordering::SeqCst);
            }
            let began = Instant::now();
            let wrote = async {
                let mut tx = conn.begin().await?;
                sqlx::query("UPDATE books SET id = id WHERE id = -1")
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await
            }
            .await;
            asked.push((wrote.map_err(|e| e.to_string()), began.elapsed()));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        asked
    };
    let imports = futures::future::join_all(
        libraries
            .iter()
            .zip(&books)
            .map(|(library, &book)| import_all(library, book, &marks, each, &running)),
    );
    let (imported, asked) = tokio::join!(imports, writer);
    assert_eq!(imported, vec![marks.len(); libraries.len()]);
    assert!(asked.len() >= 3, "the import ended too soon: {asked:?}");
    let refused: Vec<_> = asked.iter().filter(|(wrote, _)| wrote.is_err()).collect();
    assert!(refused.is_empty(), "{refused:?} of {}", asked.len());
    assert_eq!(
        saw_waiting.load(Ordering::SeqCst),
        importers != Importers::One
    );
}

/// Imports `marks` into `book`, `each` at a time, counting `running` down once done.
async fn import_all(
    library: &Storage,
    book: i64,
    marks: &[crate::highlight_origin::ImportedHighlight],
    each: usize,
    running: &std::sync::atomic::AtomicUsize,
) -> usize {
    let mut answered = 0;
    for some in marks.chunks(each) {
        answered += library
            .upsert_imported_highlights(book, some)
            .await
            .unwrap()
            .len();
    }
    running.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    answered
}

/// An import's transaction that finds the database held past the busy timeout waits for it
/// again, saying so, and its highlights are written once the lock is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_waits_for_a_lock_held_past_the_busy_timeout() {
    use sqlx::ConnectOptions;

    use crate::highlight_origin::{HighlightOrigin, ImportedHighlight, ImportedOutcome};

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let s = Storage::open_waiting(&url, None, Duration::from_millis(100))
        .await
        .unwrap();
    let middlemarch = s
        .upsert_book(&book("Middlemarch", None, None), None)
        .await
        .unwrap();
    let mut holder = (*s.pool().connect_options())
        .clone()
        .connect()
        .await
        .unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut holder)
        .await
        .unwrap();
    let marks = [ImportedHighlight::new(
        HighlightOrigin::Preview,
        "prelude",
        "Who that cares much to know the history of man",
    )];
    let import = s.upsert_imported_highlights(middlemarch, &marks);
    let hold = async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let waiting = s.import_waiting();
        sqlx::query("COMMIT").execute(&mut holder).await.unwrap();
        waiting
    };
    let (answers, waiting) = tokio::join!(import, hold);
    assert!(waiting);
    assert!(
        matches!(answers.unwrap()[..], [Ok(ImportedOutcome::Inserted(_))]),
        "the import failed or wrote nothing"
    );
    assert!(!s.import_waiting());
}

/// A book removed for good while its import pauses: the highlights of it not yet written are
/// counted as skipped because it was removed, and the import goes on with the next book.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn an_import_goes_on_past_a_book_removed_while_it_pauses() {
    use std::fmt::Write as _;

    use crate::DiagnosticKind;

    let (dir, _url, s) = file_storage().await;
    s.import_pace().batch = Some(50);
    let mut ids = Vec::new();
    for title in ["Middlemarch", "Romola"] {
        let mut b = book(title, None, None);
        b.authors = vec!["George Eliot".into()];
        ids.push(s.upsert_book(&b, None).await.unwrap());
    }
    let mut text = String::new();
    for (title, n) in [("Middlemarch", 4_000), ("Romola", 3)] {
        for i in 0..n {
            write!(
                text,
                "{title} (George Eliot)\n- Your Highlight on page {} | Location {}-{} | Added on \
                 Monday, March 3, 2025 10:15:22 AM\n\nPassage {i} of {title}: who that cares much \
                 to know the history of man\n==========\n",
                i / 10 + 1,
                i * 10 + 1,
                i * 10 + 4
            )
            .unwrap();
        }
    }
    let path = dir.path().join("My Clippings.txt");
    std::fs::write(&path, text).unwrap();
    let import = crate::kindle_clippings::import_kindle_clippings(&s, &path, false);
    let remove = async {
        loop {
            let written: i64 =
                sqlx::query_scalar("SELECT count(*) FROM highlights WHERE book_id = ?")
                    .bind(ids[0])
                    .fetch_one(s.pool())
                    .await
                    .unwrap();
            if written > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        s.delete_book(ids[0]).await.unwrap();
    };
    let (report, ()) = tokio::join!(import, remove);
    let report = report.unwrap();
    let skipped = report
        .summary
        .diagnostics
        .iter()
        .find_map(|d| match d.kind {
            DiagnosticKind::BookRemovedWhileImporting {
                book_id, skipped, ..
            } if book_id == ids[0] => Some(skipped),
            _ => None,
        });
    assert!(
        skipped.is_some_and(|n| n > 0 && n < 4_000),
        "{:?}",
        report.summary.diagnostics
    );
    let romola: i64 = sqlx::query_scalar("SELECT count(*) FROM highlights WHERE book_id = ?")
        .bind(ids[1])
        .fetch_one(s.pool())
        .await
        .unwrap();
    assert_eq!(romola, 3);
}
