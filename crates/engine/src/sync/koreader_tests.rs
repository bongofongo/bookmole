//! KOReader's highlights between devices: the kind of mark a library imported before marks were
//! read gains, a paging document's highlights, and a highlight whose boundaries moved on the
//! e-reader.

use std::path::{Path, PathBuf};

use super::engine_tests::{Device, converge, create, device, join, sync};
use super::test_server::TestServer;
use crate::storage::NewHighlight;

const PDF: &str = r#"return {
    ["annotations"] = {
        [1] = {
            ["datetime"] = "2026-05-02 11:15:00", DRAWER1
            ["page"] = 3, ["pageno"] = 3,
            ["pos0"] = { ["page"] = 3, ["rotation"] = 0, ["x"] = 96.5, ["y"] = 220.0, ["zoom"] = 1.4 },
            ["pos1"] = { ["page"] = 3, ["rotation"] = 0, ["x"] = 402.0, ["y"] = 236.5, ["zoom"] = 1.4 },
            ["text"] = "a passage on a scanned page",
        },
        [2] = {
            ["datetime"] = "2026-05-02 11:16:00", DRAWER2
            ["page"] = 4, ["pageno"] = 4,
            ["pos0"] = { ["page"] = 4, ["rotation"] = 0, ["x"] = 72.0, ["y"] = 118.25, ["zoom"] = 1.0 },
            ["pos1"] = { ["page"] = 4, ["rotation"] = 0, ["x"] = 388.75, ["y"] = 134.0, ["zoom"] = 1.0 },
            ["text"] = "a second passage",
            ["note"] = "said on the device",
        },
    },
    ["doc_props"] = { ["authors"] = "P. D. Fauthor", ["title"] = "A Scanned Monograph" },
    ["partial_md5_checksum"] = "0123456789abcdef0123456789abcdef",
}"#;

const EPUB: &str = r#"return {
    ["annotations"] = {
        [1] = {
            ["chapter"] = "Prelude", ["datetime"] = "2026-05-01 10:00:00", DRAWER1
            ["pageno"] = 1,
            ["pos0"] = "/body/DocFragment[2]/body/p[1]/text().0",
            ["pos1"] = "/body/DocFragment[2]/body/p[1]/text().42",
            ["text"] = "Who that cares much to know the history of man",
        },
        [2] = {
            ["chapter"] = "Prelude", ["datetime"] = "2026-05-01 10:05:00", DRAWER2
            ["pageno"] = 2,
            ["pos0"] = "/body/DocFragment[2]/body/p[2]/text().0",
            ["pos1"] = "/body/DocFragment[2]/body/p[2]/text().30",
            ["text"] = "Saint Theresa's passionate, ideal nature",
        },
    },
    ["doc_props"] = { ["authors"] = "George Eliot", ["title"] = "Middlemarch" },
}"#;

