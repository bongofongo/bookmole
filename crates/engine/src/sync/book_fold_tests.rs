//! The same books folded into one on several devices, either way round and in any order: one
//! row remains on every device, carrying everything each of the books carried.

use fongo_sync_sqlite::Replica;

use super::tests::{Side, count, exchange, installed_pair, outbox, settle};
use crate::book::Book;
use crate::copies::{CopyForm, LearnedFrom, NewCopy, Tenure};
use crate::storage::{Confidence, NewHighlight, NewNoteMeta, NewReadingEvent, Storage};

const DAY: i64 = 86_400;
/// 2024-10-04, midnight UTC.
const OCT_4: i64 = 20_000 * DAY;
/// The ISBN only the second book carries.
const ISBN: &str = "9780140434354";

fn felix(description: &str, isbn_13: Option<&str>) -> Book {
    Book {
        title: Some("Felix Holt".into()),
        authors: vec!["George Eliot".into()],
        description: Some(description.into()),
        isbn_13: isbn_13.map(str::to_string),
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

/// Gives `book` on `s` one of everything that can hang off a book, each told apart by `mark`: a
/// reading finished on 4 October with a highlight and a reflection, a print copy, an entry in the
/// list named "Eliot", a tag of its own and the tag both carry, a flashcard, a Goodreads id, and
/// a logged day of its own and the day both logged. The list must be there already.
async fn furnish(s: &Storage, book: i64, mark: &str, hour: i64) {
    let reading = s
        .record_reading(
            book,
            Some(OCT_4 - 9 * DAY),
            Some(OCT_4 + hour * 3_600),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    let h = s
        .insert_highlight(book, &passage(&format!("Marked on the {mark} record.")))
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE highlights SET reading_id = ? WHERE id = ?")
        .bind(reading)
        .bind(h)
        .execute(s.pool())
        .await
        .unwrap();
    let path = format!("Felix Holt/{mark}.md");
    s.insert_note(
        NewNoteMeta {
            book_id: Some(book),
            reading_id: Some(reading),
            highlight_id: None,
            page: None,
            location: None,
            file_path: &path,
            title: "Felix Holt",
            kind: "reflection",
        },
        "Esther, and what she gives up.",
        &[],
    )
    .await
    .unwrap();
    s.create_copy(&NewCopy::new(
        book,
        Some(CopyForm::Print),
        Tenure::Own,
        LearnedFrom::User,
    ))
    .await
    .unwrap();
    let list: i64 = sqlx::query_scalar("SELECT id FROM book_lists WHERE name = 'Eliot'")
        .fetch_one(s.pool())
        .await
        .unwrap();
    s.add_to_list(list, book, Some(mark)).await.unwrap();
    for (tag, source) in [(mark, "goodreads"), ("favourites", "goodreads")] {
        sqlx::query("INSERT INTO book_tags (book_id, tag, source) VALUES (?, ?, ?)")
            .bind(book)
            .bind(tag)
            .bind(source)
            .execute(s.pool())
            .await
            .unwrap();
    }
    s.insert_flashcard(book, Some(h), mark, None).await.unwrap();
    sqlx::query(
        "INSERT INTO external_ids (source, external_id, book_id, created_at)
         VALUES ('goodreads', ?, ?, 1)",
    )
    .bind(mark)
    .bind(book)
    .execute(s.pool())
    .await
    .unwrap();
    let day = |day: &str| NewReadingEvent {
        book_id: book,
        reading_id: Some(reading),
        day: day.into(),
        minutes: Some(20),
        pages: None,
        source: "local".into(),
        confidence: Confidence::Measured,
    };
    let own = format!("2024-09-{:02}", 26 + hour);
    s.record_reading_events(&[day("2024-10-03"), day(&own)])
        .await
        .unwrap();
}

/// The row on `to` that is the row `id` of `from`.
async fn same_row(from: Side<'_>, to: Side<'_>, table: &str, id: i64) -> i64 {
    let gid = from
        .0
        .gid_of(&mut from.1.pool().acquire().await.unwrap(), table, id)
        .await
        .unwrap()
        .unwrap();
    to.0.key_for_gid(&mut to.1.pool().acquire().await.unwrap(), table, gid)
        .await
        .unwrap()
        .and_then(|k| serde_json::from_str::<Vec<i64>>(&k).ok())
        .and_then(|k| k.first().copied())
        .unwrap()
}

/// What a reader sees of the library, in words, without the local ids that differ between
/// devices.
async fn seen(s: &Storage) -> Vec<String> {
    let mut seen = Vec::new();
    for sql in [
        "SELECT 'book ' || title || ' ' || COALESCE(isbn_13, '-') || ' ' || description
           FROM books",
        "SELECT 'reading ' || r.status || ' ' || r.finished_at FROM readings r
           JOIN books b ON b.id = r.book_id",
        "SELECT 'highlight ' || h.text || ' on its reading ' || (h.reading_id IS NOT NULL)
           FROM highlights h JOIN books b ON b.id = h.book_id",
        "SELECT 'note ' || n.file_path || ' ' || n.kind || ' on its reading '
                || (n.reading_id IS NOT NULL)
           FROM notes n JOIN books b ON b.id = n.book_id",
        "SELECT 'copy ' || c.form || ' ' || c.tenure FROM copies c JOIN books b ON b.id = c.book_id",
        "SELECT 'entry ' || e.position || ' ' || COALESCE(e.note, '-') FROM book_list_entries e
           JOIN books b ON b.id = e.book_id",
        "SELECT 'tag ' || t.tag FROM book_tags t JOIN books b ON b.id = t.book_id",
        "SELECT 'card ' || f.word || ' anchored ' || (f.highlight_id IS NOT NULL)
           FROM flashcards f JOIN books b ON b.id = f.book_id",
        "SELECT 'external ' || x.external_id FROM external_ids x JOIN books b ON b.id = x.book_id",
        "SELECT 'day ' || d.day || ' ' || d.minutes FROM reading_events d
           JOIN books b ON b.id = d.book_id",
    ] {
        let rows: Vec<String> = sqlx::query_scalar(sql).fetch_all(s.pool()).await.unwrap();
        seen.extend(rows);
    }
    seen.sort();
    seen
}

/// Two devices, a book without an ISBN made on one and the same book with one made on the other
/// in the same second, the second's details written later by the clock, each furnished there,
/// then exchanged: `(one, two)` on the first device and `(one, two)` on the second.
async fn two_books_on_two_devices(a: Side<'_>, b: Side<'_>) -> ((i64, i64), (i64, i64)) {
    let one =
        a.1.upsert_book(&felix("from the one", None), None)
            .await
            .unwrap();
    a.1.set_book_created_at(one, OCT_4).await.unwrap();
    // A row's fields are dated by its last write before it is sent.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let two =
        b.1.upsert_book(&felix("from the other", Some(ISBN)), None)
            .await
            .unwrap();
    b.1.set_book_created_at(two, OCT_4).await.unwrap();
    a.1.create_list("Eliot", None).await.unwrap();
    exchange(a, b).await;
    furnish(a.1, one, "one", 1).await;
    furnish(b.1, two, "two", 2).await;
    exchange(a, b).await;
    let on_b = (same_row(a, b, "books", one).await, two);
    let on_a = (one, same_row(b, a, "books", two).await);
    (on_a, on_b)
}

/// Everything both books carried, attached once to the one book that remains. "Once" for each:
/// both readings, finished the same day, stay, and are listed as possibly one read; both copies
/// stay, since copies are never folded on their own, and are listed as possibly one copy; both
/// highlights, reflections (each on its own reading), flashcards and Goodreads ids stay; the one
/// list holds the book once, the two entries' notes joined; the tag both carried is held once;
/// a day both logged from one source is held once, the remaining book's.
async fn everything_once(s: &Storage) {
    assert_eq!(count(s, "SELECT count(*) FROM books").await, 1);
    for (table, n) in [
        ("readings", 2),
        ("highlights", 2),
        ("copies", 2),
        ("book_list_entries", 1),
        ("book_tags", 3),
        ("flashcards", 2),
        ("external_ids", 2),
        ("reading_events", 3),
    ] {
        assert_eq!(
            count(
                s,
                &format!("SELECT count(*) FROM {table} WHERE book_id = (SELECT id FROM books)")
            )
            .await,
            n,
            "{table}"
        );
    }
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM notes WHERE kind = 'reflection' AND reading_id IS NOT NULL
                AND book_id = (SELECT id FROM books)"
        )
        .await,
        2
    );
    let found = s.possible_duplicates().await.unwrap();
    assert_eq!(found.readings.len(), 1, "{found:?}");
    assert_eq!(found.readings[0].reading_ids.len(), 2);
    assert_eq!(found.copies.len(), 1, "{found:?}");
    assert_eq!(found.copies[0].copy_ids.len(), 2);
    assert!(found.books.is_empty(), "{found:?}");
}

/// The fault this guards against: each device removed the row the other kept, and both books went
/// with everything they carried. Each device keeps the row it chose, and the two are one book,
/// showing at first the later-written details, the other book's. Only the device whose reader kept
/// the one book's details sees anything to write, so both end with those.
#[tokio::test]
async fn one_fold_of_books_made_on_two_devices_either_way_round_keeps_one_book_with_everything() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let ((one, two), (one_b, two_b)) = two_books_on_two_devices((&ra, &a), (&rb, &b)).await;
    let on_a = a.merge_books(two, one).await.unwrap();
    let on_b = b.merge_books(one_b, two_b).await.unwrap();
    assert_eq!(
        same_row((&ra, &a), (&rb, &b), "books", on_a.remains).await,
        on_b.remains,
        "both devices keep the same row"
    );
    exchange((&ra, &a), (&rb, &b)).await;
    let mut shown = Vec::new();
    for s in [&a, &b] {
        everything_once(s).await;
        let (isbn, description): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT isbn_13, description FROM books")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(isbn.as_deref(), Some(ISBN));
        shown.push(description.unwrap());
    }
    assert_eq!(shown, ["from the one", "from the one"]);
    assert_eq!(seen(&a).await, seen(&b).await);
}

