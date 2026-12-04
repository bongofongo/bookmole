//! Note kinds over the seam: the three newer kinds, changing a note's kind, and the item's
//! literature note, each asked for in JSON as a client sends it.

use std::sync::Arc;

use bookmole::{Book, Engine, EngineConfig};
use bookmole_api::{Api, ErrorCode, NewNoteDto, NoteDto, NoteKindDto, Request, Response};

async fn api() -> (Api, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let engine = Engine::open(EngineConfig::in_memory(tmp.path()))
        .await
        .expect("engine");
    (Api::new(Arc::new(engine)), tmp)
}

async fn book(api: &Api) -> i64 {
    api.engine()
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            ..Book::default()
        })
        .await
        .unwrap()
        .id
        .unwrap()
}

/// The request as a client writes it, read the way the server reads it.
fn call(json: serde_json::Value) -> Request {
    serde_json::from_value(json).unwrap()
}

fn note(response: Response) -> Option<NoteDto> {
    match response {
        Response::Note(n) => n,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_newer_kinds_are_plain_words_on_the_wire() {
    for (kind, word) in [
        (NoteKindDto::Question, "question"),
        (NoteKindDto::Claim, "claim"),
        (NoteKindDto::Literature, "literature"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), word);
        assert_eq!(
            serde_json::from_value::<NoteKindDto>(word.into()).unwrap(),
            kind
        );
    }
}

#[tokio::test]
async fn a_note_s_kind_is_changed_and_a_refusal_has_its_own_code() {
    let (api, _tmp) = api().await;
    let book = book(&api).await;
    let made = api
        .dispatch(Request::CreateNote {
            note: NewNoteDto {
                book_id: Some(book),
                kind: NoteKindDto::Question,
                title: Some("Why Casaubon?".into()),
                body: "Of all men.".into(),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    let id = match made {
        Response::CreatedNote(n) => n.id,
        other => panic!("{other:?}"),
    };

    let changed = note(
        api.dispatch(call(serde_json::json!({
            "method": "set_note_kind",
            "params": {"note_id": id, "kind": "literature"}
        })))
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!((changed.id, changed.kind.as_str()), (id, "literature"));

    let refused = api
        .dispatch(Request::CreateNote {
            note: NewNoteDto {
                book_id: Some(book),
                kind: NoteKindDto::Literature,
                title: Some("Another".into()),
                body: "A second source note.".into(),
                ..Default::default()
            },
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::NoteKindRefused);
    assert!(
        refused.message.contains(&format!("#{id}")),
        "{}",
        refused.message
    );
    assert_eq!(
        serde_json::to_value(refused.code).unwrap(),
        "note_kind_refused"
    );

    let unanchored = api
        .dispatch(call(serde_json::json!({
            "method": "create_note",
            "params": {"note": {"kind": "reflection", "body": "No reading."}}
        })))
        .await
        .unwrap_err();
    assert_eq!(unanchored.code, ErrorCode::NoteKindRefused);
}

#[tokio::test]
async fn the_literature_note_is_asked_for_then_opened_once() {
    let (api, _tmp) = api().await;
    let book = book(&api).await;
    let none = api
        .dispatch(call(serde_json::json!({
            "method": "literature_note_for",
            "params": {"book_id": book}
        })))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&none).unwrap()["value"],
        serde_json::Value::Null
    );

    let open = || {
        api.dispatch(call(serde_json::json!({
            "method": "open_literature_note",
            "params": {"book_id": book}
        })))
    };
    let opened = note(open().await.unwrap()).unwrap();
    assert_eq!(
        (opened.kind.as_str(), opened.title.as_str(), opened.book_id),
        ("literature", "Middlemarch", Some(book))
    );
    assert_eq!(note(open().await.unwrap()).unwrap().id, opened.id);
    let found = note(
        api.dispatch(Request::LiteratureNoteFor { book_id: book })
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(found.id, opened.id);

    let missing = api
        .dispatch(Request::OpenLiteratureNote {
            book_id: book + 100,
        })
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
}
