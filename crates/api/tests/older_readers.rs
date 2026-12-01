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
