//! Note kinds across devices: a word one build writes reaches another that may not know it, and
//! nothing fails or is lost.

use super::engine_tests::{Device, add_book, converge, create, device, join};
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
    assert!(!NoteKind::from_stored(&note.kind).is_anchored());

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
