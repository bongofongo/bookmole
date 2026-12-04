//! Fields added to a response are nullable: a reader built before them ignores them, and a reader
//! built after them reads an older answer, which lacks them, as `null`.

use bookmole_api::CalibreCopyReportDto;
use serde::Deserialize;

/// What a reader built before the field reads: the struct as it then was. Serde ignores fields a
/// struct does not name.
fn older<T: for<'de> Deserialize<'de>>(newer: &impl serde::Serialize) -> T {
    serde_json::from_value(serde_json::to_value(newer).unwrap()).unwrap()
}

#[test]
fn the_calibre_copys_totals_are_ignored_by_an_older_reader_and_null_from_an_older_build() {
    #[derive(Deserialize)]
    struct Before {
        dry_run: bool,
        entries: Vec<serde_json::Value>,
    }
    let newer = CalibreCopyReportDto {
        dry_run: true,
        owed_since: Some(1),
        done_at: None,
        entries: Vec::new(),
        total_files: Some(2),
        total_bytes: Some(2048),
    };
    let read: Before = older(&newer);
    assert!(read.dry_run && read.entries.is_empty());

    let from_older: CalibreCopyReportDto =
        serde_json::from_str(r#"{"dry_run":true,"owed_since":1,"entries":[]}"#).unwrap();
    assert_eq!(from_older.total_files, None);
    assert_eq!(from_older.total_bytes, None);
}

#[test]
fn a_stored_files_book_title_is_ignored_by_an_older_reader_and_null_from_an_older_build() {
    use bookmole_api::{PresenceDto, StoredFileDto};
    #[derive(Deserialize)]
    struct Before {
        id: i64,
        book_id: Option<i64>,
        presence: PresenceDto,
    }
    let newer = StoredFileDto {
        id: 7,
        book_id: Some(3),
        book_title: Some("Middlemarch".into()),
        format: "epub".into(),
        sha256: "ab".into(),
        size: 4,
        original_name: None,
        added_at: 1,
        unreferenced_since: None,
        rel_path: None,
        path: None,
        presence: PresenceDto::NotHere,
        verified_at: None,
        damaged_at: None,
        planned_path: None,
    };
    let read: Before = older(&newer);
    assert_eq!((read.id, read.book_id), (7, Some(3)));
    assert_eq!(read.presence, PresenceDto::NotHere);

    let mut wire = serde_json::to_value(&newer).unwrap();
    wire.as_object_mut().unwrap().remove("book_title");
    let from_older: StoredFileDto = serde_json::from_value(wire).unwrap();
    assert_eq!(from_older.book_title, None);
}

#[test]
fn a_synced_files_let_go_is_ignored_by_an_older_reader_and_null_from_an_older_build() {
    use bookmole_api::{FileTransferDto, FileTransferKindDto, LetGoDto, SyncedFileDto};
    #[derive(Deserialize)]
    struct Before {
        transfer: FileTransferDto,
    }
    let mut wire = serde_json::json!({
        "file": {
            "id": 7, "format": "epub", "sha256": "ab", "size": 4, "added_at": 1,
            "presence": "present"
        },
        "transfer": { "kind": "idle" },
        "let_go": "ask"
    });
    let newer: SyncedFileDto = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(newer.let_go, Some(LetGoDto::Ask));
    let read: Before = older(&newer);
    assert_eq!(read.transfer.kind, FileTransferKindDto::Idle);

    wire.as_object_mut().unwrap().remove("let_go");
    let from_older: SyncedFileDto = serde_json::from_value(wire).unwrap();
    assert_eq!(from_older.let_go, None);
}

#[test]
fn a_removed_books_ask_and_rescue_are_ignored_by_an_older_reader_and_null_from_an_older_build() {
    use bookmole_api::{BookDto, RemovedBookDto};
    #[derive(Deserialize)]
    struct Before {
        removed_at: i64,
        goes_after: i64,
        newer_work: bool,
        held_isbn: Option<String>,
    }
    let newer = RemovedBookDto {
        book: BookDto {
            title: Some("Middlemarch".into()),
            ..Default::default()
        },
        removed_at: 1,
        goes_after: 2,
        newer_work: true,
        held_isbn: Some("9780141439549".into()),
        now_asked: Some(true),
        rescued_from: Some("Middlemarch".into()),
    };
    let read: Before = older(&newer);
    assert_eq!((read.removed_at, read.goes_after), (1, 2));
    assert!(read.newer_work);
    assert_eq!(read.held_isbn.as_deref(), Some("9780141439549"));

    let mut wire = serde_json::to_value(&newer).unwrap();
    let fields = wire.as_object_mut().unwrap();
    fields.remove("now_asked");
    fields.remove("rescued_from");
    let from_older: RemovedBookDto = serde_json::from_value(wire).unwrap();
    assert_eq!(from_older.now_asked, None);
    assert_eq!(from_older.rescued_from, None);
}

#[test]
fn the_books_late_work_moved_to_are_ignored_by_an_older_reader_and_null_from_an_older_build() {
    use bookmole_api::{GoneBookDto, MovedWorkDto, SyncOutcomeDto};
    #[derive(Deserialize)]
    struct Before {
        late_work_moved: Option<Vec<i64>>,
    }
    let mut wire = serde_json::json!({
        "received": true, "sent": true, "held": [], "conflicts": [], "blocked": false,
        "refused_notes": [], "covers_to_fetch": [],
        "late_work_moved": [7],
        "late_work_moved_books": [{
            "book_id": 7, "title": "Middlemarch",
            "original": { "title": "Middlemarch", "authors": ["George Eliot"] }
        }]
    });
    let newer: SyncOutcomeDto = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(
        newer.late_work_moved_books,
        Some(vec![MovedWorkDto {
            book_id: 7,
            title: "Middlemarch".into(),
            original: GoneBookDto {
                title: "Middlemarch".into(),
                authors: vec!["George Eliot".into()],
            },
        }])
    );
    let read: Before = older(&newer);
    assert_eq!(read.late_work_moved, Some(vec![7]));

    wire.as_object_mut()
        .unwrap()
        .remove("late_work_moved_books");
    let from_older: SyncOutcomeDto = serde_json::from_value(wire).unwrap();
    assert_eq!(from_older.late_work_moved_books, None);
}

#[test]
fn a_books_kind_is_ignored_by_an_older_reader_and_null_from_an_older_build() {
    use bookmole_api::BookDto;
    #[derive(Deserialize)]
    struct Before {
        title: Option<String>,
        series_index: Option<f64>,
    }
    let newer = BookDto {
        title: Some("Middlemarch".into()),
        series_index: Some(1.0),
        kind: Some("paper".into()),
        ..Default::default()
    };
    let read: Before = older(&newer);
    assert_eq!(read.title.as_deref(), Some("Middlemarch"));
    assert_eq!(read.series_index, Some(1.0));

    let mut wire = serde_json::to_value(&newer).unwrap();
    assert_eq!(wire["kind"], "paper");
    wire.as_object_mut().unwrap().remove("kind");
    let from_older: BookDto = serde_json::from_value(wire).unwrap();
    assert_eq!(from_older.kind, None);
}

/// A way two books are alike that a client does not know reads as `other`, so the rest of the
/// listing still reads.
#[test]
fn a_way_books_are_alike_that_a_client_does_not_know_reads_as_other() {
    use bookmole_api::{BookDuplicatesDto, BooksAlikeDto};
    let wire = serde_json::json!({
        "book_ids": [1, 2],
        "alike": ["title_and_author", "same_isni_some_day"],
    });
    let read: BookDuplicatesDto = serde_json::from_value(wire).unwrap();
    assert_eq!(
        read.alike,
        [BooksAlikeDto::TitleAndAuthor, BooksAlikeDto::Other]
    );
    let same = serde_json::to_value(BooksAlikeDto::SameIdentifier).unwrap();
    assert_eq!(same, "same_identifier");
}

/// A file's identifiers are ignored by an older reader and `null` from an older build; a rung,
/// a provider or a source a client does not know reads as `other`.
#[test]
fn a_files_identifiers_and_names_a_client_does_not_know_read_safely() {
    use bookmole_api::{
        FieldClaimDto, FileIdentityDto, FileMatchDto, FoundIdentifierDto, ProviderIdDto, SourceDto,
    };
    #[derive(Deserialize)]
    struct Before {
        sha256: String,
        matched_by: Option<serde_json::Value>,
    }
    let newer = FileIdentityDto {
        path: "/tmp/middlemarch.pdf".into(),
        sha256: "ab".into(),
        partial_md5: "cd".into(),
        format: "pdf".into(),
        size: 4,
        title: Some("Middlemarch".into()),
        page_count: Some(3),
        matched_book_id: Some(7),
        matched_by: Some(FileMatchDto::Identifier),
        candidates: Vec::new(),
        identifiers: Some(vec![FoundIdentifierDto {
            scheme: "doi".into(),
            value: "10.5555/middlemarch.1871".into(),
            found_in: "xmp".into(),
        }]),
        unread: None,
    };
    let read: Before = older(&newer);
    assert_eq!(read.sha256, "ab");
    assert_eq!(read.matched_by, Some(serde_json::json!("identifier")));

    let mut wire = serde_json::to_value(&newer).unwrap();
    wire.as_object_mut().unwrap().remove("identifiers");
    wire["matched_by"] = serde_json::json!("a_rung_from_a_newer_build");
    let from_older: FileIdentityDto = serde_json::from_value(wire).unwrap();
    assert_eq!(from_older.identifiers, None);
    assert_eq!(from_older.matched_by, Some(FileMatchDto::Other));

    let names: Vec<ProviderIdDto> = serde_json::from_value(serde_json::json!([
        "crossref",
        "arxiv",
        "openalex",
        "somewhere_new"
    ]))
    .unwrap();
    assert_eq!(
        names,
        [
            ProviderIdDto::Crossref,
            ProviderIdDto::Arxiv,
            ProviderIdDto::Openalex,
            ProviderIdDto::Other
        ]
    );
    let sources: Vec<SourceDto> =
        serde_json::from_value(serde_json::json!(["crossref", "openalex", "somewhere_new"]))
            .unwrap();
    assert_eq!(
        sources,
        [SourceDto::Crossref, SourceDto::Openalex, SourceDto::Other]
    );

    let claim = FieldClaimDto {
        field: "title".into(),
        provider: ProviderIdDto::Other,
    };
    assert!(
        bookmole::FieldClaim::try_from(claim).is_err(),
        "a request naming a provider this build does not know is refused"
    );
}

/// An offered record this build cannot read arrives as `null`, the offer itself still read; a
/// record naming a provider this build does not know is refused where it is sent back to save.
#[test]
fn an_item_record_a_client_cannot_read_degrades_and_is_not_saved() {
    use bookmole_api::{ItemRecordDto, ItemSuggestionDto, ProviderIdDto};
    let wire = serde_json::json!({
        "id": 3,
        "book_id": 7,
        "provider": "somewhere-new",
        "key": "doi:10.5555/middlemarch.1",
        "found_at": 1,
    });
    let offer: ItemSuggestionDto = serde_json::from_value(wire).unwrap();
    assert_eq!((offer.id, offer.record), (3, None));

    let record: ItemRecordDto = serde_json::from_value(serde_json::json!({
        "provider": "somewhere_new",
        "key": "doi:10.5555/middlemarch.1",
        "book": { "title": "Middlemarch" },
        "claims": [],
        "fields": [],
        "identifiers": [{ "scheme": "doi", "value": "10.5555/middlemarch.1" }],
        "related": [],
    }))
    .unwrap();
    assert_eq!(record.provider, ProviderIdDto::Other);
    assert!(bookmole::ItemRecord::try_from(record).is_err());
}

#[test]
fn what_identified_an_imported_file_is_ignored_by_an_older_reader_and_null_from_an_older_build() {
    #[derive(Deserialize)]
    struct Before {
        created_book: bool,
        book_id: Option<i64>,
    }
    let newer: bookmole_api::FileImportReportDto = serde_json::from_value(serde_json::json!({
        "outcome": "stored",
        "book_id": 7,
        "created_book": true,
        "sha256": "00",
        "identified_by": {"scheme": "doi", "value": "10.5555/middlemarch.1", "found_in": "xmp"},
    }))
    .unwrap();
    assert_eq!(
        newer.identified_by.as_ref().map(|f| f.found_in.as_str()),
        Some("xmp")
    );
    let read: Before = older(&newer);
    assert!(read.created_book);
    assert_eq!(read.book_id, Some(7));

    let from_older: bookmole_api::FileImportReportDto = serde_json::from_str(
        r#"{"outcome":"stored","book_id":7,"created_book":true,"sha256":"00"}"#,
    )
    .unwrap();
    assert!(from_older.identified_by.is_none());
}

#[test]
fn why_a_pdf_was_not_read_is_ignored_by_an_older_reader_and_null_from_an_older_build() {
    use bookmole_api::{FileIdentityDto, FileImportReportDto, PdfUnreadDto};
    #[derive(Deserialize)]
    struct Before {
        created_book: bool,
    }
    let newer: FileImportReportDto = serde_json::from_value(serde_json::json!({
        "outcome": "stored",
        "book_id": 7,
        "created_book": true,
        "sha256": "00",
        "unread": "too_large",
    }))
    .unwrap();
    assert_eq!(newer.unread, Some(PdfUnreadDto::TooLarge));
    assert_eq!(serde_json::to_value(&newer).unwrap()["unread"], "too_large");
    let read: Before = older(&newer);
    assert!(read.created_book);

    let from_older: FileImportReportDto = serde_json::from_str(
        r#"{"outcome":"stored","book_id":7,"created_book":true,"sha256":"00"}"#,
    )
    .unwrap();
    assert_eq!(from_older.unread, None);

    let identity: FileIdentityDto = serde_json::from_value(serde_json::json!({
        "path": "/tmp/middlemarch.pdf",
        "sha256": "ab",
        "partial_md5": "cd",
        "format": "pdf",
        "size": 4,
        "unread": "a_reason_from_a_newer_build",
    }))
    .unwrap();
    assert_eq!(identity.unread, Some(PdfUnreadDto::Other));
}

#[test]
fn a_position_unit_a_client_does_not_know_keeps_its_word_and_known_ones_round_trip() {
    let newer: bookmole_api::HighlightPositionDto = serde_json::from_value(serde_json::json!({
        "highlight_id": 3,
        "page": 12,
        "pos_kind": "audiobook_second",
        "pos0": "61.5",
    }))
    .unwrap();
    assert_eq!(
        newer.pos_kind,
        Some(bookmole_api::PosKindDto::Other("audiobook_second".into()))
    );
    assert_eq!(newer.pos0.as_deref(), Some("61.5"));
    let json = serde_json::to_value(&newer).unwrap();
    assert_eq!(json["pos_kind"], "audiobook_second");

    let known = bookmole_api::HighlightPositionDto {
        highlight_id: 3,
        page: Some(12),
        pos_kind: Some(bookmole_api::PosKindDto::PdfRect),
        pos0: Some("p12:quad:1 2 3 4".into()),
    };
    let json = serde_json::to_value(&known).unwrap();
    assert_eq!(json["pos_kind"], "pdf_rect");
    assert_eq!(
        serde_json::from_value::<bookmole_api::HighlightPositionDto>(json).unwrap(),
        known
    );
    let absent: bookmole_api::HighlightPositionDto =
        serde_json::from_str(r#"{"highlight_id":3}"#).unwrap();
    assert_eq!(absent.pos_kind, None);
}

#[test]
fn whether_a_lookup_asked_anyone_is_ignored_by_an_older_reader_and_false_from_an_older_build() {
    #[derive(Deserialize)]
    struct Before {
        results: Vec<serde_json::Value>,
    }
    let newer = bookmole_api::ItemLookupDto {
        results: Vec::new(),
        warnings: Vec::new(),
        none_asked: true,
    };
    let read: Before = older(&newer);
    assert!(read.results.is_empty());
    let from_older: bookmole_api::ItemLookupDto =
        serde_json::from_str(r#"{"results":[],"warnings":[]}"#).unwrap();
    assert!(!from_older.none_asked);
}

#[test]
fn a_highlights_page_label_and_mark_are_ignored_by_an_older_reader_and_null_from_an_older_build() {
    use bookmole_api::{HighlightDto, HighlightMarkDto};
    #[derive(Deserialize)]
    struct Before {
        id: i64,
        text: String,
    }
    let older_answer = serde_json::json!({
        "id": 3, "book_id": 1, "text": "Marked in Middlemarch.", "source": "preview",
        "created_at": 0,
    });
    let from_older: HighlightDto = serde_json::from_value(older_answer.clone()).unwrap();
    assert_eq!(from_older.page_label, None);
    assert_eq!(from_older.mark, None);

    let newer = HighlightDto {
        page_label: Some("xiv".into()),
        mark: Some(HighlightMarkDto::Underline),
        ..from_older
    };
    let json = serde_json::to_value(&newer).unwrap();
    assert_eq!(json["page_label"], "xiv");
    assert_eq!(json["mark"], "underline");
    let read: Before = older(&newer);
    assert_eq!((read.id, read.text.as_str()), (3, "Marked in Middlemarch."));
    assert_eq!(serde_json::from_value::<HighlightDto>(json).unwrap(), newer);

    let mut unknown = older_answer;
    unknown["mark"] = "squiggle".into();
    unknown["page_label"] = "A-3".into();
    let read: HighlightDto = serde_json::from_value(unknown).unwrap();
    assert_eq!(
        read.mark, None,
        "a kind of mark a client does not know reads as none"
    );
    assert_eq!(read.page_label.as_deref(), Some("A-3"));
}

#[test]
fn an_app_a_client_does_not_know_reads_as_other_with_its_word() {
    use bookmole_api::{HighlightOriginDto, HighlightOriginFactDto};
    let fact: HighlightOriginFactDto = serde_json::from_value(serde_json::json!({
        "highlight_id": 3,
        "origin": "somewhere_new",
        "on_this_computer": false,
        "text_unavailable": false,
    }))
    .unwrap();
    assert_eq!(
        fact.origin,
        HighlightOriginDto::Other("somewhere_new".into())
    );
    assert_eq!(
        serde_json::from_str::<HighlightOriginDto>(r#""preview""#).unwrap(),
        HighlightOriginDto::Preview
    );
    assert_eq!(
        serde_json::from_str::<HighlightOriginDto>(r#""zotero""#).unwrap(),
        HighlightOriginDto::Zotero
    );
}
