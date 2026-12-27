//! A note deleted to be restored comes back as it was.

use crate::{
    Book, DeletedNote, Engine, EngineConfig, EngineError, NewHighlight, NewNoteInput, NoteKind,
    NoteRecord, NoteScope,
};

async fn engine() -> (tempfile::TempDir, Engine) {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::in_memory(tmp.path()))
        .await
        .unwrap();
    (tmp, engine)
}

async fn seed_book(engine: &Engine, title: &str) -> i64 {
    let book = Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    };
    engine.save_book(&book).await.unwrap().id.unwrap()
}

fn highlight(text: &str, when: &str) -> NewHighlight {
    NewHighlight {
        text: text.into(),
        chapter: None,
        page: Some(12),
        pos0: Some(format!("/body/p[1]/text().{text}")),
        pos1: None,
        ko_datetime: Some(when.into()),
        ko_datetime_updated: None,
        color: None,
        note: None,
        source: "koreader".into(),
    }
}

async fn note(engine: &Engine, id: i64) -> NoteRecord {
    engine.get_note(id).await.unwrap().expect("the note")
}

async fn write(engine: &Engine, input: NewNoteInput) -> NoteRecord {
    let id = engine.create_note(input).await.unwrap().id;
    note(engine, id).await
}

async fn take(engine: &Engine, n: &NoteRecord) -> DeletedNote {
    let held = engine.delete_note_to_restore(n).await.unwrap();
    assert!(engine.get_note(n.id).await.unwrap().is_none());
    assert!(!engine.note_path(n).unwrap().exists());
    held
}

/// Moves a note's dates a day back, so a date given on the way back would show.
async fn aged(engine: &Engine, n: &NoteRecord) -> NoteRecord {
    sqlx::query("UPDATE notes SET created_at = created_at - 86400, last_modified = last_modified - 3600 WHERE id = ?")
        .bind(n.id)
        .execute(engine.storage().pool())
        .await
        .unwrap();
    note(engine, n.id).await
}

fn same_but_id(mut a: NoteRecord, b: &NoteRecord) {
    a.id = b.id;
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
}

#[tokio::test]
async fn a_restored_note_has_its_text_dates_and_ties_and_is_found_and_linked_again() {
    let (_tmp, engine) = engine().await;
    let book = seed_book(&engine, "Middlemarch").await;
    let passage = engine
        .storage()
        .insert_highlight(
            book,
            &highlight("a roar on the other side of silence", "2026-01-01 09:00:00"),
        )
        .await
        .unwrap()
        .unwrap();
    engine.update_progress(book, Some(40), None).await.unwrap();
    let read = engine.active_reading(book).await.unwrap().unwrap().id;
    let prelude = write(
        &engine,
        NewNoteInput {
            book_id: Some(book),
            reading_id: Some(read),
            highlight_id: Some(passage),
            page: Some(3),
            location: Some("Prelude".into()),
            title: Some("Prelude".into()),
            body: "Saint Theresa, foundress of nothing. See [[Finale]].".into(),
            ..Default::default()
        },
    )
    .await;
    let finale = write(
        &engine,
        NewNoteInput {
            title: Some("Finale".into()),
            body: "It answers [[Prelude]].".into(),
            ..Default::default()
        },
    )
    .await;
    let path = engine.note_path(&prelude).unwrap();
    let kept = std::fs::read_to_string(&path)
        .unwrap()
        .replacen("---\n", "---\nmood: grave\n", 1);
    std::fs::write(&path, &kept).unwrap();
    let prelude = aged(&engine, &prelude).await;

    let held = take(&engine, &prelude).await;
    assert_eq!(held.text, kept);
    assert_eq!(
        held.body(),
        "Saint Theresa, foundress of nothing. See [[Finale]]."
    );
    assert!(engine.backlinks(finale.id).await.unwrap().is_empty());
    assert!(
        engine.outgoing_links(finale.id).await.unwrap()[0]
            .to
            .is_none()
    );

    let back = engine.restore_note(&held).await.unwrap();
    same_but_id(prelude, &back);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), kept);
    let linked = engine.outgoing_links(finale.id).await.unwrap();
    assert_eq!(linked[0].to.as_ref().map(|n| n.id), Some(back.id));
    let to_finale = engine.backlinks(finale.id).await.unwrap();
    assert_eq!(
        to_finale.iter().map(|n| n.id).collect::<Vec<_>>(),
        [back.id]
    );
    let found = engine
        .search_marks("foundress", None, Some(book), 10)
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let of_read = engine
        .list_notes(NoteScope::Reading(read), None)
        .await
        .unwrap();
    assert_eq!(of_read.len(), 1);
    engine.reconcile_vault().await.unwrap();
    assert_eq!(engine.note_body(&back).unwrap(), held.body());
}

