//! Words a newer build writes into synced columns cross the seam as they were stored: read, sent
//! as the same plain string, and read back from JSON without an error.

use std::sync::Arc;

use bookmole::{Book, Engine, EngineConfig};
use bookmole_api::{
    Api, CopyHighlightSourceDto, HighlightOriginDto, HighlightOriginFactDto, HighlightPositionDto,
    PosKindDto, Request, Response,
};

async fn api() -> (Api, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let engine = Engine::open(EngineConfig::in_memory(tmp.path()))
        .await
        .expect("engine");
    (Api::new(Arc::new(engine)), tmp)
}

/// A book with one highlight as a newer build wrote it.
async fn newer_highlight(api: &Api) -> (i64, i64) {
    let engine = api.engine();
    let book = engine
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            ..Book::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    engine
        .storage()
        .write_as_newer_build(&format!(
            "INSERT INTO highlights
                (book_id, text, page, pos0, source, identity_hash, created_at, origin, pos_kind)
             VALUES ({book}, 'a passage', 3, 'q1:0.5', 'scanned_margin', 'newer-1', 1,
                     'scanned_margin', 'pdf_quad')"
        ))
        .await
        .unwrap();
    let id = engine.list_highlights(book).await.unwrap()[0].id;
    (book, id)
}

/// Serialised, read back, and serialised again: the same JSON, and the same value.
fn round_trip<T>(value: &T) -> String
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_string(value).unwrap();
    let back: T = serde_json::from_str(&json).unwrap();
    assert_eq!(&back, value);
    assert_eq!(serde_json::to_string(&back).unwrap(), json);
    json
}

#[tokio::test]
async fn an_unknown_origin_and_position_unit_are_answered_as_stored() {
    let (api, _tmp) = api().await;
    let (book, id) = newer_highlight(&api).await;

    let facts: Vec<HighlightOriginFactDto> = match api
        .dispatch(Request::HighlightOrigins { book_id: book })
        .await
        .unwrap()
    {
        Response::HighlightOrigins(f) => f,
        other => panic!("{other:?}"),
    };
    let fact = facts.iter().find(|f| f.highlight_id == id).unwrap();
    assert_eq!(
        fact.origin,
        HighlightOriginDto::Other("scanned_margin".into())
    );
    assert_eq!(fact.pos_kind, Some(PosKindDto::Other("pdf_quad".into())));
    let json = round_trip(fact);
    assert!(json.contains(r#""origin":"scanned_margin""#), "{json}");
    assert!(json.contains(r#""pos_kind":"pdf_quad""#), "{json}");

    let positions: Vec<HighlightPositionDto> = match api
        .dispatch(Request::HighlightPositions { book_id: book })
        .await
        .unwrap()
    {
        Response::HighlightPositions(p) => p,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        positions[0].pos_kind,
        Some(PosKindDto::Other("pdf_quad".into()))
    );
    round_trip(&positions[0]);

    let sources: Vec<CopyHighlightSourceDto> = match api
        .dispatch(Request::CopyHighlightSources { book_id: book })
        .await
        .unwrap()
    {
        Response::CopyHighlightSources(s) => s,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        sources[0].origin,
        HighlightOriginDto::Other("scanned_margin".into())
    );
    round_trip(&sources[0]);
}

#[test]
fn a_word_this_build_knows_keeps_its_variant_and_any_other_word_is_kept() {
    let known: HighlightOriginDto = serde_json::from_str(r#""kindle_app""#).unwrap();
    assert_eq!(known, HighlightOriginDto::KindleApp);
    let other: PosKindDto = serde_json::from_str(r#""pdf_quad""#).unwrap();
    assert_eq!(other, PosKindDto::Other("pdf_quad".into()));
    assert_eq!(serde_json::to_string(&other).unwrap(), r#""pdf_quad""#);
    assert_eq!(
        bookmole::PosKind::from(PosKindDto::Other("epub_cfi".into())),
        bookmole::PosKind::EpubCfi,
        "a known word sent as other is read as the word it is"
    );

    let fact: HighlightOriginFactDto = serde_json::from_str(
        r#"{"highlight_id":1,"origin":"scanned_margin","on_this_computer":false,
            "pos_kind":"pdf_quad","text_unavailable":false}"#,
    )
    .unwrap();
    assert_eq!(
        fact.origin.clone(),
        HighlightOriginDto::Other("scanned_margin".into())
    );
    let source: CopyHighlightSourceDto =
        serde_json::from_str(r#"{"origin":"scanned_margin"}"#).unwrap();
    assert_eq!(
        source.origin,
        HighlightOriginDto::Other("scanned_margin".into())
    );
}

#[tokio::test]
async fn a_note_of_a_kind_this_build_does_not_know_is_answered_with_its_word() {
    let (api, _tmp) = api().await;
    let note = api
        .engine()
        .create_note(bookmole::NewNoteInput {
            body: "She took him for a Locke.".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    api.engine()
        .storage()
        .write_as_newer_build(&format!(
            "UPDATE notes SET kind = 'thesis' WHERE id = {note}"
        ))
        .await
        .unwrap();
    let got = match api.dispatch(Request::GetNote { id: note }).await.unwrap() {
        Response::Note(Some(n)) => n,
        other => panic!("{other:?}"),
    };
    assert_eq!(got.kind, "thesis");
    let json = serde_json::to_string(&got).unwrap();
    assert!(json.contains(r#""kind":"thesis""#), "{json}");
    match api
        .dispatch(Request::ListNotes {
            book_id: None,
            reading_id: None,
            limit: None,
        })
        .await
        .unwrap()
    {
        Response::Notes(n) => assert_eq!(n[0].kind, "thesis"),
        other => panic!("{other:?}"),
    }
}
