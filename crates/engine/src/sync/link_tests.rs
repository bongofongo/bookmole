//! A link by reference written on one device reaches the same row on every other: a reference
//! made before the library first synced, one made for a row already synced, and one to a passage
//! a merge of books folded into its twin.

use super::engine_tests::{Device, converge, create, device, join};
use super::test_server::TestServer;
use crate::book::Book;
use crate::refs::{EntityUri, RefKind};
use crate::storage::NewHighlight;
use crate::{NewNoteInput, NoteScope};

const PASSAGE: &str = "Who can quit young lives after being long in company with them?";
const LATER: &str = "the growing good of the world";

fn book(title: &str) -> Book {
    Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    }
}

async fn mark(d: &Device, book: i64, text: &str) -> i64 {
    d.engine
        .storage()
        .insert_highlight(
            book,
            &NewHighlight {
                text: text.into(),
                chapter: Some("Finale".into()),
                page: Some(838),
                pos0: None,
                pos1: None,
                ko_datetime: None,
                ko_datetime_updated: None,
                color: None,
                note: None,
                source: "koreader".into(),
            },
        )
        .await
        .unwrap()
        .unwrap()
}

async fn uri(d: &Device, passage: i64) -> String {
    let r = d
        .engine
        .ensure_ref(RefKind::Passage, passage)
        .await
        .unwrap();
    EntityUri::new(RefKind::Passage, r).to_string()
}

async fn passages(d: &Device, text: &str) -> Vec<i64> {
    sqlx::query_scalar("SELECT id FROM highlights WHERE text = ? ORDER BY id")
        .bind(text)
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap()
}

async fn note_titled(d: &Device, title: &str) -> i64 {
    let notes = d.engine.list_notes(NoteScope::All, None).await.unwrap();
    notes
        .iter()
        .find(|n| n.title == title)
        .unwrap_or_else(|| panic!("no note {title:?} in {notes:?}"))
        .id
}

/// What each of a note's links reaches, in body order.
async fn reached(d: &Device, note: i64) -> Vec<Option<(RefKind, i64)>> {
    d.engine
        .note_links_out(note)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.resolved)
        .collect()
}

#[tokio::test]
async fn a_passage_link_written_on_one_device_reaches_the_same_passage_on_the_other() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let on_a = a
        .engine
        .storage()
        .upsert_book(&book("Middlemarch"), None)
        .await
        .unwrap();
    let first = mark(&a, on_a, PASSAGE).await;
    let before = uri(&a, first).await;

    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let later = mark(&a, on_a, LATER).await;
    converge(&[&a, &b], &server).await;
    let after = uri(&a, later).await;
    let created = a
        .engine
        .create_note(NewNoteInput {
            title: Some("Finale".into()),
            body: format!("[One]({before}) and ![the other]({after})."),
            ..Default::default()
        })
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;

    assert_eq!(
        reached(&a, created.id).await,
        [
            Some((RefKind::Passage, first)),
            Some((RefKind::Passage, later))
        ]
    );
    let note_b = note_titled(&b, "Finale").await;
    let (first_b, later_b) = (passages(&b, PASSAGE).await[0], passages(&b, LATER).await[0]);
    assert_eq!(
        reached(&b, note_b).await,
        [
            Some((RefKind::Passage, first_b)),
            Some((RefKind::Passage, later_b))
        ]
    );
    for passage in [first_b, later_b] {
        let back = b
            .engine
            .backlinks_to(RefKind::Passage, passage)
            .await
            .unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].note.id, note_b);
    }
}

#[tokio::test]
async fn a_link_to_a_passage_folded_by_a_merge_of_books_reaches_the_one_kept() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let s = a.engine.storage();
    let one = s.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let two = s
        .upsert_book(&book("Middlemarch, a study"), None)
        .await
        .unwrap();
    mark(&a, one, PASSAGE).await;
    let folded = mark(&a, two, PASSAGE).await;
    let link = uri(&a, folded).await;
    a.engine
        .create_note(NewNoteInput {
            title: Some("Finale".into()),
            body: format!("[Quit young lives]({link})"),
            ..Default::default()
        })
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;

    let report = a.engine.merge_books(two, one).await.unwrap();
    assert_eq!(report.highlights_dropped, 1);
    converge(&[&a, &b], &server).await;

    for d in [&a, &b] {
        let kept = passages(d, PASSAGE).await;
        assert_eq!(kept.len(), 1, "the twin was folded");
        let note = note_titled(d, "Finale").await;
        assert_eq!(reached(d, note).await, [Some((RefKind::Passage, kept[0]))]);
        let back = d
            .engine
            .backlinks_to(RefKind::Passage, kept[0])
            .await
            .unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].note.id, note);
    }
}
