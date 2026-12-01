//! Every place that leaves a book in Recently deleted out, one row each: the book shows there,
//! is gone once removed, and is back once restored.

use crate::config::EngineConfig;
use crate::lists::{EntryShow, EntrySort, ListSort};
use crate::storage::{
    DayRange, DuplicateKind, MomentKind, NewHighlight, NewReadingEvent, ReadingFilter, ReadingQuery,
};
use crate::{Book, BookFilter, BookQuery, Engine};

/// 2020-01-01, when the books were added.
const ADDED: i64 = 1_577_836_800;
const DAY: i64 = 86_400;

struct Library {
    _dir: tempfile::TempDir,
    e: Engine,
    /// Middlemarch: a reading, days read, a highlight, a card, a copy, a list place, a tag.
    m: i64,
    /// Romola, on the same list, read on the same day as Middlemarch.
    r: i64,
    /// Two books with no ISBN that look alike.
    d1: i64,
    d2: i64,
    /// Felix Holt: on the list with no copy, so not in the library.
    f: i64,
    list: i64,
}

fn passage(text: &str, when: &str) -> NewHighlight {
    NewHighlight {
        text: text.into(),
        chapter: None,
        page: None,
        pos0: None,
        pos1: None,
        ko_datetime: Some(when.into()),
        ko_datetime_updated: None,
        color: None,
        note: None,
        source: "manual".into(),
    }
}