/// `template` with each highlight's drawer, or none.
fn drawn(template: &str, first: Option<&str>, second: Option<&str>) -> String {
    let put = |d: Option<&str>| d.map_or(String::new(), |d| format!(r#"["drawer"] = "{d}","#));
    template
        .replace("DRAWER1", &put(first))
        .replace("DRAWER2", &put(second))
}

/// The PDF sidecar with its first highlight's start moved on the device: KOReader rewrites
/// `pos0`, `pos1` and the text and keeps the creation time.
fn moved(drawer: Option<&str>) -> String {
    drawn(PDF, drawer, None)
        .replacen(r#"["x"] = 96.5"#, r#"["x"] = 101.25"#, 1)
        .replacen(
            r#""a passage on a scanned page""#,
            r#""passage on a scanned page", ["datetime_updated"] = "2026-05-09 08:00:00""#,
            1,
        )
}

fn write_sdr(d: &Device, name: &str, lua: &str) -> PathBuf {
    let sdr = d.root.join("ko").join(format!("{name}.sdr"));
    std::fs::create_dir_all(&sdr).unwrap();
    std::fs::write(sdr.join(format!("metadata.{name}.lua")), lua).unwrap();
    sdr
}

async fn seed(d: &Device) {
    for (title, author) in [
        ("A Scanned Monograph", "P. D. Fauthor"),
        ("Middlemarch", "George Eliot"),
    ] {
        let book = crate::Book {
            title: Some(title.into()),
            authors: vec![author.into()],
            ..Default::default()
        };
        d.engine.storage().upsert_book(&book, None).await.unwrap();
    }
}

type Row = (i64, String, Option<String>, Option<String>, Option<String>);

/// Every highlight: id, text, position kind, `pos0`, mark.
async fn highlights(d: &Device) -> Vec<Row> {
    sqlx::query_as("SELECT id, text, pos_kind, pos0, mark FROM highlights ORDER BY ko_datetime, id")
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap()
}

/// Every highlight without its row id, which is each computer's own: what two computers that
/// agree hold alike.
async fn shared(d: &Device) -> Vec<(String, Option<String>, Option<String>, Option<String>)> {
    highlights(d)
        .await
        .into_iter()
        .map(|(_, text, kind, pos0, mark)| (text, kind, pos0, mark))
        .collect()
}

/// The fields of highlights this device would send now, sorted.
async fn outbox(d: &Device) -> Vec<String> {
    let replica = crate::sync::replica().unwrap();
    let mut conn = d.engine.storage().pool().acquire().await.unwrap();
    replica.collect(&mut conn).await.unwrap();
    let out = replica.outbox(&mut conn, 100_000).await.unwrap();
    let mut fields: Vec<String> = out
        .changes
        .iter()
        .filter(|c| c.collection == "highlights")
        .map(|c| c.field.clone())
        .collect();
    fields.sort();
    fields
}

/// `(inserted, updated)` of importing one sidecar.
async fn import(d: &Device, sdr: &Path, dry_run: bool) -> (usize, usize) {
    let r = d.engine.import_koreader(sdr, dry_run).await.unwrap();
    assert_eq!(r.imported.len(), 1, "{:?}", r.unmatched);
    (r.imported[0].inserted, r.imported[0].updated)
}

/// A library imported before marks were read: its highlights have none until the next import,
/// which writes only the mark, in place. Its dry run writes nothing.
#[tokio::test]
async fn the_first_import_after_marks_are_read_sets_only_the_mark() {
    let d = device().await;
    seed(&d).await;
    let pdf = write_sdr(&d, "pdf", &drawn(PDF, Some("underscore"), Some("invert")));
    let epub = write_sdr(&d, "epub", &drawn(EPUB, Some("lighten"), Some("strikeout")));
    assert_eq!(import(&d, &pdf, false).await, (2, 0));
    assert_eq!(import(&d, &epub, false).await, (2, 0));
    let before = highlights(&d).await;
    sqlx::query("UPDATE highlights SET mark = NULL")
        .execute(d.engine.storage().pool())
        .await
        .unwrap();

    assert_eq!(import(&d, &epub, true).await, (0, 2));
    assert!(highlights(&d).await.iter().all(|r| r.4.is_none()));
    assert_eq!(import(&d, &epub, false).await, (0, 2));
    assert_eq!(import(&d, &pdf, false).await, (0, 2));
    assert_eq!(highlights(&d).await, before);
    assert_eq!(import(&d, &pdf, false).await, (0, 0));
    assert_eq!(
        before
            .iter()
            .map(|r| (r.2.as_deref(), r.4.as_deref()))
            .collect::<Vec<_>>(),
        [
            (Some("koreader_xpointer"), Some("highlight")),
            (Some("koreader_xpointer"), Some("strikeout")),
            (Some("koreader_page"), Some("underline")),
            (Some("koreader_page"), Some("highlight")),
        ]
    );
}

/// Two devices that both import after marks are read each send one change per highlight, the
/// mark, with the same value, so neither is a conflict; a third import sends nothing.
#[tokio::test]
async fn two_devices_setting_the_marks_at_once_agree() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    seed(&a).await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let pdf_drawn = drawn(PDF, Some("underscore"), Some("lighten"));
    let epub_drawn = drawn(EPUB, Some("lighten"), Some("strikeout"));
    let pdf_a = write_sdr(&a, "pdf", &pdf_drawn);
    let epub_a = write_sdr(&a, "epub", &epub_drawn);
    import(&a, &pdf_a, false).await;
    import(&a, &epub_a, false).await;
    // As imported before marks were read: the drawer only as the colour.
    sqlx::query("UPDATE highlights SET mark = NULL")
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;

    for d in [&a, &b] {
        let pdf = write_sdr(d, "pdf", &pdf_drawn);
        let epub = write_sdr(d, "epub", &epub_drawn);
        assert_eq!(import(d, &pdf, false).await, (0, 2));
        assert_eq!(import(d, &epub, false).await, (0, 2));
        assert_eq!(outbox(d).await, ["mark"; 4]);
    }
    for d in [&a, &b, &a] {
        let got = sync(d, &server).await;
        assert!(got.conflicts.is_empty(), "{:?}", got.conflicts);
        assert!(got.held.is_empty(), "{:?}", got.held);
    }
    converge(&[&a, &b], &server).await;
    assert_eq!(shared(&a).await, shared(&b).await);
    for d in [&a, &b] {
        for name in ["pdf", "epub"] {
            let sdr = d.root.join("ko").join(format!("{name}.sdr"));
            assert_eq!(import(d, &sdr, false).await, (0, 0));
        }
        assert!(outbox(d).await.is_empty());
    }
}

/// A new highlight's mark is written with it, so it travels as part of the one new row; the dry
/// run before writes nothing.
#[tokio::test]
async fn a_new_highlight_carries_its_mark_in_its_first_change() {
    let server = TestServer::default();
    let a = device().await;
    seed(&a).await;
    create(&a, &server).await;
    sync(&a, &server).await;
    let pdf = write_sdr(&a, "pdf", &drawn(PDF, Some("underscore"), None));
    assert_eq!(import(&a, &pdf, true).await, (2, 0));
    assert!(highlights(&a).await.is_empty());
    assert!(outbox(&a).await.is_empty());
    assert_eq!(import(&a, &pdf, false).await, (2, 0));
    let fields = outbox(&a).await;
    let count = |f: &str| fields.iter().filter(|x| *x == f).count();
    assert_eq!(count("text"), 2, "{fields:?}");
    assert!(count("mark") >= 1, "{fields:?}");
    assert!(
        fields.iter().all(|f| count(f) <= 2),
        "no field of a new row goes twice: {fields:?}"
    );
}

/// The PDF's first highlight with its start moved on the device, as an older build imported it:
/// a highlight of its own.
fn moved_as_new() -> NewHighlight {
    let sc = crate::koreader::parse_sidecar(&moved(None)).unwrap();
    sc.highlights[0].clone()
}

/// A highlight moved on the device on two computers before either syncs: both move the one
/// highlight alike, and they agree with nothing held or in conflict. A computer that hears of
/// the move first finds nothing left to do when its own e-reader brings it.
#[tokio::test]
async fn a_highlight_moved_on_the_device_moves_alike_on_every_computer() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    seed(&a).await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let pdf_a = write_sdr(&a, "pdf", &drawn(PDF, Some("lighten"), None));
    import(&a, &pdf_a, false).await;
    converge(&[&a, &b], &server).await;
    let before = [highlights(&a).await, highlights(&b).await];

    for d in [&a, &b] {
        let sdr = write_sdr(d, "pdf", &moved(Some("lighten")));
        assert_eq!(import(d, &sdr, false).await, (0, 1));
    }
    for d in [&a, &b, &a] {
        let got = sync(d, &server).await;
        assert!(got.conflicts.is_empty(), "{:?}", got.conflicts);
        assert!(got.held.is_empty(), "{:?}", got.held);
    }
    converge(&[&a, &b], &server).await;
    for (d, before) in [&a, &b].into_iter().zip(&before) {
        let after = highlights(d).await;
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].0, before[0].0, "the moved highlight keeps its row");
    }
    let after = shared(&a).await;
    assert_eq!(after, shared(&b).await);
    assert_eq!(after[0].0, "passage on a scanned page");
    assert_eq!(after[0].2.as_deref(), Some("3:101.25,220"));

    // A third computer hears of the move before its e-reader brings it.
    let c = device().await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    let sdr = write_sdr(&c, "pdf", &moved(Some("lighten")));
    assert_eq!(import(&c, &sdr, false).await, (0, 0));
    assert!(outbox(&c).await.is_empty());
}

