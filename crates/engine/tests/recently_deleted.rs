//! Pulls from a reader's device that match a book in Recently deleted: what is new is kept under
//! it, it stays there and is said to be there, newer work restarts its 30 days, and no second
//! book is made.

use bookmole::storage::LinkedBy;
use bookmole::{BookFilter, DiagnosticKind, Engine, MatchMethod};

mod common;
use common::place;

async fn books(engine: &Engine) -> i64 {
    common::all_books(engine).await
}

fn says_removed(warnings: &[bookmole::Diagnostic], id: i64) -> bool {
    warnings.iter().any(|d| {
        matches!(d.kind, DiagnosticKind::BookInRecentlyDeleted { book_id, .. } if book_id == id)
    })
}

/// By title, then (the book's title changed meanwhile) by the file's KOReader identity.
#[tokio::test]
async fn a_koreader_pull_keeps_what_is_new_under_a_removed_book() {
    for by in [MatchMethod::Title, MatchMethod::Md5] {
        let (tmp, engine) = common::engine().await;
        let root = tmp.path().join("KOBOeReader");
        let sidecar = place(&root, "Middlemarch.sdr", "Middlemarch.sdr");
        let title = if by == MatchMethod::Title {
            "Middlemarch"
        } else {
            "A Study of Provincial Life"
        };
        let id = common::seed_book(&engine, title).await;
        if by == MatchMethod::Md5 {
            engine
                .storage()
                .link_device_book("0d6ba6c47caf63b8b3d1a2b3c4d5e6f7", id, LinkedBy::Manual)
                .await
                .unwrap();
        }
        let removed = engine.remove_book(id).await.unwrap();
        assert!(!removed.newer_work);

        let reports = engine
            .sync_device(std::slice::from_ref(&sidecar))
            .await
            .unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].stats.book_id, id, "{by:?}");
        assert_eq!(reports[0].stats.matched_by, by);
        assert!(reports[0].stats.inserted > 0);
        assert!(
            says_removed(&reports[0].warnings, id),
            "{:?}",
            reports[0].warnings
        );
        assert_eq!(books(&engine).await, 1, "{by:?}: no second book");
        let now = engine
            .book_removal(id)
            .await
            .unwrap()
            .expect("still removed");
        assert!(now.newer_work, "{by:?}");
        assert_eq!(
            engine.count_books(&BookFilter::default()).await.unwrap(),
            0,
            "{by:?}: a pull does not restore"
        );

        // Nothing new the second time: said, and nothing restarts.
        common::rewrite_sidecar(&sidecar, |s| s);
        let again = engine
            .sync_device(std::slice::from_ref(&sidecar))
            .await
            .unwrap();
        assert_eq!(again[0].stats.inserted, 0);
        assert!(says_removed(&again[0].warnings, id));
        assert_eq!(
            engine.book_removal(id).await.unwrap().unwrap().goes_after,
            now.goes_after
        );
    }
}

const CLIPPINGS: &str = "Middlemarch (Eliot, George)\r
- Your Highlight on page 12 | Location 180-182 | Added on Monday, 1 January 2024 10:00:00\r
\r
A provincial town is a place of small events.\r
==========\r
";

#[tokio::test]
async fn kindle_clippings_keep_what_is_new_under_a_removed_book() {
    let (tmp, engine) = common::engine().await;
    let id = common::seed_book(&engine, "Middlemarch").await;
    engine.remove_book(id).await.unwrap();
    let path = tmp.path().join("My Clippings.txt");
    std::fs::write(&path, CLIPPINGS).unwrap();

    let report = engine.import_kindle_clippings(&path, false).await.unwrap();
    assert_eq!(report.books.len(), 1, "{report:?}");
    assert_eq!(report.books[0].book_id, id);
    assert_eq!(report.books[0].inserted, 1);
    assert!(says_removed(&report.summary.diagnostics, id));
    assert_eq!(books(&engine).await, 1);
    assert!(engine.book_removal(id).await.unwrap().unwrap().newer_work);
    assert_eq!(engine.count_books(&BookFilter::default()).await.unwrap(), 0);

    let dry = engine.import_kindle_clippings(&path, true).await.unwrap();
    assert!(says_removed(&dry.summary.diagnostics, id));
}