#[tokio::test]
async fn one_fold_of_books_made_the_same_way_round_on_two_devices_keeps_one_book() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let ((one, two), (one_b, two_b)) = two_books_on_two_devices((&ra, &a), (&rb, &b)).await;
    a.merge_books(two, one).await.unwrap();
    b.merge_books(two_b, one_b).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        everything_once(s).await;
        let description: Option<String> = sqlx::query_scalar("SELECT description FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(description.as_deref(), Some("from the one"));
    }
    assert_eq!(seen(&a).await, seen(&b).await);
}

/// The other device applies the fold as ordinary edits, nothing held: the ISBN the removed row
/// held is written to the row that remains after the removal, in the order the unique index needs.
#[tokio::test]
async fn a_fold_that_moves_an_isbn_is_applied_elsewhere_with_nothing_held() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a
        .upsert_book(&felix("from the one", None), None)
        .await
        .unwrap();
    let two = a
        .upsert_book(&felix("from the other", Some(ISBN)), None)
        .await
        .unwrap();
    a.set_book_created_at(two, OCT_4 + 1).await.unwrap();
    a.set_book_created_at(one, OCT_4).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let report = a.merge_books(one, two).await.unwrap();
    assert_eq!(report.remains, one, "the older row remains");
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let (isbn, description): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT isbn_13, description FROM books")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(isbn.as_deref(), Some(ISBN));
        assert_eq!(description.as_deref(), Some("from the other"));
    }
}