/// A computer still on a build that took a moved highlight for a new one has both; once the
/// move arrives from a computer that moved it, the two share one identity and are one
/// highlight everywhere.
#[tokio::test]
async fn a_move_arriving_where_the_moved_highlight_was_taken_for_new_makes_them_one() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    seed(&a).await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let pdf_a = write_sdr(&a, "pdf", &drawn(PDF, None, None));
    import(&a, &pdf_a, false).await;
    converge(&[&a, &b], &server).await;
    let book: i64 = sqlx::query_scalar("SELECT id FROM books WHERE title = 'A Scanned Monograph'")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    b.engine
        .storage()
        .insert_highlight(book, &moved_as_new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(highlights(&b).await.len(), 3);

    let sdr = write_sdr(&a, "pdf", &moved(None));
    assert_eq!(import(&a, &sdr, false).await, (0, 1));
    for d in [&a, &b, &a] {
        let got = sync(d, &server).await;
        assert!(got.held.is_empty(), "{:?}", got.held);
    }
    converge(&[&a, &b], &server).await;
    let after = shared(&a).await;
    assert_eq!(after, shared(&b).await);
    assert_eq!(
        after.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["passage on a scanned page", "a second passage"]
    );
}

/// The PDF sidecar with its first highlight's end moved on the device, a day after [`moved`]
/// moved its start on another e-reader.
fn end_moved() -> String {
    drawn(PDF, Some("lighten"), None)
        .replacen(r#"["x"] = 402.0"#, r#"["x"] = 350.0"#, 1)
        .replacen(
            r#""a passage on a scanned page""#,
            r#""a passage on a scanned", ["datetime_updated"] = "2026-05-10 09:00:00""#,
            1,
        )
}

/// The first highlight's words and place, and whether its identity is the one they hash to.
async fn first_version(d: &Device) -> (String, String, String, bool) {
    let (text, pos0, pos1, made, identity): (String, String, String, String, String) =
        sqlx::query_as(
            "SELECT text, pos0, pos1, ko_datetime, identity_hash FROM highlights
              ORDER BY ko_datetime LIMIT 1",
        )
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap();
    let own = NewHighlight {
        text: text.clone(),
        chapter: None,
        page: None,
        pos0: Some(pos0.clone()),
        pos1: None,
        ko_datetime: Some(made),
        ko_datetime_updated: None,
        color: None,
        note: None,
        source: "koreader".into(),
    }
    .identity_hash();
    (text, pos0, pos1, own == identity)
}

/// Two e-readers move one highlight differently, one its start and the other its end, and each
/// computer imports its own before either syncs. The highlight's words and place travel as one:
/// every computer holds one device's version whole, never one's start with the other's words, and
/// once each has imported again all hold the later one and nothing more is sent.
#[tokio::test]
async fn two_moves_of_one_highlight_never_mix_and_the_later_is_kept() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    seed(&a).await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let sdr = write_sdr(&a, "pdf", &drawn(PDF, Some("lighten"), None));
    import(&a, &sdr, false).await;
    converge(&[&a, &b], &server).await;

    let start = write_sdr(&a, "pdf", &moved(Some("lighten")));
    let end = write_sdr(&b, "pdf", &end_moved());
    assert_eq!(import(&a, &start, false).await, (0, 1));
    assert_eq!(import(&b, &end, false).await, (0, 1));
    for d in [&a, &b, &a] {
        let got = sync(d, &server).await;
        assert!(got.held.is_empty(), "{:?}", got.held);
    }
    converge(&[&a, &b], &server).await;
    let first = first_version(&a).await;
    assert_eq!(first, first_version(&b).await);
    let versions = [
        ("passage on a scanned page", "3:101.25,220", "3:402,236.5"),
        ("a passage on a scanned", "3:96.5,220", "3:350,236.5"),
    ];
    assert!(
        first.3 && versions.contains(&(first.0.as_str(), first.1.as_str(), first.2.as_str())),
        "one device's version whole: {first:?}"
    );

    for (d, sdr) in [(&a, &start), (&b, &end)] {
        import(d, sdr, false).await;
        sync(d, &server).await;
    }
    converge(&[&a, &b], &server).await;
    let later = (
        "a passage on a scanned".to_string(),
        "3:96.5,220".to_string(),
        "3:350,236.5".to_string(),
        true,
    );
    for d in [&a, &b] {
        assert_eq!(first_version(d).await, later);
    }
    for (d, sdr) in [(&a, &start), (&b, &end)] {
        assert_eq!(import(d, sdr, false).await, (0, 0));
        assert!(outbox(d).await.is_empty());
    }
}