async fn library() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(EngineConfig::rooted_at(dir.path()))
        .await
        .unwrap();
    let s = e.storage();
    let save = async |title: &str, isbn: Option<&str>| {
        e.save_book(&Book {
            title: Some(title.into()),
            authors: vec!["George Eliot".into()],
            isbn_13: isbn.map(Into::into),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap()
    };
    let m = save("Middlemarch", Some("9780141439549")).await;
    let r = save("Romola", Some("9780140434705")).await;
    let d1 = save("Daniel Deronda", None).await;
    let d2 = save("Daniel Deronda", None).await;
    let f = save("Felix Holt", Some("9780140434354")).await;
    s.set_book_created_at(f, ADDED).await.unwrap();
    for b in [m, r, d1, d2] {
        s.set_book_created_at(b, ADDED).await.unwrap();
        e.ensure_unrecorded_copy(b).await.unwrap();
    }
    s.set_moment_epoch(0).await.unwrap();
    // Two finished readings on one day are a duplicate notice; days read in a run.
    for _ in 0..2 {
        s.record_reading(
            m,
            Some(ADDED + 10 * DAY),
            Some(ADDED + 40 * DAY),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    }
    e.update_progress(m, Some(12), None).await.unwrap();
    for day in ["2020-02-01", "2020-02-02", "2020-02-03"] {
        s.record_reading_events(&[NewReadingEvent {
            book_id: m,
            reading_id: None,
            day: day.into(),
            minutes: Some(30),
            pages: Some(10),
            source: "manual".into(),
            confidence: crate::storage::Confidence::Measured,
        }])
        .await
        .unwrap();
    }
    let h = s
        .insert_highlight(
            m,
            &passage(
                "A provincial town is a place of small events.",
                "2020-02-01 10:00:00",
            ),
        )
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE highlights SET created_at = ? WHERE id = ?")
        .bind(ADDED)
        .bind(h)
        .execute(s.pool())
        .await
        .unwrap();
    e.create_flashcard(m, Some(h), "provincial", None)
        .await
        .unwrap();
    // A second print copy of one tenure is a duplicate notice.
    for _ in 0..2 {
        e.add_copy(&crate::copies::NewCopy::new(
            m,
            Some(crate::copies::CopyForm::Print),
            crate::copies::Tenure::Own,
            crate::copies::LearnedFrom::User,
        ))
        .await
        .unwrap();
    }
    for b in [m, r] {
        sqlx::query(
            "INSERT INTO book_tags (book_id, tag, source, raw) VALUES (?, 'victorian', 'goodreads', 'Victorian')",
        )
        .bind(b)
        .execute(s.pool())
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO external_ids (source, external_id, book_id, created_at) VALUES ('goodreads', '17', ?, 0)",
    )
    .bind(m)
    .execute(s.pool())
    .await
    .unwrap();
    let list = list_and_notes(&e, m, r, f).await;
    Library {
        _dir: dir,
        e,
        m,
        r,
        d1,
        d2,
        f,
        list,
    }
}

/// The list "Eliot" of Middlemarch, Romola and Felix Holt, and a reflection on Romola that
/// reaches a note on Middlemarch.
async fn list_and_notes(e: &Engine, m: i64, r: i64, f: i64) -> i64 {
    let list = e.create_list("Eliot", None).await.unwrap().id;
    e.add_to_list(list, m, None).await.unwrap();
    e.add_to_list(list, r, None).await.unwrap();
    e.add_to_list(list, f, None).await.unwrap();
    // A reflection on Romola that reaches a note on Middlemarch.
    e.create_note(crate::notes::NewNoteInput {
        book_id: Some(m),
        title: Some("Dorothea".into()),
        body: "Her ardour.".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let reflection = e.open_reflection(r, None).await.unwrap();
    let reflection = e.get_note(reflection.id).await.unwrap().unwrap();
    e.update_note_body(&reflection, "As [[Dorothea]] was.")
        .await
        .unwrap();
    list
}

/// Whether the place `name` shows the book it is about.
#[expect(clippy::too_many_lines, reason = "one arm per place, read as a table")]
async fn shows(l: &Library, name: &str) -> bool {
    let (e, s, m) = (&l.e, l.e.storage(), l.m);
    let year = ReadingFilter {
        finished_in: Some(DayRange::new("2020-01-01", "2020-12-31").unwrap()),
        ..Default::default()
    };
    let feb = DayRange::new("2020-02-01", "2020-02-29").unwrap();
    let moment = async |kind: fn(&MomentKind) -> bool| {
        s.pending_moments(ADDED + 400 * DAY, None)
            .await
            .unwrap()
            .iter()
            .any(|mo| mo.book_id == Some(m) && kind(&mo.kind))
    };
    match name {
        "books" => e
            .list_books(&BookQuery::default())
            .await
            .unwrap()
            .iter()
            .any(|b| b.id == Some(m)),
        "count" => e.count_books(&BookFilter::default()).await.unwrap() == 5,
        "search" => !e.search_library("Middlemarch", 5).await.unwrap().is_empty(),
        "resolve" => !e.resolve_books("Middlemarch").await.unwrap().is_empty(),
        "resolve by id" => !e.resolve_books(&m.to_string()).await.unwrap().is_empty(),
        "currently reading" => e
            .currently_reading(5)
            .await
            .unwrap()
            .iter()
            .any(|(b, _)| b.id == Some(m)),
        "reading rows" => e
            .list_reading_rows(&ReadingQuery::default())
            .await
            .unwrap()
            .iter()
            .any(|r| r.book.id == Some(m)),
        "reading count" => {
            let all = e.count_readings(&ReadingFilter::default()).await.unwrap();
            let others: i64 = sqlx::query_scalar("SELECT count(*) FROM readings WHERE book_id <> ?")
                .bind(m)
                .fetch_one(s.pool())
                .await
                .unwrap();
            all > others
        }
        "reading years" => e
            .reading_years(&ReadingFilter::default())
            .await
            .unwrap()
            .years
            .contains(&2020),
        "finished in a year" => e.activity_summary(&year.finished_in.clone().unwrap()).await.unwrap().books_finished > 0,
        "days read" => e.activity_summary(&feb).await.unwrap().activity_days > 0,
        "minutes read" => e.activity_summary(&feb).await.unwrap().minutes.is_some(),
        "activity by day" => !e.activity_by_day(&feb).await.unwrap().is_empty(),
        "activity by month" => !e.activity_by_month(&feb).await.unwrap().is_empty(),
        "history reads" => e
            .history_facts(false)
            .await
            .unwrap()
            .reads
            .iter()
            .any(|r| r.reading.book_id == m),
        "history days" => !e.history_facts(true).await.unwrap().events.is_empty(),
        "history passages" => !e.history_facts(false).await.unwrap().passages.is_empty(),
        "moment: reading closed" => moment(|k| *k == MomentKind::ReadingClosed).await,
        "moment: first annotation" => moment(|k| *k == MomentKind::FirstAnnotation).await,
        "moment: reflection reached" => s
            .pending_moments(ADDED + 400 * DAY, None)
            .await
            .unwrap()
            .iter()
            .any(|mo| matches!(mo.kind, MomentKind::ReflectionReached { reached_book_id, .. } if reached_book_id == m)),
        "moment: run ended" => s
            .pending_moments(ADDED + 400 * DAY, None)
            .await
            .unwrap()
            .iter()
            .any(|mo| matches!(mo.kind, MomentKind::RunEnded { .. })),
        "passage search" => !e
            .search_marks("provincial", None, None, 5)
            .await
            .unwrap()
            .is_empty(),
        "resurfaced passage" => e
            .resurface_passage(time::macros::date!(2026 - 01 - 01))
            .await
            .unwrap()
            .is_some(),
        "flashcards" => !e.list_flashcards(true).await.unwrap().is_empty(),
        "unexported flashcards" => !e.list_flashcards(false).await.unwrap().is_empty(),
        "reading rows of the book" => !e
            .list_reading_rows(&ReadingQuery {
                filter: ReadingFilter {
                    book_id: Some(m),
                    ..Default::default()
                },
                ..Default::default()
            })
            .await
            .unwrap()
            .is_empty(),
        "list preview" => e.list_lists(ListSort::Name, 3).await.unwrap()[0]
            .preview
            .iter()
            .any(|b| b.id == Some(m)),
        "shelf count" => e
            .shelf_suggestions(3)
            .await
            .unwrap()
            .first()
            .is_some_and(|sh| sh.book_count == 2),
        "shelf preview" => e
            .shelf_suggestions(3)
            .await
            .unwrap()
            .first()
            .is_some_and(|sh| sh.preview.iter().any(|b| b.id == Some(m))),
        "anki export" => !e.build_anki(None, true).await.unwrap().1.is_empty(),
        "list size" => {
            e.list_lists(ListSort::Name, 3).await.unwrap()[0].book_count == 3
        }
        "list not in the library" => {
            e.list_lists(ListSort::Name, 3).await.unwrap()[0].not_in_library == 1
        }
        "list entries" => e
            .list_entries(l.list, EntryShow::All, EntrySort::Yours)
            .await
            .unwrap()
            .iter()
            .any(|en| en.book.id == Some(m)),
        "list size beside another book" => e.lists_for_book(l.r).await.unwrap()[0].list_size == 3,
        "duplicate books" => !e.possible_duplicates().await.unwrap().books.is_empty(),
        "duplicate copies" => !e.possible_duplicates().await.unwrap().copies.is_empty(),
        "duplicate readings" => !e.possible_duplicates().await.unwrap().readings.is_empty(),
        "marked not duplicates" => !e.marked_not_duplicates().await.unwrap().books.is_empty(),
        "duplicate books arriving" => {
            let mut arrived = crate::storage::Arrived::default();
            arrived.record("books", l.d2, None);
            s.duplicates_arrived(&arrived).await.unwrap()
        }
        "search identities" => s
            .library_identities()
            .await
            .unwrap()
            .books
            .iter()
            .any(|b| b.id == m),
        "search external ids" => s
            .library_identities()
            .await
            .unwrap()
            .external
            .iter()
            .any(|x| x.2 == m),
        "search held facts" => !s.held_facts(&[m]).await.unwrap().is_empty(),
        "on the shelf" => e
            .shelf_of(&Book {
                isbn_13: Some("9780141439549".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .is_some(),
        "goodreads export" => e.export_goodreads().await.unwrap().0.contains("Middlemarch"),
        "library copies" => e
            .library_copies()
            .await
            .unwrap()
            .rows
            .iter()
            .any(|c| c.book_id == m),
        other => panic!("no place named {other}"),
    }
}

/// Each place, and the book whose removal it must hide.
const PLACES: &[&str] = &[
    "books",
    "count",
    "search",
    "resolve",
    "resolve by id",
    "currently reading",
    "reading rows",
    "reading count",
    "reading years",
    "finished in a year",
    "days read",
    "minutes read",
    "activity by day",
    "activity by month",
    "history reads",
    "history days",
    "history passages",
    "moment: reading closed",
    "moment: first annotation",
    "moment: reflection reached",
    "moment: run ended",
    "passage search",
    "resurfaced passage",
    "flashcards",
    "unexported flashcards",
    "reading rows of the book",
    "list preview",
    "shelf count",
    "shelf preview",
    "anki export",
    "list size",
    "list entries",
    "list size beside another book",
    "duplicate copies",
    "duplicate readings",
    "search identities",
    "search external ids",
    "search held facts",
    "on the shelf",
    "goodreads export",
    "library copies",
];

/// Places about the two look-alike books, hidden by removing one of them.
const DUPLICATE_PLACES: &[&str] = &["duplicate books", "duplicate books arriving"];

#[tokio::test]
async fn every_place_leaves_a_removed_book_out_and_shows_it_once_restored() {
    let l = library().await;
    let mut wrong = Vec::new();
    for &place in PLACES {
        if !shows(&l, place).await {
            wrong.push(format!("{place}: not shown before the removal"));
        }
    }
    l.e.remove_book(l.m).await.unwrap();
    for &place in PLACES {
        if shows(&l, place).await {
            wrong.push(format!("{place}: shown while removed"));
        }
    }
    l.e.restore_book(l.m).await.unwrap();
    for &place in PLACES {
        if !shows(&l, place).await {
            wrong.push(format!("{place}: not shown once restored"));
        }
    }

    assert!(shows(&l, "duplicate books").await);
    l.e.remove_book(l.d1).await.unwrap();
    for &place in DUPLICATE_PLACES {
        if shows(&l, place).await {
            wrong.push(format!("{place}: shown while removed"));
        }
    }
    l.e.restore_book(l.d1).await.unwrap();
    for &place in DUPLICATE_PLACES {
        if !shows(&l, place).await {
            wrong.push(format!("{place}: not shown once restored"));
        }
    }
    if !shows(&l, "list not in the library").await {
        wrong.push("list not in the library: not shown before the removal".into());
    }
    l.e.remove_book(l.f).await.unwrap();
    if shows(&l, "list not in the library").await {
        wrong.push("list not in the library: shown while removed".into());
    }
    l.e.restore_book(l.f).await.unwrap();
    l.e.mark_not_duplicates(DuplicateKind::Books, &[l.d1, l.d2])
        .await
        .unwrap();
    if !shows(&l, "marked not duplicates").await {
        wrong.push("marked not duplicates: not shown before the removal".into());
    }
    l.e.remove_book(l.d2).await.unwrap();
    if shows(&l, "marked not duplicates").await {
        wrong.push("marked not duplicates: shown while removed".into());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Moving an entry counts the entries shown; one of a book in Recently deleted keeps its place
/// among the others, and is there when restored.
#[tokio::test]
async fn a_move_on_a_list_keeps_a_removed_books_place() {
    let l = library().await;
    let (e, list) = (&l.e, l.list);
    e.remove_from_list(list, l.f).await.unwrap();
    let more: Vec<i64> = [l.d1, l.d2].to_vec();
    for b in &more {
        e.add_to_list(list, *b, None).await.unwrap();
    }
    let order = async || -> Vec<i64> {
        e.list_entries(list, EntryShow::All, EntrySort::Yours)
            .await
            .unwrap()
            .iter()
            .filter_map(|en| en.book.id)
            .collect()
    };
    assert_eq!(order().await, vec![l.m, l.r, l.d1, l.d2]);
    e.remove_book(l.r).await.unwrap();
    e.move_in_list(list, l.d2, 1).await.unwrap();
    assert_eq!(order().await, vec![l.m, l.d2, l.d1]);
    e.restore_book(l.r).await.unwrap();
    assert_eq!(order().await, vec![l.m, l.r, l.d2, l.d1]);
}