/// Two books on both devices, made on the first: one, without an ISBN unless `isbn` gives one,
/// made first, and two, with [`ISBN`], furnished. Their ids on the first device and the second.
async fn one_and_two(a: Side<'_>, b: Side<'_>, isbn: Option<&str>) -> ((i64, i64), (i64, i64)) {
    let one =
        a.1.upsert_book(&felix("from the one", isbn), None)
            .await
            .unwrap();
    let two =
        a.1.upsert_book(&felix("from the other", Some(ISBN)), None)
            .await
            .unwrap();
    a.1.set_book_created_at(one, OCT_4).await.unwrap();
    a.1.set_book_created_at(two, OCT_4 + 1).await.unwrap();
    a.1.create_list("Eliot", None).await.unwrap();
    furnish(a.1, two, "two", 2).await;
    exchange(a, b).await;
    let on_b = (
        same_row(a, b, "books", one).await,
        same_row(a, b, "books", two).await,
    );
    ((one, two), on_b)
}

/// A second ISBN for the book without [`ISBN`]: two books whose ISBNs differ are two books to the
/// sync, which refuses to make them one.
const OTHER_ISBN: &str = "9780141439549";

/// While one device folds two books, the other, not yet synced, edits the book that remains and
/// the one the fold removes, and marks a passage in the one removed. Both edits and the passage
/// stay, on the one book, on both devices.
#[tokio::test]
async fn a_fold_on_one_device_while_the_other_edits_the_book_it_removes() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let ((one, two), (one_b, two_b)) = one_and_two((&ra, &a), (&rb, &b), None).await;
    assert_eq!(a.merge_books(one, two).await.unwrap().remains, one);
    edit_both_and_mark_the_removed((&b, one_b, two_b)).await;
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM books").await, 1);
        let (publisher, pages, description): (Option<String>, Option<i64>, Option<String>) =
            sqlx::query_as("SELECT publisher, page_count, description FROM books")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(
            publisher.as_deref(),
            Some("Blackwood"),
            "the edit to the row kept"
        );
        assert_eq!(pages, Some(500), "the edit to the row removed");
        assert_eq!(
            description.as_deref(),
            Some("from the other"),
            "the details kept"
        );
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM highlights WHERE text LIKE 'Marked while%'
                    AND book_id = (SELECT id FROM books)"
            )
            .await,
            1,
            "added under the row removed, and kept"
        );
        assert_eq!(count(s, "SELECT count(*) FROM highlights").await, 2);
    }
}

