//! Note kinds across devices: a word one build writes reaches another that may not know it, and
//! nothing fails or is lost.

use super::engine_tests::{Device, add_book, converge, create, device, join, synced_pair};
use super::test_server::TestServer;
use crate::NewNoteInput;
use crate::notebook::NoteRowQuery;
use crate::notes::{NoteKind, parse_frontmatter};
use crate::storage::NoteScope;

async fn pair(server: &TestServer) -> (Device, Device) {
    let (a, b) = (device().await, device().await);
    let code = create(&a, server).await;
    join(&b, server, &code).await;
    (a, b)
}

fn header_kind(content: &str) -> Option<String> {
    parse_frontmatter(content)
        .0
        .into_iter()
        .find(|(k, _)| k == "kind")
        .map(|(_, v)| v)
}

/// A note made on `a` and given, as a newer build would, a kind this build does not know.
async fn note_of_a_newer_kind(a: &Device) -> i64 {
    let book = add_book(a, "Middlemarch").await;
    let created = a
        .engine
        .create_note(NewNoteInput {
            book_id: Some(book),
            title: Some("Dorothea's error".into()),
            body: "She took him for a Locke.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    sqlx::query("UPDATE notes SET kind = 'thesis' WHERE id = ?")
        .bind(created.id)
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    created.id
}

#[tokio::test]
async fn a_note_of_a_kind_this_build_does_not_know_lists_renders_and_edits() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    note_of_a_newer_kind(&a).await;
    converge(&[&a, &b], &server).await;

    let notes = b.engine.list_notes(NoteScope::All, None).await.unwrap();
    assert_eq!(notes.len(), 1, "the note arrived");
    let note = &notes[0];
    assert_eq!(note.kind, "thesis");
    assert_eq!(
        NoteKind::from_stored(&note.kind),
        NoteKind::Other("thesis".into())
    );
    assert_eq!(
        NoteKind::from_stored(&note.kind).anchor(),
        crate::notes::NoteAnchor::Free
    );

    let content = std::fs::read_to_string(b.engine.note_path(note).unwrap()).unwrap();
    assert_eq!(header_kind(&content).as_deref(), Some("thesis"));

    let rows = b
        .engine
        .note_rows(&NoteRowQuery {
            limit: -1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        b.engine.note_body(note).unwrap(),
        "She took him for a Locke."
    );

    b.engine
        .update_note_body(note, "She took him for a Locke, and was wrong.")
        .await
        .unwrap();
    b.engine.refresh_note_from_disk(note).await.unwrap();
    b.engine.reconcile_vault().await.unwrap();
    converge(&[&a, &b], &server).await;

    for d in [&a, &b] {
        let notes = d.engine.list_notes(NoteScope::All, None).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].kind, "thesis", "the word is kept, never rewritten");
        assert_eq!(
            d.engine.note_body(&notes[0]).unwrap(),
            "She took him for a Locke, and was wrong."
        );
    }
}

async fn book_here(d: &Device) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch'")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// Two devices, each with no literature note for the item yet, each make one. Neither is refused,
/// neither is demoted when they meet, and both devices name the same one as the item's.
#[tokio::test]
async fn literature_notes_made_apart_both_survive_and_both_devices_pick_the_same() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let (book_a, book_b) = (book_here(&a).await, book_here(&b).await);
    let on_a = a.engine.open_literature_note(book_a).await.unwrap();
    // Titled apart: two made in one second with one title would share a path, and so be one note.
    let on_b = b
        .engine
        .create_note(NewNoteInput {
            book_id: Some(book_b),
            kind: NoteKind::Literature,
            title: Some("Middlemarch, as a source".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    // The later of the two is the one made on `b`, whatever the clock did between them.
    sqlx::query("UPDATE notes SET created_at = created_at - 60 WHERE id = ?")
        .bind(on_a.id)
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;

    let mut picked = Vec::new();
    for (d, book) in [(&a, book_a), (&b, book_b)] {
        let literature: Vec<_> = d
            .engine
            .list_notes(NoteScope::Book(book), None)
            .await
            .unwrap()
            .into_iter()
            .filter(|n| n.kind == "literature")
            .collect();
        assert_eq!(literature.len(), 2, "both are kept as literature notes");
        let chosen = d.engine.literature_note_for(book).await.unwrap().unwrap();
        picked.push(chosen.file_path.clone());
        assert_eq!(
            d.engine.open_literature_note(book).await.unwrap().id,
            chosen.id,
            "opening it finds the one chosen and makes no third"
        );
    }
    assert_eq!(picked[0], picked[1], "both devices name the same note");
    assert_eq!(picked[0], on_a.file_path, "the older one");
    assert_ne!(
        b.engine
            .literature_note_for(book_b)
            .await
            .unwrap()
            .unwrap()
            .id,
        on_b.id,
        "`b` names the note that came from `a`, not its own"
    );
}

/// A kind changed on one device reaches the other's row and its file's header, so reading the
/// file there later does not take the old kind back.
#[tokio::test]
async fn a_kind_changed_on_one_device_reaches_the_other_s_file() {
    let server = TestServer::default();
    let (a, b) = synced_pair(&server).await;
    let created = a
        .engine
        .create_note(NewNoteInput {
            book_id: Some(book_here(&a).await),
            title: Some("Lydgate's debts".into()),
            body: "Do they explain him?".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;
    a.engine
        .set_note_kind(created.id, NoteKind::Question)
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;

    let notes = b.engine.list_notes(NoteScope::All, None).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].kind, "question");
    let content = std::fs::read_to_string(b.engine.note_path(&notes[0]).unwrap()).unwrap();
    assert_eq!(header_kind(&content).as_deref(), Some("question"));
    b.engine.refresh_note_from_disk(&notes[0]).await.unwrap();
    b.engine.reconcile_vault().await.unwrap();
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        let notes = d.engine.list_notes(NoteScope::All, None).await.unwrap();
        assert_eq!(notes[0].kind, "question");
        assert_eq!(
            d.engine.note_body(&notes[0]).unwrap(),
            "Do they explain him?"
        );
    }
}
