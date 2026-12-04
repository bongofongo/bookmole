//! Words a newer build writes into synced columns: this build reads them, keeps them and never
//! loses the row, and never writes a word it does not know.

mod common;
use bookmole::{
    CopyForm, HighlightOrigin, ImportedHighlight, ImportedOutcome, LearnedFrom, NewCopy, PosKind,
    Tenure,
};
use common::{engine, seed_book};

/// A highlight as a newer build would write it, with an origin and a position unit this build
/// does not know.
async fn newer_highlight(e: &bookmole::Engine, book: i64, copy: Option<i64>) -> i64 {
    let copy = copy.map_or("NULL".to_owned(), |c| c.to_string());
    let changed = e
        .storage()
        .write_as_newer_build(&format!(
            "INSERT INTO highlights
                (book_id, text, page, pos0, source, identity_hash, created_at, origin, pos_kind,
                 copy_id)
             VALUES ({book}, 'To be a meaning which is not a meaning', 12, 'q1:0.1,0.2,0.3,0.4',
                     'scanned_margin', 'newer-1', 1, 'scanned_margin', 'pdf_quad', {copy})"
        ))
        .await
        .unwrap();
    assert_eq!(changed, 1);
    e.list_highlights(book)
        .await
        .unwrap()
        .into_iter()
        .find(|h| h.text.starts_with("To be a meaning"))
        .expect("the row is listed")
        .id
}

#[tokio::test]
async fn a_newer_builds_origin_and_position_unit_are_read_and_kept() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    let copy = e
        .storage()
        .create_copy(&NewCopy::new(
            book,
            Some(CopyForm::File),
            Tenure::Own,
            LearnedFrom::User,
        ))
        .await
        .unwrap()
        .id;
    let id = newer_highlight(&e, book, Some(copy)).await;

    let row = e
        .list_highlights(book)
        .await
        .unwrap()
        .into_iter()
        .find(|h| h.id == id)
        .unwrap();
    assert_eq!(
        row.origin,
        HighlightOrigin::Unknown("scanned_margin".into())
    );
    assert_eq!(row.pos_kind, Some(PosKind::Unknown("pdf_quad".into())));

    let facts = e.highlight_origins(book).await.unwrap();
    let fact = facts.iter().find(|f| f.highlight_id == id).unwrap();
    assert_eq!(fact.origin.as_str(), "scanned_margin");
    assert_eq!(
        fact.pos_kind.as_ref().map(PosKind::as_str),
        Some("pdf_quad")
    );

    let positions = e.highlight_positions(book).await.unwrap();
    let at = positions.iter().find(|p| p.highlight_id == id).unwrap();
    assert_eq!(at.pos_kind.as_ref().map(PosKind::as_str), Some("pdf_quad"));
    assert_eq!(at.pos0.as_deref(), Some("q1:0.1,0.2,0.3,0.4"));

    let sources = e.copy_highlight_sources(book).await.unwrap();
    let source = sources
        .iter()
        .find(|s| s.origin.as_str() == "scanned_margin")
        .expect("a source per origin, the unknown one too");
    assert_eq!((source.copy_id, source.last_read_at), (Some(copy), None));

    assert!(
        !e.storage().remove_imported_highlight_row(id).await.unwrap(),
        "a row of an origin this build does not write is never removed by an import"
    );
    assert!(
        e.list_highlights(book)
            .await
            .unwrap()
            .iter()
            .any(|h| h.id == id)
    );
}

#[tokio::test]
async fn a_reimport_keeps_a_position_a_newer_build_rewrote() {
    let (_t, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "Middlemarch").await;
    let mut h = ImportedHighlight::new(HighlightOrigin::Preview, "x", "words");
    h.origin_id = Some("nm-1".into());
    h.page = Some(4);
    h.pos_kind = Some(PosKind::PdfRect);
    h.pos0 = Some("p4:h:1,2".into());
    let ImportedOutcome::Inserted(id) = s.upsert_imported_highlight(book, &h).await.unwrap() else {
        panic!("first import inserts");
    };
    s.write_as_newer_build(&format!(
        "UPDATE highlights SET pos_kind = 'pdf_quad', pos0 = 'q1:0.1', pos1 = 'v2' WHERE id = {id}"
    ))
    .await
    .unwrap();

    assert_eq!(
        s.upsert_imported_highlight(book, &h).await.unwrap(),
        ImportedOutcome::Unchanged(id),
        "a position in a unit this build cannot read is not a change it can see"
    );
    let row = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(row.pos_kind, Some(PosKind::Unknown("pdf_quad".into())));
    let at = e.highlight_positions(book).await.unwrap().remove(0);
    assert_eq!(at.pos0.as_deref(), Some("q1:0.1"));
}

#[tokio::test]
async fn an_import_never_writes_a_word_this_build_does_not_know() {
    let (_t, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "Middlemarch").await;
    let unknown_origin =
        ImportedHighlight::new(HighlightOrigin::Unknown("scanned_margin".into()), "x", "t");
    assert!(
        s.upsert_imported_highlight(book, &unknown_origin)
            .await
            .is_err()
    );
    let mut unknown_unit = ImportedHighlight::new(HighlightOrigin::Preview, "x", "t");
    unknown_unit.pos_kind = Some(PosKind::Unknown("pdf_quad".into()));
    assert!(
        s.upsert_imported_highlight(book, &unknown_unit)
            .await
            .is_err()
    );
    assert!(e.list_highlights(book).await.unwrap().is_empty());
}