#[tokio::test]
async fn a_restored_review_has_its_rating_and_its_citations() {
    let (_tmp, engine) = engine().await;
    let book = seed_book(&engine, "Middlemarch").await;
    let cited = engine
        .storage()
        .insert_highlight(book, &highlight("unhistoric acts", "2026-01-02 09:00:00"))
        .await
        .unwrap()
        .unwrap();
    let review = engine.open_review(book, None).await.unwrap().id;
    let review = note(&engine, review).await;
    engine
        .update_note_body(&review, "A home epic.")
        .await
        .unwrap();
    let scale = engine.active_rating_scale().await.unwrap().unwrap();
    engine.set_rating(review.id, 4.5).await.unwrap();
    engine.cite(review.id, cited).await.unwrap();
    sqlx::query("UPDATE citations SET created_at = 7")
        .execute(engine.storage().pool())
        .await
        .unwrap();

    let held = take(&engine, &note(&engine, review.id).await).await;
    let back = engine.restore_note(&held).await.unwrap();

    assert_eq!(back.kind, "review");
    assert_eq!(back.reading_id, review.reading_id);
    let rating = engine
        .storage()
        .review_rating(back.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((rating.scale.id, rating.value), (scale.id, 4.5));
    let cites: Vec<(i64, i64)> = sqlx::query_as("SELECT highlight_id, created_at FROM citations")
        .fetch_all(engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(cites, [(cited, 7)]);
}

#[tokio::test]
async fn a_read_that_has_another_review_now_refuses_the_old_one_until_that_goes() {
    let (_tmp, engine) = engine().await;
    let book = seed_book(&engine, "Middlemarch").await;
    let old = note(&engine, engine.open_review(book, None).await.unwrap().id).await;
    let held = take(&engine, &old).await;
    let new = note(
        &engine,
        engine.open_review(book, old.reading_id).await.unwrap().id,
    )
    .await;

    let files = || {
        std::fs::read_dir(engine.note_path(&new).unwrap().parent().unwrap())
            .unwrap()
            .count()
    };
    let before = files();
    let refused = engine.restore_note(&held).await.unwrap_err();
    assert!(
        matches!(refused, EngineError::InvalidInput(_)),
        "{refused:?}"
    );
    assert_eq!(files(), before, "a refusal left a file behind");
    assert_eq!(
        engine.list_notes(NoteScope::All, None).await.unwrap().len(),
        1
    );

    engine.delete_note(&new).await.unwrap();
    engine.restore_note(&held).await.unwrap();
}

#[tokio::test]
async fn a_name_taken_since_is_left_alone_and_the_note_comes_back_beside_it() {
    let (_tmp, engine) = engine().await;
    let body = |b: &str| NewNoteInput {
        title: Some("Prelude".into()),
        body: b.into(),
        ..Default::default()
    };
    let first = write(&engine, body("the first")).await;
    let path = engine.note_path(&first).unwrap();
    let held = take(&engine, &first).await;
    std::fs::write(&path, "somebody else's words\n").unwrap();

    let back = engine.restore_note(&held).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "somebody else's words\n"
    );
    assert_eq!(back.file_path, first.file_path.replace(".md", "-2.md"));
    assert_eq!(engine.note_body(&back).unwrap(), "the first");

    // Restored twice from one answer: two notes, neither over the other.
    let twice = engine.restore_note(&held).await.unwrap();
    assert_eq!(twice.file_path, first.file_path.replace(".md", "-3.md"));
    assert_eq!(engine.note_body(&back).unwrap(), "the first");
}

#[tokio::test]
async fn a_book_gone_for_good_is_left_out_even_where_its_id_was_given_out_again() {
    let (_tmp, engine) = engine().await;
    let book = seed_book(&engine, "Middlemarch").await;
    let of_book = write(
        &engine,
        NewNoteInput {
            book_id: Some(book),
            page: Some(9),
            body: "on Casaubon".into(),
            ..Default::default()
        },
    )
    .await;
    sqlx::query("UPDATE books SET created_at = created_at - 60")
        .execute(engine.storage().pool())
        .await
        .unwrap();
    let held = take(&engine, &of_book).await;
    engine.remove_book(book).await.unwrap();
    engine.delete_book(book).await.unwrap();
    let other = seed_book(&engine, "Silas Marner").await;
    assert_eq!(other, book, "the id was not reused, so this tests nothing");

    let back = engine.restore_note(&held).await.unwrap();
    assert_eq!((back.book_id, back.page), (None, Some(9)));
    assert_eq!(engine.note_body(&back).unwrap(), "on Casaubon");
}

#[tokio::test]
async fn a_note_of_a_book_in_recently_deleted_comes_back_to_that_book() {
    let (_tmp, engine) = engine().await;
    let book = seed_book(&engine, "Middlemarch").await;
    let of_book = write(
        &engine,
        NewNoteInput {
            book_id: Some(book),
            body: "on Casaubon".into(),
            ..Default::default()
        },
    )
    .await;
    let held = take(&engine, &of_book).await;
    engine.remove_book(book).await.unwrap();
    let back = engine.restore_note(&held).await.unwrap();
    assert_eq!(back.book_id, Some(book));
}

#[tokio::test]
async fn a_note_whose_file_was_already_gone_is_held_from_the_index_and_gets_a_file_again() {
    let (_tmp, engine) = engine().await;
    let n = write(
        &engine,
        NewNoteInput {
            page: Some(4),
            body: "kept in the index".into(),
            ..Default::default()
        },
    )
    .await;
    let path = engine.note_path(&n).unwrap();
    std::fs::remove_file(&path).unwrap();
    let held = take(&engine, &n).await;
    assert_eq!(held.body(), "kept in the index");
    let back = engine.restore_note(&held).await.unwrap();
    assert_eq!(engine.note_body(&back).unwrap(), "kept in the index");
    assert!(std::fs::read_to_string(&path).unwrap().contains("page: 4"));
}

#[tokio::test]
async fn an_answer_changed_to_name_a_file_outside_the_vault_or_no_kind_writes_nothing() {
    let (tmp, engine) = engine().await;
    let n = write(
        &engine,
        NewNoteInput {
            body: "x".into(),
            kind: NoteKind::Note,
            ..Default::default()
        },
    )
    .await;
    let held = take(&engine, &n).await;
    for path in ["../out.md", "/tmp/out.md", "unsorted/out.txt", ""] {
        let mut bad = held.clone();
        bad.note.file_path = path.into();
        assert!(engine.restore_note(&bad).await.is_err(), "{path:?}");
    }
    let mut bad = held.clone();
    bad.note.kind = "poem".into();
    assert!(engine.restore_note(&bad).await.is_err());
    assert!(!tmp.path().join("out.md").exists());
    assert!(
        engine
            .list_notes(NoteScope::All, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_delete_that_fails_leaves_the_note_and_its_file_as_they_were() {
    let (_tmp, engine) = engine().await;
    let prelude = write(
        &engine,
        NewNoteInput {
            title: Some("Prelude".into()),
            body: "Saint Theresa".into(),
            ..Default::default()
        },
    )
    .await;
    let path = engine.note_path(&prelude).unwrap();
    let edited = format!(
        "{}\nnot indexed yet\n",
        std::fs::read_to_string(&path).unwrap()
    );
    std::fs::write(&path, &edited).unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_delete BEFORE DELETE ON notes
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(engine.storage().pool())
    .await
    .unwrap();

    engine.delete_note_to_restore(&prelude).await.unwrap_err();
    assert!(engine.get_note(prelude.id).await.unwrap().is_some());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
}

#[tokio::test]
async fn a_kind_spelled_another_way_is_kept_as_the_kind_it_names() {
    let (_tmp, engine) = engine().await;
    let book = seed_book(&engine, "Middlemarch").await;
    engine.update_progress(book, Some(40), None).await.unwrap();
    let read = engine.active_reading(book).await.unwrap().unwrap().id;
    let review = write(
        &engine,
        NewNoteInput {
            book_id: Some(book),
            reading_id: Some(read),
            kind: NoteKind::Review,
            body: "A study of provincial life.".into(),
            ..Default::default()
        },
    )
    .await;
    let mut held = take(&engine, &review).await;
    held.note.kind = "Review".into();
    let back = engine.restore_note(&held).await.unwrap();
    assert_eq!(back.kind, "review");
    // Spelled another way, it is still this read's one review.
    engine.restore_note(&held).await.unwrap_err();
}
