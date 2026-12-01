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