/// The same, where the two books carry different ISBNs: the sync refuses to make them one, so the
/// fold is a delete of the one row and edits to the other. What the other device wrote to the row
/// removed, its fields and what it added under it, goes with that row, on both devices.
#[tokio::test]
async fn a_fold_of_books_with_different_isbns_while_the_other_edits_the_book_it_removes() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let ((one, two), (one_b, two_b)) = one_and_two((&ra, &a), (&rb, &b), Some(OTHER_ISBN)).await;
    assert_eq!(a.merge_books(one, two).await.unwrap().remains, one);
    edit_both_and_mark_the_removed((&b, one_b, two_b)).await;
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM books").await, 1);
        let (publisher, pages, isbn): (Option<String>, Option<i64>, Option<String>) =
            sqlx::query_as("SELECT publisher, page_count, isbn_13 FROM books")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(
            publisher.as_deref(),
            Some("Blackwood"),
            "the edit to the row kept"
        );
        assert_eq!(pages, None, "the edit to the row removed went with it");
        assert_eq!(isbn.as_deref(), Some(ISBN), "the details kept");
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM highlights WHERE text LIKE 'Marked while%'"
            )
            .await,
            0,
            "added under the row removed, and gone with it"
        );
        assert_eq!(count(s, "SELECT count(*) FROM highlights").await, 1);
    }
}

/// On the device given: the publisher of `kept`, the page count of `removed`, and a passage in
/// `removed`.
async fn edit_both_and_mark_the_removed((s, kept, removed): (&Storage, i64, i64)) {
    for (sql, id) in [
        (
            "UPDATE books SET publisher = 'Blackwood', last_modified = last_modified + 1
              WHERE id = ?",
            kept,
        ),
        (
            "UPDATE books SET page_count = 500, last_modified = last_modified + 1 WHERE id = ?",
            removed,
        ),
    ] {
        sqlx::query(sql).bind(id).execute(s.pool()).await.unwrap();
    }
    s.insert_highlight(removed, &passage("Marked while the other device folded."))
        .await
        .unwrap();
}

/// A file and a device link on the device given, for each of `books`, told apart by index.
async fn files_and_links(s: &Storage, books: &[i64]) {
    for (n, id) in books.iter().enumerate() {
        let digit = char::from(b'1' + n as u8);
        sqlx::query(
            "INSERT INTO book_files (sha256, book_id, format, size, added_at)
             VALUES (?, ?, 'epub', 1, 1)",
        )
        .bind(digit.to_string().repeat(64))
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO device_books (partial_md5, book_id, linked_by, first_seen, last_seen)
             VALUES (?, ?, 'manual', 1, 1)",
        )
        .bind(digit.to_string().repeat(32))
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
    }
}