/// A reader writing to a book in Recently deleted is refused with a reason; a pull or another
/// device is not, and a note already written stays editable.
#[tokio::test]
async fn writes_to_a_removed_book_are_refused_and_its_notes_stay_editable() {
    let (_tmp, engine) = common::engine().await;
    let id = common::seed_book(&engine, "Middlemarch").await;
    let note = engine
        .create_note(bookmole::NewNoteInput {
            book_id: Some(id),
            body: "Dorothea's ardour.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let list = engine.create_list("Eliot", None).await.unwrap();
    engine.add_to_list(list.id, id, None).await.unwrap();
    let copy = engine.ensure_unrecorded_copy(id).await.unwrap().unwrap();
    engine.update_progress(id, Some(2), None).await.unwrap();
    let reading = engine.active_reading(id).await.unwrap().unwrap().id;
    let before = engine.remove_book(id).await.unwrap();

    let refused = |r: bookmole::Result<()>| match r {
        Err(e @ bookmole::EngineError::InRecentlyDeleted { book_id }) => {
            assert_eq!(book_id, id);
            assert!(e.to_string().contains("Recently deleted"), "{e}");
        }
        other => panic!("{other:?}"),
    };
    refused(engine.update_progress(id, Some(3), None).await.map(drop));
    refused(engine.open_reflection(id, None).await.map(drop));
    refused(engine.open_review(id, None).await.map(drop));
    refused(engine.open_reflection_record(id, None).await.map(drop));
    refused(
        engine
            .create_highlight(id, "Written while it was removed.", None, None)
            .await
            .map(drop),
    );
    refused(engine.set_card_passage(reading, None).await);
    refused(engine.merge_readings(reading, reading).await.map(drop));
    refused(engine.update_copy(&copy).await.map(drop));
    refused(engine.delete_copy(copy.id).await.map(drop));
    refused(engine.keep_copy_here(copy.id).await.map(drop));
    refused(engine.merge_copies(copy.id, copy.id).await.map(drop));
    refused(engine.reread(id).await.map(drop));
    refused(engine.finish_reading_on(id, None).await.map(drop));
    refused(
        engine
            .set_finished_on(reading, "2026-01-01")
            .await
            .map(drop),
    );
    refused(engine.put_down(id).await.map(drop));
    refused(engine.pick_up(id).await.map(drop));
    refused(engine.ensure_unrecorded_copy(id).await.map(drop));
    refused(
        engine
            .create_flashcard(id, None, "ardour", None)
            .await
            .map(drop),
    );
    refused(engine.add_to_list(list.id, id, None).await.map(drop));
    refused(engine.move_in_list(list.id, id, 0).await);
    refused(engine.remove_from_list(list.id, id).await);
    refused(
        engine
            .create_note(bookmole::NewNoteInput {
                book_id: Some(id),
                body: "More.".into(),
                ..Default::default()
            })
            .await
            .map(drop),
    );

    let record = engine.get_note(note.id).await.unwrap().unwrap();
    engine
        .update_note_body(&record, "Dorothea's ardour, again.")
        .await
        .unwrap();
    let after = engine.book_removal(id).await.unwrap().unwrap();
    assert!(
        !after.newer_work,
        "this device's own edit is not newer work"
    );
    assert_eq!(after.goes_after, before.goes_after);
}

/// A wireless push from KOReader reaches the same rule as a pull over USB: it is the one import
/// both take.
#[tokio::test]
async fn a_wireless_push_into_a_removed_book_keeps_it_there_and_says_so() {
    let (_tmp, engine) = common::engine().await;
    let id = common::seed_book(&engine, "A Study of Provincial Life").await;
    engine
        .storage()
        .link_device_book("0d6ba6c47caf63b8b3d1a2b3c4d5e6f7", id, LinkedBy::Manual)
        .await
        .unwrap();
    engine.remove_book(id).await.unwrap();
    let src = std::fs::read_to_string(
        std::path::Path::new(common::SYNTHETIC).join("Middlemarch.sdr/metadata.epub.lua"),
    )
    .unwrap();

    let pushed = bookmole::koreader::import_book_from_sidecar_src_for_device(
        engine.storage(),
        &src,
        std::path::Path::new("Middlemarch.sdr"),
        Some("0123456789abcdef0123456789abcdef"),
    )
    .await
    .unwrap();
    assert_eq!(pushed.stats.book_id, id);
    assert!(pushed.stats.inserted > 0);
    assert!(says_removed(&pushed.warnings, id), "{:?}", pushed.warnings);
    assert!(engine.book_removal(id).await.unwrap().unwrap().newer_work);
    assert_eq!(books(&engine).await, 1);
}