/// Files and device links are each device's own and never sent. A fold made on one device hands
/// those the other device holds of either book to the book that remains there.
#[tokio::test]
async fn a_fold_elsewhere_hands_this_devices_files_and_device_links_to_the_book_that_remains() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let ((one, two), (one_b, two_b)) = one_and_two((&ra, &a), (&rb, &b), None).await;
    files_and_links(&b, &[one_b, two_b]).await;
    a.merge_books(two, one).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(count(&b, "SELECT count(*) FROM books").await, 1);
    for table in ["book_files", "device_books"] {
        assert_eq!(
            count(
                &b,
                &format!("SELECT count(*) FROM {table} WHERE book_id = (SELECT id FROM books)")
            )
            .await,
            2,
            "{table}"
        );
    }
}

/// The same, where the two books carry different ISBNs and the fold is a delete: the other device
/// loses the files and device links it held of the book removed.
#[tokio::test]
async fn a_fold_elsewhere_of_books_with_different_isbns_takes_the_removed_books_files_with_it() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let ((one, two), (one_b, two_b)) = one_and_two((&ra, &a), (&rb, &b), Some(OTHER_ISBN)).await;
    files_and_links(&b, &[one_b, two_b]).await;
    assert_eq!(a.merge_books(two, one).await.unwrap().remains, one);
    exchange((&ra, &a), (&rb, &b)).await;
    for table in ["book_files", "device_books"] {
        let left: Vec<i64> = sqlx::query_scalar(&format!("SELECT book_id FROM {table}"))
            .fetch_all(b.pool())
            .await
            .unwrap();
        assert_eq!(left, [one_b], "{table}");
    }
}

/// The book kept keeps the day it was added, as it does in a library that does not sync: a
/// declared fold would otherwise show the one added later.
#[tokio::test]
async fn a_fold_keeps_the_day_the_book_kept_was_added() {
    let plain = Storage::open("sqlite::memory:").await.unwrap();
    let ((_, synced), _) = installed_pair().await;
    for s in [&plain, &synced] {
        let one = s
            .upsert_book(&felix("from the one", None), None)
            .await
            .unwrap();
        let two = s
            .upsert_book(&felix("from the other", None), None)
            .await
            .unwrap();
        s.set_book_created_at(one, OCT_4).await.unwrap();
        s.set_book_created_at(two, OCT_4 + DAY).await.unwrap();
        assert_eq!(s.merge_books(two, one).await.unwrap().remains, one);
        let created: i64 = sqlx::query_scalar("SELECT created_at FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(created, OCT_4);
    }
}

/// An open that could not resume change capture leaves it suspended. A fold then is a delete and
/// edits, as in a library that does not sync, sent once capture resumes.
#[tokio::test]
async fn a_fold_while_capture_is_suspended_folds_by_delete() {
    let ((ra, a), _) = installed_pair().await;
    let one = a
        .upsert_book(&felix("from the one", None), None)
        .await
        .unwrap();
    let two = a
        .upsert_book(&felix("from the other", None), None)
        .await
        .unwrap();
    a.insert_highlight(two, &passage("Marked before the fold."))
        .await
        .unwrap();
    ra.suspend(&mut a.pool().acquire().await.unwrap())
        .await
        .unwrap();
    let remains = a.merge_books(two, one).await.unwrap().remains;
    assert_eq!(count(&a, "SELECT count(*) FROM books").await, 1);
    assert_eq!(
        count(
            &a,
            &format!("SELECT count(*) FROM highlights WHERE book_id = {remains}")
        )
        .await,
        1
    );
}

/// Two books on both devices, the second's details written later by the clock; folded on the first
/// keeping the first's details, while the second device, not yet synced, edits the first's
/// description before the fold (`before`) or after it. The fold's choice is written as new, so it
/// beats the edit made before it, which has to be made again; the edit made after it stands.
async fn an_edit_elsewhere_to_the_book_kept(before: bool) -> Vec<String> {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a
        .upsert_book(&felix("from the one", None), None)
        .await
        .unwrap();
    a.set_book_created_at(one, OCT_4).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let two = a
        .upsert_book(&felix("from the other", None), None)
        .await
        .unwrap();
    a.set_book_created_at(two, OCT_4 + 1).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let one_b = same_row((&ra, &a), (&rb, &b), "books", one).await;
    let edit = async {
        sqlx::query(
            "UPDATE books SET description = 'edited elsewhere', last_modified = last_modified + 1
              WHERE id = ?",
        )
        .bind(one_b)
        .execute(b.pool())
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    if before {
        edit.await;
        assert_eq!(a.merge_books(two, one).await.unwrap().remains, one);
    } else {
        assert_eq!(a.merge_books(two, one).await.unwrap().remains, one);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        edit.await;
    }
    exchange((&ra, &a), (&rb, &b)).await;
    let mut shown = Vec::new();
    for s in [&a, &b] {
        shown.push(
            sqlx::query_scalar("SELECT description FROM books")
                .fetch_one(s.pool())
                .await
                .unwrap(),
        );
    }
    shown
}

#[tokio::test]
async fn a_fold_beats_an_edit_to_the_book_kept_made_elsewhere_before_it() {
    assert_eq!(
        an_edit_elsewhere_to_the_book_kept(true).await,
        ["from the one", "from the one"]
    );
}

#[tokio::test]
async fn an_edit_to_the_book_kept_made_elsewhere_after_a_fold_stands() {
    assert_eq!(
        an_edit_elsewhere_to_the_book_kept(false).await,
        ["edited elsewhere", "edited elsewhere"]
    );
}

/// Two books alike on both devices, an open reading made at `here` (unix seconds) on the book
/// `on_one` says (else the other) on both, and the second device, not yet synced, opens one made
/// at `there` on the other book; then the first device folds the two books. Each device ends with
/// one book, nothing held, and the same two readings, the one made last open and the other put
/// down. Run over several pairs of libraries, since which row the second device keeps follows the
/// ids sync gives the books.
async fn open_readings_meeting_in_a_fold(on_one: bool, here: i64, there: i64) {
    for _ in 0..6 {
        let ((ra, a), (rb, b)) = installed_pair().await;
        let one = a
            .upsert_book(&felix("from the one", None), None)
            .await
            .unwrap();
        a.set_book_created_at(one, OCT_4).await.unwrap();
        let two = a
            .upsert_book(&felix("from the other", None), None)
            .await
            .unwrap();
        a.set_book_created_at(two, OCT_4 + 1).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        let (one_b, two_b) = (
            same_row((&ra, &a), (&rb, &b), "books", one).await,
            same_row((&ra, &a), (&rb, &b), "books", two).await,
        );
        let (mine, theirs) = if on_one { (one, two_b) } else { (two, one_b) };
        let r = a
            .record_reading(mine, Some(OCT_4), None, "reading", "manual")
            .await
            .unwrap();
        made_at(&a, r, here).await;
        exchange((&ra, &a), (&rb, &b)).await;
        let r = b
            .record_reading(theirs, Some(OCT_4 + DAY), None, "reading", "manual")
            .await
            .unwrap();
        made_at(&b, r, there).await;
        assert_eq!(a.merge_books(two, one).await.unwrap().remains, one);
        let held = settle((&ra, &a), (&rb, &b)).await;
        assert!(held.is_empty(), "{held:?}");
        let (older, newer) = (here.min(there), here.max(there));
        for s in [&a, &b] {
            assert_eq!(count(s, "SELECT count(*) FROM books").await, 1);
            let readings: Vec<(i64, String)> = sqlx::query_as(
                "SELECT created_at, status FROM readings
                  WHERE book_id = (SELECT id FROM books) ORDER BY created_at",
            )
            .fetch_all(s.pool())
            .await
            .unwrap();
            assert_eq!(
                readings,
                [
                    (older, "abandoned".to_string()),
                    (newer, "reading".to_string())
                ]
            );
        }
    }
}

async fn made_at(s: &Storage, reading: i64, at: i64) {
    sqlx::query("UPDATE readings SET created_at = ? WHERE id = ?")
        .bind(at)
        .bind(reading)
        .execute(s.pool())
        .await
        .unwrap();
}

/// The fault this guards against: an older reading opened elsewhere on the book folded away, or
/// on the book kept while the open one was on the book folded away, waited on both devices for
/// ever, and the book's two rows with it.
#[tokio::test]
async fn an_older_reading_opened_elsewhere_on_either_book_of_a_fold_is_put_down() {
    open_readings_meeting_in_a_fold(true, 2_000, 1_000).await;
    open_readings_meeting_in_a_fold(false, 2_000, 1_000).await;
}

#[tokio::test]
async fn a_newer_reading_opened_elsewhere_on_either_book_of_a_fold_puts_the_other_down() {
    open_readings_meeting_in_a_fold(true, 2_000, 3_000).await;
    open_readings_meeting_in_a_fold(false, 2_000, 3_000).await;
}

/// Three books alike, `[x, y, z]`, made and furnished on the first of `sides` and sent to all.
async fn three_on(sides: &[Side<'_>]) -> [[i64; 3]; 3] {
    let s = sides[0].1;
    s.create_list("Eliot", None).await.unwrap();
    let mut made = [0; 3];
    for (i, mark) in ["x", "y", "z"].into_iter().enumerate() {
        let id = s
            .upsert_book(&felix(&format!("from {mark}"), None), None)
            .await
            .unwrap();
        s.set_book_created_at(id, OCT_4 + i as i64).await.unwrap();
        furnish(s, id, mark, i as i64).await;
        made[i] = id;
    }
    everywhere(sides).await;
    let mut ids = [[0; 3]; 3];
    for (d, side) in sides.iter().enumerate() {
        for (m, id) in made.iter().enumerate() {
            ids[d][m] = if d == 0 {
                *id
            } else {
                same_row(sides[0], *side, "books", *id).await
            };
        }
    }
    ids
}

/// Everything three books carried, on the one book left.
async fn one_book_with_everything_of_three(s: &Storage) {
    assert_eq!(count(s, "SELECT count(*) FROM books").await, 1);
    for table in [
        "readings",
        "highlights",
        "copies",
        "flashcards",
        "external_ids",
    ] {
        assert_eq!(
            count(
                s,
                &format!("SELECT count(*) FROM {table} WHERE book_id = (SELECT id FROM books)")
            )
            .await,
            3,
            "{table}"
        );
    }
    assert_eq!(
        count(
            s,
            "SELECT count(*) FROM notes WHERE kind = 'reflection'
                AND book_id = (SELECT id FROM books)"
        )
        .await,
        3
    );
}

/// One device folds x into y and the other, before they sync, y into z: the two folds share y, and
/// all three books become one on both, with everything each carried.
#[tokio::test]
async fn folds_of_overlapping_pairs_on_two_devices_join_all_three_books() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let sides: [Side<'_>; 2] = [(&ra, &a), (&rb, &b)];
    let ids = three_on(&sides).await;
    a.merge_books(ids[0][0], ids[0][1]).await.unwrap();
    b.merge_books(ids[1][2], ids[1][1]).await.unwrap();
    everywhere(&sides).await;
    for side in sides {
        one_book_with_everything_of_three(side.1).await;
    }
    assert_eq!(seen(&a).await, seen(&b).await);
}

/// Three devices: the first folds x into y, the second y into z, and the third, which has heard
/// of neither, marks a passage in x and edits z's description. One book on all three, with all of
/// it.
#[tokio::test]
async fn overlapping_folds_and_work_added_meanwhile_meet_in_one_book_on_three_devices() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let (rc, c) = third().await;
    let sides: [Side<'_>; 3] = [(&ra, &a), (&rb, &b), (&rc, &c)];
    let ids = three_on(&sides).await;
    a.merge_books(ids[0][0], ids[0][1]).await.unwrap();
    b.merge_books(ids[1][1], ids[1][2]).await.unwrap();
    c.insert_highlight(ids[2][0], &passage("Marked on the third device."))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE books SET description = 'from the third', last_modified = last_modified + 1
          WHERE id = ?",
    )
    .bind(ids[2][2])
    .execute(c.pool())
    .await
    .unwrap();
    everywhere(&sides).await;
    let first = seen(&a).await;
    for side in sides {
        let s = side.1;
        assert_eq!(count(s, "SELECT count(*) FROM books").await, 1);
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM highlights WHERE book_id = (SELECT id FROM books)"
            )
            .await,
            4
        );
        let description: Option<String> = sqlx::query_scalar("SELECT description FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(description.as_deref(), Some("from the third"));
        assert_eq!(seen(s).await, first);
    }
}

/// Hands what each device wrote to every other, as a server would, until none has anything to
/// send; nothing may be held. Unlike [`exchange`], a device may send back what it derived from
/// what it received: with three, the one that first sees two others' rating scales joins them.
async fn everywhere(sides: &[Side<'_>]) {
    for _ in 0..6 {
        let mut moved = false;
        for (i, from) in sides.iter().enumerate() {
            let out = outbox(*from).await;
            if out.changes.is_empty() {
                continue;
            }
            moved = true;
            for (j, to) in sides.iter().enumerate() {
                if i != j {
                    let received = super::receive(to.1, to.0, &out.changes).await.unwrap();
                    assert!(
                        received.applied.held.is_empty(),
                        "{:?}",
                        received.applied.held
                    );
                }
            }
            let mut conn = from.1.pool().acquire().await.unwrap();
            from.0.acknowledge(&mut conn, out.through).await.unwrap();
        }
        if !moved {
            return;
        }
    }
    panic!("the libraries kept sending changes");
}

async fn third() -> (Replica, Storage) {
    let s = Storage::open("sqlite::memory:").await.unwrap();
    let r = super::replica().unwrap();
    r.install(&mut s.pool().acquire().await.unwrap())
        .await
        .unwrap();
    (r, s)
}

/// Three copies of one book made on three devices, folded pairwise on each in a different order
/// and with different details kept: every device ends with one book, the oldest row, carrying all
/// three readings, highlights, reflections and copies, and all three agree on its details.
#[tokio::test]
async fn three_devices_folding_a_triple_in_different_orders_agree_on_one_book() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let (rc, c) = third().await;
    let sides: [Side<'_>; 3] = [(&ra, &a), (&rb, &b), (&rc, &c)];
    a.create_list("Eliot", None).await.unwrap();
    everywhere(&sides).await;
    let mut made = Vec::new();
    for (i, (side, mark)) in sides.iter().zip(["x", "y", "z"]).enumerate() {
        let id = side
            .1
            .upsert_book(&felix(&format!("from {mark}"), None), None)
            .await
            .unwrap();
        side.1.set_book_created_at(id, OCT_4).await.unwrap();
        furnish(side.1, id, mark, i as i64).await;
        made.push((*side, id));
    }
    everywhere(&sides).await;
    let mut ids = [[0i64; 3]; 3];
    for (d, side) in sides.iter().enumerate() {
        for (m, (from, id)) in made.iter().enumerate() {
            ids[d][m] = if std::ptr::eq(from.1, side.1) {
                *id
            } else {
                same_row(*from, *side, "books", *id).await
            };
        }
    }
    // Device by device: two folds as (duplicate, keep), by index into x, y, z, the second naming
    // whatever the first left of its pair.
    let plans = [[(1, 0), (2, 0)], [(2, 1), (0, 1)], [(0, 2), (1, 2)]];
    for (d, plan) in plans.iter().enumerate() {
        let [(dup, keep), (dup2, keep2)] = *plan;
        let left = sides[d]
            .1
            .merge_books(ids[d][dup], ids[d][keep])
            .await
            .unwrap()
            .remains;
        let keep2 = if keep2 == keep || keep2 == dup {
            left
        } else {
            ids[d][keep2]
        };
        let dup2 = if dup2 == keep || dup2 == dup {
            left
        } else {
            ids[d][dup2]
        };
        sides[d].1.merge_books(dup2, keep2).await.unwrap();
    }
    everywhere(&sides).await;
    let first = seen(&a).await;
    for side in sides {
        let s = side.1;
        assert_eq!(count(s, "SELECT count(*) FROM books").await, 1);
        for table in [
            "readings",
            "highlights",
            "copies",
            "flashcards",
            "external_ids",
        ] {
            assert_eq!(
                count(
                    s,
                    &format!("SELECT count(*) FROM {table} WHERE book_id = (SELECT id FROM books)")
                )
                .await,
                3,
                "{table}"
            );
        }
        assert_eq!(
            count(s, "SELECT count(*) FROM notes WHERE kind = 'reflection'").await,
            3
        );
        assert_eq!(seen(s).await, first);
    }
}
