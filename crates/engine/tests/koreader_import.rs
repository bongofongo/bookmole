//! Data-driven KOReader import harness over `tests/fixtures/koreader/`: golden snapshots,
//! idempotent re-import, superset re-import, and non-fatal malformed input.
//! Regenerate goldens with `UPDATE_GOLDEN=1` or `make golden`.

use std::path::{Path, PathBuf};

use bookmole::koreader::{self, parse_sidecar};
use bookmole::{Book, Diagnostic, DiagnosticKind, Storage};
use serde_json::{Value, json};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/koreader")
}

fn synthetic_dir() -> PathBuf {
    fixtures_root().join("synthetic")
}

fn manifest() -> Value {
    let raw =
        std::fs::read_to_string(fixtures_root().join("manifest.json")).expect("read manifest.json");
    let m: Value = serde_json::from_str(&raw).expect("parse manifest.json");
    m["fixtures"].clone()
}

fn synthetic_fixtures() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(synthetic_dir())
        .expect("read synthetic dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sdr"))
        .collect();
    names.sort();
    names
}

async fn mem_storage() -> Storage {
    Storage::connect("sqlite::memory:")
        .await
        .expect("open in-memory db")
}

async fn seed_books(storage: &Storage, books: &Value) {
    let Some(arr) = books.as_array() else { return };
    for b in arr {
        let authors = b["authors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        storage
            .upsert_book(
                &Book {
                    title: b["title"].as_str().map(str::to_owned),
                    authors,
                    // Optional; without an ISBN on the seeded book the sibling-epub match path is never exercised.
                    isbn_10: b["isbn_10"].as_str().map(str::to_owned),
                    isbn_13: b["isbn_13"].as_str().map(str::to_owned),
                    language: b["language"].as_str().map(str::to_owned),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("seed book");
    }
}

async fn highlight_rows(storage: &Storage, book_id: i64) -> Value {
    let rows = storage
        .list_highlights(book_id)
        .await
        .expect("list highlights");
    Value::Array(
        rows.into_iter()
            .map(|h| {
                json!({
                    "text": h.text,
                    "chapter": h.chapter,
                    "page": h.page,
                    // Keyed `note` after the sidecar's name; `annotation` is absent because import never writes it.
                    "note": h.origin_note,
                    "ko_datetime": h.ko_datetime,
                })
            })
            .collect(),
    )
}

async fn flashcard_words(storage: &Storage, book_id: i64) -> Vec<String> {
    let mut words: Vec<String> = storage
        .list_flashcards_for_book(book_id)
        .await
        .expect("list flashcards")
        .into_iter()
        .map(|f| f.word)
        .collect();
    words.sort();
    words
}

/// Names which degradation fired plus any count, never `Display` (it prints absolute paths).
/// The catch-all panics so a new diagnostic must be taught here on purpose.
fn warning_name(d: &Diagnostic) -> String {
    match &d.kind {
        DiagnosticKind::NoSidecarsFound { .. } => "NoSidecarsFound".to_string(),
        DiagnosticKind::SidecarUnreadable { .. } => "SidecarUnreadable".to_string(),
        DiagnosticKind::SidecarUnparsable { .. } => "SidecarUnparsable".to_string(),
        DiagnosticKind::SidecarNotIdentified { .. } => "SidecarNotIdentified".to_string(),
        DiagnosticKind::UnknownDeviceStatus { .. } => "UnknownDeviceStatus".to_string(),
        DiagnosticKind::SidecarAnchorsUnsupported { entries, .. } => {
            format!("SidecarAnchorsUnsupported({entries})")
        }
        other => {
            panic!("koreader::import produced a diagnostic this harness cannot name: {other:?}")
        }
    }
}

async fn import_to_golden(fixture: &str, books: &Value) -> (Storage, Value) {
    let storage = mem_storage().await;
    seed_books(&storage, books).await;
    let dir = synthetic_dir().join(fixture);
    let report = koreader::import(&storage, &dir, false)
        .await
        .expect("import");

    let mut imported = Vec::new();
    for s in &report.imported {
        imported.push(json!({
            "book_title": s.book_title,
            "inserted": s.inserted,
            "updated": s.updated,
            "skipped": s.skipped,
            "flashcards": s.flashcards,
            // Recorded because the fuzzy title fallback silently masks a broken sibling-epub ISBN match.
            "matched_by": s.matched_by.to_string(),
            "percent_finished": s.percent_finished,
            "status": s.status.as_ref().map(|s| s.to_string()),
            "rating": s.rating,
            "highlights": highlight_rows(&storage, s.book_id).await,
            "flashcard_words": flashcard_words(&storage, s.book_id).await,
        }));
    }
    let unmatched: Vec<Value> = report
        .unmatched
        .iter()
        .map(|u| json!({ "title": u.title }))
        .collect();

    let mut warnings: Vec<String> = report.warnings.iter().map(warning_name).collect();
    warnings.sort();

    let golden = json!({
        "imported": imported,
        "unmatched": unmatched,
        "warnings": warnings,
    });
    (storage, golden)
}

fn golden_path(fixture: &str) -> PathBuf {
    let stem = fixture.strip_suffix(".sdr").unwrap_or(fixture);
    fixtures_root()
        .join("expected")
        .join(format!("{stem}.json"))
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).expect("serialize json")
}

#[tokio::test]
async fn import_matches_golden() {
    let update = std::env::var("UPDATE_GOLDEN").is_ok();
    let man = manifest();
    let mut failures = Vec::new();
    let mut produced: Vec<PathBuf> = Vec::new();

    for fixture in synthetic_fixtures() {
        let books = man
            .get(&fixture)
            .and_then(|f| f.get("books"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        let (_s, actual) = import_to_golden(&fixture, &books).await;
        let path = golden_path(&fixture);

        if update {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("{}\n", pretty(&actual))).unwrap();
            produced.push(path);
            continue;
        }

        let expected_raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => {
                failures.push(format!(
                    "{fixture}: missing golden {} — run `make golden`",
                    path.display()
                ));
                continue;
            }
        };
        let expected: Value = serde_json::from_str(&expected_raw).expect("parse golden");
        if expected != actual {
            failures.push(format!(
                "{fixture}: golden mismatch\n--- expected ---\n{}\n--- actual ---\n{}",
                pretty(&expected),
                pretty(&actual)
            ));
        }
    }

    if update {
        let expected_dir = fixtures_root().join("expected");
        let mut stale = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&expected_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) == Some("json") && !produced.contains(&p)
                {
                    stale.push(p);
                }
            }
        }
        stale.sort();
        for p in &stale {
            std::fs::remove_file(p).expect("remove stale golden");
            eprintln!("UPDATE_GOLDEN: removed stale golden {}", p.display());
        }
        eprintln!(
            "UPDATE_GOLDEN: rewrote {} golden snapshots.",
            produced.len()
        );
        return;
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[tokio::test]
async fn fixtures_match_by_the_method_the_manifest_expects() {
    let man = manifest();
    let mut checked = 0;

    for fixture in synthetic_fixtures() {
        let Some(want) = man
            .get(&fixture)
            .and_then(|f| f.get("expect"))
            .and_then(|e| e.get("match_via"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let books = man
            .get(&fixture)
            .and_then(|f| f.get("books"))
            .cloned()
            .unwrap_or_else(|| json!([]));

        let storage = mem_storage().await;
        seed_books(&storage, &books).await;
        let report = koreader::import(&storage, &synthetic_dir().join(&fixture), false)
            .await
            .expect("import");

        assert_eq!(
            report.imported.len(),
            1,
            "{fixture}: expected exactly one matched book, got {:?}",
            report.imported
        );
        assert_eq!(
            report.imported[0].matched_by.to_string(),
            want,
            "{fixture}: matched by the wrong method"
        );
        checked += 1;
    }

    assert!(
        checked > 0,
        "no fixture declares expect.match_via — the ISBN branch is unguarded"
    );
}

/// No fixture can expect `match_via: "md5"` on a first import, so import twice and assert the
/// second pass used the recorded link.
#[tokio::test]
async fn a_second_import_matches_on_the_link_it_recorded() {
    let fixture = "Gen-Stats.sdr";
    let man = manifest();
    let books = man
        .get(fixture)
        .and_then(|f| f.get("books"))
        .cloned()
        .expect("Gen-Stats must be in the manifest");

    let storage = mem_storage().await;
    seed_books(&storage, &books).await;
    let dir = synthetic_dir().join(fixture);

    let first = koreader::import(&storage, &dir, false)
        .await
        .expect("first");
    assert_eq!(
        first.imported[0].matched_by.to_string(),
        "title",
        "nothing is recorded yet, so the first pass can only guess"
    );

    // Mirrors the fixture's root `partial_md5_checksum`; fails if `Gen-Stats` loses that key.
    let linked = storage
        .find_book_by_partial_md5("9f2c4e6a8b0d1357911d3f5b7d9f1a3c")
        .await
        .expect("lookup");
    assert_eq!(
        linked.and_then(|b| b.id),
        Some(first.imported[0].book_id),
        "the import must record the link it just made"
    );

    let second = koreader::import(&storage, &dir, false)
        .await
        .expect("second");
    assert_eq!(second.imported[0].matched_by.to_string(), "md5");
    assert_eq!(second.imported[0].inserted, 0);
}

#[tokio::test]
async fn reimport_is_strictly_idempotent() {
    let man = manifest();
    for fixture in synthetic_fixtures() {
        let books = man
            .get(&fixture)
            .and_then(|f| f.get("books"))
            .cloned()
            .unwrap_or_else(|| json!([]));

        let storage = mem_storage().await;
        seed_books(&storage, &books).await;
        let dir = synthetic_dir().join(&fixture);

        let first = koreader::import(&storage, &dir, false)
            .await
            .expect("first import");
        if first.imported.iter().all(|s| s.inserted == 0) {
            continue;
        }

        let mut before = Vec::new();
        for s in &first.imported {
            before.push((
                s.book_id,
                highlight_rows(&storage, s.book_id).await,
                flashcard_words(&storage, s.book_id).await,
            ));
        }

        let second = koreader::import(&storage, &dir, false)
            .await
            .expect("second import");
        for s in &second.imported {
            assert_eq!(s.inserted, 0, "{fixture}: re-import inserted rows");
            assert_eq!(s.updated, 0, "{fixture}: re-import refreshed rows");
        }
        // Skipped on re-import is `inserted + skipped` of the first run: a sidecar can duplicate its
        // own entries.
        let first_seen: usize = first.imported.iter().map(|s| s.inserted + s.skipped).sum();
        let second_skipped: usize = second.imported.iter().map(|s| s.skipped).sum();
        assert_eq!(
            first_seen, second_skipped,
            "{fixture}: re-import did not skip every entry it saw"
        );

        for (book_id, hl, cards) in before {
            assert_eq!(
                hl,
                highlight_rows(&storage, book_id).await,
                "{fixture}: highlights changed"
            );
            assert_eq!(
                cards,
                flashcard_words(&storage, book_id).await,
                "{fixture}: flashcards changed"
            );
        }
    }
}

#[tokio::test]
async fn appends_only_new_on_partial_reimport() {
    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;

    let base = synthetic_dir().join("Middlemarch.sdr");
    let first = koreader::import(&storage, &base, false)
        .await
        .expect("base import");
    let book_id = first.imported[0].book_id;
    let base_inserted = first.imported[0].inserted;
    let before = highlight_rows(&storage, book_id).await;

    let superset_dir = synthetic_dir().join("variants/Middlemarch-Superset.sdr");
    let second = koreader::import(&storage, &superset_dir, false)
        .await
        .expect("superset import");

    let s = &second.imported[0];
    assert_eq!(s.inserted, 1, "exactly one new highlight expected");
    assert_eq!(s.skipped, base_inserted, "all originals should be skipped");

    let after = highlight_rows(&storage, book_id).await;
    let before_arr = before.as_array().unwrap();
    let after_arr = after.as_array().unwrap();
    assert_eq!(after_arr.len(), before_arr.len() + 1);
    for row in before_arr {
        assert!(
            after_arr.contains(row),
            "an original highlight went missing"
        );
    }
    assert!(
        after_arr
            .iter()
            .any(|r| r["text"] == "A brand new highlight added later."),
        "new highlight not stored"
    );
}

#[tokio::test]
async fn device_edits_refresh_but_ours_survive() {
    const EDITED: &str = "We are all of us born in moral stupidity.";

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;

    let first = koreader::import(&storage, &synthetic_dir().join("Middlemarch.sdr"), false)
        .await
        .expect("base import");
    let book_id = first.imported[0].book_id;
    assert_eq!(first.imported[0].updated, 0, "nothing to refresh yet");

    let before: Vec<_> = storage.list_highlights(book_id).await.expect("list");
    let target = before
        .iter()
        .find(|h| h.text == EDITED)
        .expect("the highlight the variant edits");
    storage
        .set_annotation(target.id, Some("mine, and not the device's business"))
        .await
        .expect("annotate");

    let second = koreader::import(
        &storage,
        &synthetic_dir().join("variants/Middlemarch-NoteEdited.sdr"),
        false,
    )
    .await
    .expect("edited import");

    let s = &second.imported[0];
    assert_eq!(s.inserted, 0, "an edited note is not a new highlight");
    assert_eq!(s.updated, 1, "exactly the one edited row");
    assert_eq!(s.skipped, before.len() - 1, "the rest are untouched");

    let after = storage.list_highlights(book_id).await.expect("list");
    assert_eq!(after.len(), before.len(), "no row was added or lost");

    let refreshed = after
        .iter()
        .find(|h| h.text == EDITED)
        .expect("still there");
    assert_eq!(
        refreshed.origin_note.as_deref(),
        Some("Rewritten on the device weeks later.")
    );
    assert_eq!(
        refreshed.annotation.as_deref(),
        Some("mine, and not the device's business")
    );
    assert_eq!(refreshed.source, target.source, "provenance is not payload");
    assert_eq!(
        refreshed.created_at, target.created_at,
        "created_at is when WE stored it; a refresh must not restamp it"
    );
    assert_eq!(refreshed.text, target.text, "highlight text is frozen");
}

/// `notes.highlight_id` and `flashcards.highlight_id` are foreign keys, so a delete-and-reinsert
/// refresh would null note anchors and cascade flashcards away.
#[tokio::test]
async fn highlight_ids_are_stable_across_refresh() {
    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;

    let first = koreader::import(&storage, &synthetic_dir().join("Middlemarch.sdr"), false)
        .await
        .expect("base import");
    let book_id = first.imported[0].book_id;

    let ids_before: Vec<i64> = storage
        .list_highlights(book_id)
        .await
        .expect("list")
        .iter()
        .map(|h| h.id)
        .collect();
    let cards_before = flashcard_words(&storage, book_id).await;
    assert!(!ids_before.is_empty(), "nothing to keep stable");
    assert!(
        !cards_before.is_empty(),
        "the FK that would cascade is unused"
    );

    koreader::import(
        &storage,
        &synthetic_dir().join("variants/Middlemarch-NoteEdited.sdr"),
        false,
    )
    .await
    .expect("edited import");

    let ids_after: Vec<i64> = storage
        .list_highlights(book_id)
        .await
        .expect("list")
        .iter()
        .map(|h| h.id)
        .collect();
    assert_eq!(ids_before, ids_after, "a refresh must update in place");
    assert_eq!(
        cards_before,
        flashcard_words(&storage, book_id).await,
        "flashcards hang off highlight_id and would have cascaded away"
    );
}

#[tokio::test]
async fn pdf_anchors_import_at_a_page_and_a_point_and_the_rest_are_reported() {
    use bookmole::{HighlightMark, PosKind};

    let fixture = "Gen-Pdf-Anchors.sdr";
    let man = manifest();
    let books = man
        .get(fixture)
        .and_then(|f| f.get("books"))
        .cloned()
        .expect("Gen-Pdf-Anchors must be in the manifest");

    let storage = mem_storage().await;
    seed_books(&storage, &books).await;
    let report = koreader::import(&storage, &synthetic_dir().join(fixture), false)
        .await
        .expect("a PDF sidecar must not abort an import");

    assert_eq!(report.imported.len(), 1, "the sidecar must still match");
    assert_eq!(report.imported[0].inserted, 3);
    assert!(report.unmatched.is_empty());

    let anchors: Vec<usize> = report
        .warnings
        .iter()
        .filter_map(|d| match d.kind {
            DiagnosticKind::SidecarAnchorsUnsupported { entries, .. } => Some(entries),
            _ => None,
        })
        .collect();
    assert_eq!(
        anchors,
        vec![1],
        "one diagnostic naming the one highlight with no point, got {:?}",
        report.warnings
    );
    assert_eq!(report.warnings.len(), 1);
    let text = report.warnings[0].to_string();
    assert!(text.contains("metadata.pdf.lua"), "no path in {text:?}");

    let book_id = report.imported[0].book_id;
    let stored = storage.list_highlights(book_id).await.expect("list");
    let mut read: Vec<_> = stored
        .iter()
        .map(|h| (h.page, h.pos_kind.clone(), h.mark, h.origin_note.clone()))
        .collect();
    read.sort_by_key(|r| r.0);
    assert_eq!(
        read,
        [
            (
                Some(3),
                Some(PosKind::KoreaderPage),
                Some(HighlightMark::Highlight),
                None
            ),
            (
                Some(4),
                Some(PosKind::KoreaderPage),
                Some(HighlightMark::Underline),
                Some("a note on a PDF highlight goes with it".into())
            ),
            (
                Some(9),
                Some(PosKind::KoreaderPage),
                Some(HighlightMark::Highlight),
                None
            ),
        ]
    );
    let mut places: Vec<Option<String>> = storage
        .highlight_positions(book_id)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.pos0)
        .collect();
    places.sort();
    assert_eq!(
        places,
        [
            Some("3:96.5,220".to_string()),
            Some("4:72,118.25".to_string()),
            Some("9:110,512.5".to_string()),
        ]
    );

    let again = koreader::import(&storage, &synthetic_dir().join(fixture), false)
        .await
        .expect("re-import");
    assert_eq!(
        (again.imported[0].inserted, again.imported[0].updated),
        (0, 0)
    );
}

/// A drawer changed on the device changes the kind of mark on a re-import, in place, and the
/// dry run before it counts it as the import does.
#[tokio::test]
async fn a_drawer_changed_on_the_device_changes_the_mark_in_place() {
    use bookmole::HighlightMark;

    let fixture = "Gen-Pdf-Anchors.sdr";
    let books = manifest()
        .get(fixture)
        .and_then(|f| f.get("books"))
        .cloned()
        .unwrap();
    let storage = mem_storage().await;
    seed_books(&storage, &books).await;
    let tmp = tempfile::tempdir().unwrap();
    let sdr = tmp.path().join(fixture);
    std::fs::create_dir_all(&sdr).unwrap();
    let lua =
        std::fs::read_to_string(synthetic_dir().join(fixture).join("metadata.pdf.lua")).unwrap();
    std::fs::write(sdr.join("metadata.pdf.lua"), &lua).unwrap();
    let first = koreader::import(&storage, &sdr, false).await.unwrap();
    let book_id = first.imported[0].book_id;
    let ids: Vec<i64> = storage
        .list_highlights(book_id)
        .await
        .unwrap()
        .iter()
        .map(|h| h.id)
        .collect();

    let restruck = lua.replacen(
        r#"["drawer"] = "underscore""#,
        r#"["drawer"] = "strikeout""#,
        1,
    );
    assert_ne!(restruck, lua);
    std::fs::write(sdr.join("metadata.pdf.lua"), &restruck).unwrap();
    let dry = koreader::import(&storage, &sdr, true).await.unwrap();
    let wet = koreader::import(&storage, &sdr, false).await.unwrap();
    for r in [&dry, &wet] {
        assert_eq!((r.imported[0].inserted, r.imported[0].updated), (0, 1));
    }
    let stored = storage.list_highlights(book_id).await.unwrap();
    assert_eq!(stored.iter().map(|h| h.id).collect::<Vec<_>>(), ids);
    let page_4 = stored.iter().find(|h| h.page == Some(4)).unwrap();
    assert_eq!(page_4.mark, Some(HighlightMark::Strikeout));
}

/// A sidecar of Middlemarch holding the given highlights, each `(made, pos0, pos1, text)`, with
/// the positions as Lua values, all last changed on the device at [`CHANGED`].
fn middlemarch_sidecar(highlights: &[(&str, &str, &str, &str)]) -> String {
    middlemarch_sidecar_changed(Some(CHANGED), highlights)
}

/// [`middlemarch_sidecar`] with every highlight last changed on the device at `changed`, or
/// never.
fn middlemarch_sidecar_changed(
    changed: Option<&str>,
    highlights: &[(&str, &str, &str, &str)],
) -> String {
    let each: Vec<_> = highlights
        .iter()
        .map(|&(made, pos0, pos1, text)| (changed, made, pos0, pos1, text))
        .collect();
    middlemarch_sidecar_each(&each)
}

/// [`middlemarch_sidecar`] with each highlight `(changed, made, pos0, pos1, text)` last changed
/// on the device at its own `changed`, or never.
fn middlemarch_sidecar_each(highlights: &[(Option<&str>, &str, &str, &str, &str)]) -> String {
    let entries: String = highlights
        .iter()
        .enumerate()
        .map(|(i, (changed, made, pos0, pos1, text))| {
            let changed = changed.map_or(String::new(), |c| {
                format!(r#"["datetime_updated"] = "{c}","#)
            });
            format!(
                r#"        [{n}] = {{
            ["datetime"] = "{made}",
            {changed}
            ["drawer"] = "lighten",
            ["pageno"] = 42,
            ["pos0"] = {pos0},
            ["pos1"] = {pos1},
            ["text"] = "{text}",
        }},
"#,
                n = i + 1
            )
        })
        .collect();
    format!(
        r#"return {{
    ["annotations"] = {{
{entries}    }},
    ["doc_props"] = {{ ["authors"] = "George Eliot", ["title"] = "Middlemarch" }},
}}"#
    )
}

/// Imports `lua` as Middlemarch's sidecar, dry and then for real, and returns both reports'
/// `(inserted, updated)`.
async fn import_twice(storage: &Storage, sdr: &Path, lua: &str) -> [(usize, usize); 2] {
    std::fs::write(sdr.join("metadata.epub.lua"), lua).unwrap();
    let mut out = [(0, 0); 2];
    for (i, dry) in [true, false].into_iter().enumerate() {
        let r = koreader::import(storage, sdr, dry).await.unwrap();
        out[i] = (r.imported[0].inserted, r.imported[0].updated);
    }
    out
}

const MADE: &str = "2026-01-05 21:14:08";
const OTHER: &str = "2026-01-06 08:02:11";
/// When [`middlemarch_sidecar`]'s highlights were last changed on the device.
const CHANGED: &str = "2026-03-01 12:00:00";
/// A later change on the device: KOReader stamps `datetime_updated` when a boundary moves.
const MOVED: &str = "2026-03-09 08:00:00";

/// KOReader's buttons that move a highlight's start or end rewrite its `pos0`, `pos1` and text,
/// keep its creation time and stamp the change. That is the same highlight moved, in a book that
/// reflows and in one that pages: the import moves it in place, with what the reader made of it.
#[tokio::test]
async fn a_highlight_whose_boundaries_moved_on_the_device_is_moved_not_doubled() {
    let cases = [
        (
            r#""/body/DocFragment[8]/body/p[12]/text().0""#,
            r#""/body/DocFragment[8]/body/p[12]/text().57""#,
            r#""/body/DocFragment[8]/body/p[12]/text().7""#,
            "We are all of us born in moral stupidity.",
            "all of us born in moral stupidity, taking the world as an udder",
        ),
        (
            r#"{ ["page"] = 3, ["x"] = 96.5, ["y"] = 220 }"#,
            r#"{ ["page"] = 3, ["x"] = 402, ["y"] = 236.5 }"#,
            r#"{ ["page"] = 3, ["x"] = 120.25, ["y"] = 220 }"#,
            "a passage on a scanned page",
            "passage on a scanned page, and its palimpsest",
        ),
    ];
    for (pos0, pos1, moved_pos0, text, moved_text) in cases {
        let new_word = moved_text.rsplit(' ').next().unwrap();
        let storage = mem_storage().await;
        seed_books(
            &storage,
            &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
        )
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        let other = (OTHER, pos1, pos1, "a second highlight nobody moved");
        let first = middlemarch_sidecar(&[(MADE, pos0, pos1, text), other]);
        assert_eq!(import_twice(&storage, &sdr, &first).await[1], (2, 0));
        let book_id = koreader::import(&storage, &sdr, true)
            .await
            .unwrap()
            .imported[0]
            .book_id;
        let before = storage.list_highlights(book_id).await.unwrap();
        let kept = before.iter().find(|h| h.text == text).unwrap();
        storage
            .set_annotation(kept.id, Some("the reader's own"))
            .await
            .unwrap();

        // KOReader stamps only the highlight it moved; the other keeps its version.
        let moved = middlemarch_sidecar_each(&[
            (Some(MOVED), MADE, moved_pos0, pos1, moved_text),
            (Some(CHANGED), other.0, other.1, other.2, other.3),
        ]);
        assert_eq!(
            import_twice(&storage, &sdr, &moved).await,
            [(0, 1), (0, 1)],
            "{text}: the dry run and the import agree it is one highlight moved"
        );
        let after = storage.list_highlights(book_id).await.unwrap();
        assert_eq!(after.len(), 2, "{text}: {after:#?}");
        let now = after.iter().find(|h| h.id == kept.id).unwrap();
        assert_eq!(now.text, moved_text);
        assert_eq!(now.pos_kind, kept.pos_kind);
        assert_eq!(now.annotation.as_deref(), Some("the reader's own"));
        assert_eq!(now.created_at, kept.created_at);
        assert_eq!(import_twice(&storage, &sdr, &moved).await, [(0, 0), (0, 0)]);
        let found = storage
            .search_marks(new_word, Some(bookmole::SearchSource::Highlight), None, 10)
            .await
            .unwrap();
        assert_eq!(found.len(), 1, "the search finds it by its new words");
    }
}

/// A creation time does not name a highlight where several share it, on the device or here:
/// a highlight not kept under its identity is then a highlight of its own.
#[tokio::test]
async fn a_creation_time_several_highlights_share_moves_nothing() {
    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let sdr = tmp.path().join("Middlemarch.sdr");
    std::fs::create_dir_all(&sdr).unwrap();
    let a = r#""/body/DocFragment[8]/body/p[1]/text().0""#;
    let b = r#""/body/DocFragment[8]/body/p[2]/text().0""#;
    let c = r#""/body/DocFragment[8]/body/p[3]/text().0""#;

    // Two here made at one time; the device then holds one of them moved.
    let both = middlemarch_sidecar(&[(MADE, a, a, "first"), (MADE, b, b, "second")]);
    assert_eq!(import_twice(&storage, &sdr, &both).await[1], (2, 0));
    let one_moved = middlemarch_sidecar_changed(Some(MOVED), &[(MADE, c, c, "third")]);
    assert_eq!(
        import_twice(&storage, &sdr, &one_moved).await,
        [(1, 0), (1, 0)]
    );

    // One here; the device holds two made at that time, neither kept.
    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let one = middlemarch_sidecar(&[(MADE, a, a, "first")]);
    assert_eq!(import_twice(&storage, &sdr, &one).await[1], (1, 0));
    let two_new = middlemarch_sidecar_changed(
        Some(MOVED),
        &[(MADE, b, b, "second"), (MADE, c, c, "third")],
    );
    assert_eq!(
        import_twice(&storage, &sdr, &two_new).await,
        [(2, 0), (2, 0)]
    );
}

/// Two sidecars of one book (two e-readers, or a copy kept of one) holding a highlight before and
/// after its start was moved: whichever is imported last, the later version is kept, as KOReader
/// keeps it when it merges two copies, and importing either again changes nothing.
#[tokio::test]
async fn two_sidecars_holding_two_versions_of_a_highlight_keep_the_later() {
    let start = r#""/body/DocFragment[8]/body/p[12]/text().0""#;
    let end = r#""/body/DocFragment[8]/body/p[12]/text().57""#;
    let moved_start = r#""/body/DocFragment[8]/body/p[12]/text().7""#;
    let before = middlemarch_sidecar(&[(
        MADE,
        start,
        end,
        "We are all of us born in moral stupidity.",
    )]);
    let after = middlemarch_sidecar_changed(
        Some(MOVED),
        &[(MADE, moved_start, end, "all of us born in moral stupidity.")],
    );
    for later_first in [false, true] {
        let storage = mem_storage().await;
        seed_books(
            &storage,
            &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
        )
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let [old, new] = ["One.sdr", "Two.sdr"].map(|d| {
            let sdr = tmp.path().join(d);
            std::fs::create_dir_all(&sdr).unwrap();
            sdr
        });
        if later_first {
            assert_eq!(import_twice(&storage, &new, &after).await[1], (1, 0));
            assert_eq!(
                import_twice(&storage, &old, &before).await,
                [(0, 0), (0, 0)],
                "the earlier version is neither taken nor added"
            );
        } else {
            assert_eq!(import_twice(&storage, &old, &before).await[1], (1, 0));
            assert_eq!(import_twice(&storage, &new, &after).await, [(0, 1), (0, 1)]);
        }
        let book_id = koreader::import(&storage, &new, true)
            .await
            .unwrap()
            .imported[0]
            .book_id;
        let held = storage.list_highlights(book_id).await.unwrap();
        assert_eq!(held.len(), 1, "{held:#?}");
        storage
            .set_annotation(held[0].id, Some("the reader's own"))
            .await
            .unwrap();
        for _ in 0..2 {
            for (sdr, lua) in [(&old, &before), (&new, &after)] {
                assert_eq!(import_twice(&storage, sdr, lua).await, [(0, 0), (0, 0)]);
            }
        }
        let now = storage.list_highlights(book_id).await.unwrap();
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].id, held[0].id);
        assert_eq!(now[0].text, "all of us born in moral stupidity.");
        assert_eq!(now[0].annotation.as_deref(), Some("the reader's own"));
    }
}

/// [`middlemarch_sidecar_changed`] with one highlight, its note and its drawer as given.
fn one_version(changed: &str, pos0: &str, text: &str, note: Option<&str>, drawer: &str) -> String {
    let note = note.map_or(String::new(), |n| format!(r#"["note"] = "{n}", "#));
    middlemarch_sidecar_changed(
        Some(changed),
        &[(
            MADE,
            pos0,
            r#""/body/DocFragment[8]/body/p[12]/text().57""#,
            text,
        )],
    )
    .replacen(
        r#"["drawer"] = "lighten","#,
        &format!(r#"{note}["drawer"] = "{drawer}","#),
        1,
    )
}

/// KOReader stamps a change of note, colour or style as it stamps a move. E-reader A moves a
/// highlight's start, then writes a note on it; e-reader B, which never moved it, restyles it in
/// between. KOReader keeps A's, the later: so does the import, whichever is imported last, and
/// B's copy changes nothing, its place or A's note.
#[tokio::test]
async fn an_edit_in_place_is_a_later_version_like_a_move() {
    let start = r#""/body/DocFragment[8]/body/p[12]/text().0""#;
    let moved_start = r#""/body/DocFragment[8]/body/p[12]/text().7""#;
    let born = "We are all of us born in moral stupidity.";
    let moved = "all of us born in moral stupidity.";
    let made = middlemarch_sidecar_changed(
        None,
        &[(
            MADE,
            start,
            r#""/body/DocFragment[8]/body/p[12]/text().57""#,
            born,
        )],
    );
    let a_moves = one_version(MOVED, moved_start, moved, None, "lighten");
    let a_notes = one_version(
        "2026-03-11 10:00:00",
        moved_start,
        moved,
        Some("A's note"),
        "lighten",
    );
    let b_restyles = one_version("2026-03-10 10:00:00", start, born, None, "underscore");

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let [a, b] = ["A.sdr", "B.sdr"].map(|d| {
        let sdr = tmp.path().join(d);
        std::fs::create_dir_all(&sdr).unwrap();
        sdr
    });
    assert_eq!(import_twice(&storage, &b, &made).await[1], (1, 0));
    assert_eq!(import_twice(&storage, &a, &a_moves).await, [(0, 1), (0, 1)]);
    assert_eq!(import_twice(&storage, &a, &a_notes).await, [(0, 1), (0, 1)]);
    assert_eq!(
        import_twice(&storage, &b, &b_restyles).await,
        [(0, 0), (0, 0)],
        "B's copy is earlier than A's note"
    );
    let book_id = koreader::import(&storage, &a, true).await.unwrap().imported[0].book_id;
    let held = storage.list_highlights(book_id).await.unwrap();
    assert_eq!(held.len(), 1, "{held:#?}");
    assert_eq!(held[0].text, moved);
    assert_eq!(held[0].origin_note.as_deref(), Some("A's note"));
    assert_eq!(held[0].mark, Some(bookmole::HighlightMark::Highlight));
}

/// Two copies of a highlight in one place: a change made on one e-reader is not undone by an
/// earlier change from the other, imported after it; a later one from the other is taken whole.
#[tokio::test]
async fn an_earlier_change_in_place_changes_nothing_and_a_later_one_is_taken() {
    let start = r#""/body/DocFragment[8]/body/p[12]/text().0""#;
    let born = "We are all of us born in moral stupidity.";
    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let sdr = tmp.path().join("Middlemarch.sdr");
    std::fs::create_dir_all(&sdr).unwrap();
    let made = middlemarch_sidecar_changed(
        None,
        &[(
            MADE,
            start,
            r#""/body/DocFragment[8]/body/p[12]/text().57""#,
            born,
        )],
    );
    assert_eq!(import_twice(&storage, &sdr, &made).await[1], (1, 0));
    let a_notes = one_version(
        "2026-03-11 10:00:00",
        start,
        born,
        Some("A's note"),
        "lighten",
    );
    assert_eq!(
        import_twice(&storage, &sdr, &a_notes).await,
        [(0, 1), (0, 1)]
    );
    let b_earlier = one_version("2026-03-10 10:00:00", start, born, None, "underscore");
    assert_eq!(
        import_twice(&storage, &sdr, &b_earlier).await,
        [(0, 0), (0, 0)]
    );
    let book_id = koreader::import(&storage, &sdr, true)
        .await
        .unwrap()
        .imported[0]
        .book_id;
    let held = &storage.list_highlights(book_id).await.unwrap()[0];
    assert_eq!(held.origin_note.as_deref(), Some("A's note"));
    assert_eq!(held.mark, Some(bookmole::HighlightMark::Highlight));

    let b_later = one_version("2026-03-12 10:00:00", start, born, None, "underscore");
    assert_eq!(
        import_twice(&storage, &sdr, &b_later).await,
        [(0, 1), (0, 1)]
    );
    let held = &storage.list_highlights(book_id).await.unwrap()[0];
    assert_eq!(held.origin_note, None);
    assert_eq!(held.mark, Some(bookmole::HighlightMark::Underline));
    assert_eq!(
        import_twice(&storage, &sdr, &a_notes).await,
        [(0, 0), (0, 0)]
    );
}

/// A `datetime_updated` that is not a time ("~", or a number, which Lua gives as text) would
/// compare later than every date, and a highlight holding it would take no later change. It is
/// read as none: the highlight's version is its creation time, and a real move takes it.
#[tokio::test]
async fn a_version_that_is_not_a_time_holds_no_highlight_still() {
    let start = r#""/body/DocFragment[8]/body/p[12]/text().0""#;
    let moved_start = r#""/body/DocFragment[8]/body/p[12]/text().7""#;
    let born = "We are all of us born in moral stupidity.";
    let moved = "all of us born in moral stupidity.";
    for odd in ["20270101", r#""~""#] {
        let storage = mem_storage().await;
        seed_books(
            &storage,
            &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
        )
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        let made = one_version("ODD", start, born, None, "lighten").replacen(r#""ODD""#, odd, 1);
        assert_eq!(
            parse_sidecar(&made).unwrap().unreadable_versions,
            1,
            "{odd}"
        );
        assert_eq!(import_twice(&storage, &sdr, &made).await[1], (1, 0));
        let later = one_version(MOVED, moved_start, moved, None, "lighten");
        assert_eq!(
            import_twice(&storage, &sdr, &later).await,
            [(0, 1), (0, 1)],
            "{odd}"
        );
        let book_id = koreader::import(&storage, &sdr, true)
            .await
            .unwrap()
            .imported[0]
            .book_id;
        let held = storage.list_highlights(book_id).await.unwrap();
        assert_eq!(
            held.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
            [moved],
            "{odd}"
        );
    }
}

/// A highlight made in the same second as one held, and never changed since, is not a version
/// of it: KOReader stamps a moved highlight. It is kept as a highlight of its own, whether it
/// comes from another sidecar of the book or from the one that held the first (the reader
/// removed that one and made this one in the same second), and neither replaces the other.
#[tokio::test]
async fn a_highlight_made_in_the_same_second_and_never_changed_is_its_own() {
    let a = r#""/body/DocFragment[8]/body/p[1]/text().0""#;
    let b = r#""/body/DocFragment[8]/body/p[9]/text().0""#;
    let first = middlemarch_sidecar_changed(None, &[(MADE, a, a, "first")]);
    let second = middlemarch_sidecar_changed(None, &[(MADE, b, b, "second")]);
    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let [one, two] = ["One.sdr", "Two.sdr"].map(|d| {
        let sdr = tmp.path().join(d);
        std::fs::create_dir_all(&sdr).unwrap();
        sdr
    });
    assert_eq!(import_twice(&storage, &one, &first).await[1], (1, 0));
    assert_eq!(
        import_twice(&storage, &two, &second).await,
        [(1, 0), (1, 0)]
    );
    for _ in 0..2 {
        for (sdr, lua) in [(&one, &first), (&two, &second)] {
            assert_eq!(import_twice(&storage, sdr, lua).await, [(0, 0), (0, 0)]);
        }
    }
    let book_id = koreader::import(&storage, &one, true)
        .await
        .unwrap()
        .imported[0]
        .book_id;
    let mut texts: Vec<String> = storage
        .list_highlights(book_id)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.text)
        .collect();
    texts.sort();
    assert_eq!(texts, ["first", "second"]);

    // The first removed on the device and the second made in the same second, in one sidecar.
    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    assert_eq!(import_twice(&storage, &one, &first).await[1], (1, 0));
    assert_eq!(
        import_twice(&storage, &one, &second).await,
        [(1, 0), (1, 0)]
    );
}

#[tokio::test]
async fn only_the_paging_fixture_reports_an_unsupported_anchor() {
    let storage = mem_storage().await;
    seed_all_synthetic(&storage).await;
    let report = koreader::import(&storage, &synthetic_dir(), false)
        .await
        .expect("bulk import");

    let named: Vec<String> = report
        .warnings
        .iter()
        .filter_map(|d| match &d.kind {
            DiagnosticKind::SidecarAnchorsUnsupported { path, entries } => {
                Some(format!("{}:{entries}", path.display()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(named.len(), 1, "expected exactly one, got {named:?}");
    assert!(
        named[0].ends_with("Gen-Pdf-Anchors.sdr/metadata.pdf.lua:1"),
        "the wrong fixture reported an unsupported anchor: {named:?}"
    );
}

#[tokio::test]
async fn malformed_and_unmatched_are_non_fatal() {
    let storage = mem_storage().await;
    let report = koreader::import(&storage, &synthetic_dir().join("Malformed.sdr"), false)
        .await
        .expect("import must not error on bad lua");
    assert!(report.imported.is_empty());
    assert!(report.unmatched.is_empty());
    assert!(!report.warnings.is_empty(), "malformed sidecar should warn");

    let storage = mem_storage().await;
    let report = koreader::import(&storage, &synthetic_dir().join("Unmatched.sdr"), false)
        .await
        .expect("import");
    assert!(report.imported.is_empty());
    assert_eq!(report.unmatched.len(), 1);
    assert_eq!(
        report.unmatched[0].title.as_deref(),
        Some("Nonexistent Tome")
    );

    let storage = mem_storage().await;
    seed_all_synthetic(&storage).await;
    let report = koreader::import(&storage, &synthetic_dir(), false)
        .await
        .expect("bulk import");
    assert!(!report.imported.is_empty(), "bulk import found no books");
    assert!(
        !report.warnings.is_empty(),
        "malformed fixture should still warn in bulk"
    );
}

async fn seed_all_synthetic(storage: &Storage) {
    let man = manifest();
    if let Some(obj) = man.as_object() {
        for f in obj.values() {
            if let Some(books) = f.get("books") {
                seed_books(storage, books).await;
            }
        }
    }
}

#[tokio::test]
async fn real_exports_are_idempotent() {
    let real = fixtures_root().join("real");
    let sidecars = koreader::find_sidecars(&real).expect("scan real dir");
    if sidecars.is_empty() {
        if std::env::var("BOOKMOLE_REQUIRE_FIXTURES").is_ok() {
            panic!(
                "REQUIRE_FIXTURES set but no drop-in exports under {}",
                real.display()
            );
        }
        eprintln!(
            "SKIPPED real_exports_are_idempotent: no drop-in exports under {}",
            real.display()
        );
        return;
    }

    let storage = mem_storage().await;
    for path in &sidecars {
        if let Ok(src) = std::fs::read_to_string(path)
            && let Ok(sc) = parse_sidecar(&src)
            && let Some(title) = sc.title
        {
            storage
                .upsert_book(
                    &Book {
                        title: Some(title),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .expect("seed real book");
        }
    }

    let first = koreader::import(&storage, &real, false)
        .await
        .expect("first real import");
    let mut before = Vec::new();
    for s in &first.imported {
        before.push((
            s.book_id,
            highlight_rows(&storage, s.book_id).await,
            flashcard_words(&storage, s.book_id).await,
        ));
    }

    let second = koreader::import(&storage, &real, false)
        .await
        .expect("second real import");
    for s in &second.imported {
        assert_eq!(
            s.inserted, 0,
            "real re-import inserted new rows for {}",
            s.book_title
        );
    }
    for (book_id, hl, cards) in before {
        assert_eq!(
            hl,
            highlight_rows(&storage, book_id).await,
            "real highlights changed on re-import"
        );
        assert_eq!(
            cards,
            flashcard_words(&storage, book_id).await,
            "real flashcards changed on re-import"
        );
    }
    eprintln!(
        "real_exports_are_idempotent: verified {} sidecar(s), {} book(s) imported",
        sidecars.len(),
        first.imported.len()
    );
}

#[tokio::test]
async fn a_nested_library_tree_is_walked_to_its_leaves() {
    let tmp = tempfile::tempdir().unwrap();
    let deep = tmp
        .path()
        .join("Fiction/Translated/Japanese/Modern/The Trial.sdr");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(
        deep.join("metadata.epub.lua"),
        std::fs::read(
            synthetic_dir()
                .join("The-Trial.sdr")
                .join("metadata.epub.lua"),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::write(deep.join("cover.jpg"), b"not a sidecar").unwrap();
    std::fs::write(deep.join("notes.txt"), b"also not a sidecar").unwrap();

    let found = koreader::find_sidecars(tmp.path()).expect("walk");
    assert_eq!(found.len(), 1, "expected one sidecar, got {found:?}");

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "The Trial", "authors": ["Franz Kafka"] }]),
    )
    .await;
    let report = koreader::import(&storage, tmp.path(), false)
        .await
        .expect("import from a nested tree");
    assert_eq!(report.imported.len(), 1);
    assert!(report.imported[0].inserted > 0);
}

/// Not a CI case: `cargo test -p bookmole -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "scale check; run explicitly"]
async fn a_very_large_export_imports_in_reasonable_time() {
    const N: usize = 5_000;

    let mut lua = String::from("return {\n    [\"annotations\"] = {\n");
    for i in 1..=N {
        lua.push_str(&format!(
            "        [{i}] = {{ [\"text\"] = \"highlight number {i}\", \
             [\"pos0\"] = \"/body/p[{i}]/text().0\", [\"pageno\"] = {i}, \
             [\"datetime\"] = \"2026-01-01 00:00:00\" }},\n"
        ));
    }
    lua.push_str("    },\n    [\"doc_props\"] = { [\"title\"] = \"Enormous Book\" },\n}\n");

    let tmp = tempfile::tempdir().unwrap();
    let sdr = tmp.path().join("Enormous Book.sdr");
    std::fs::create_dir_all(&sdr).unwrap();
    std::fs::write(sdr.join("metadata.epub.lua"), &lua).unwrap();

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Enormous Book", "authors": [] }]),
    )
    .await;

    let started = std::time::Instant::now();
    let report = koreader::import(&storage, tmp.path(), false)
        .await
        .expect("large import");
    let elapsed = started.elapsed();

    assert_eq!(report.imported[0].inserted, N);
    eprintln!(
        "imported {N} highlights in {elapsed:?} ({:.0}/s)",
        N as f64 / elapsed.as_secs_f64()
    );
}

async fn middlemarch_md5() -> String {
    let src = std::fs::read_to_string(synthetic_dir().join("Middlemarch.sdr/metadata.epub.lua"))
        .expect("read sidecar");
    parse_sidecar(&src)
        .expect("parse")
        .partial_md5
        .expect("the fixture has a partial_md5")
}

#[tokio::test]
async fn import_stamps_origin_and_links_the_reader_copy() {
    use bookmole::copies::{LearnedFrom, PlaceKind};
    use bookmole::{HighlightOrigin, PosKind};

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let md5 = middlemarch_md5().await;

    let first = koreader::import(&storage, &synthetic_dir().join("Middlemarch.sdr"), false)
        .await
        .expect("import");
    let book_id = first.imported[0].book_id;

    let copies = storage.copies_for_book(book_id).await.expect("copies");
    assert_eq!(copies.len(), 1, "one file, one copy");
    assert_eq!(copies[0].learned_from, LearnedFrom::Koreader);
    assert_eq!(copies[0].have_now, None, "import never decides have_now");
    assert_eq!(copies[0].places.len(), 1);
    assert_eq!(copies[0].places[0].kind, PlaceKind::Reader);
    assert_eq!(copies[0].places[0].reference, md5);

    let highlights = storage.list_highlights(book_id).await.expect("list");
    assert!(!highlights.is_empty());
    for h in &highlights {
        assert_eq!(h.origin, HighlightOrigin::Koreader);
        assert_eq!(h.copy_id, Some(copies[0].id));
        assert_eq!(h.origin_id, None, "KOReader keeps using identity_hash");
        assert_eq!(h.pos_kind, Some(PosKind::KoreaderXpointer));
        assert!(!h.text_unavailable);
    }

    let second = koreader::import(&storage, &synthetic_dir().join("Middlemarch.sdr"), false)
        .await
        .expect("re-import");
    assert_eq!(second.imported[0].inserted, 0);
    assert_eq!(second.imported[0].updated, 0);
    let again = storage.copies_for_book(book_id).await.expect("copies");
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].places.len(), 1);
}

#[tokio::test]
async fn import_attaches_to_the_books_existing_file_copy() {
    use bookmole::copies::{CopyForm, LearnedFrom, NewCopy, PlaceKind, Tenure};

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let first = koreader::import(&storage, &synthetic_dir().join("Middlemarch.sdr"), true)
        .await
        .expect("dry run");
    let book_id = first.imported[0].book_id;
    let calibres = storage
        .create_copy(&NewCopy::new(
            book_id,
            Some(CopyForm::File),
            Tenure::Own,
            LearnedFrom::Calibre,
        ))
        .await
        .expect("copy");

    koreader::import(&storage, &synthetic_dir().join("Middlemarch.sdr"), false)
        .await
        .expect("import");
    let copies = storage.copies_for_book(book_id).await.expect("copies");
    assert_eq!(copies.len(), 1, "no second copy of the same file");
    assert_eq!(copies[0].id, calibres.id);
    assert_eq!(copies[0].learned_from, LearnedFrom::Calibre);
    assert!(copies[0].places.iter().any(|p| p.kind == PlaceKind::Reader));

    storage.delete_copy(calibres.id).await.expect("delete");
    let orphaned = storage.list_highlights(book_id).await.expect("list");
    assert!(orphaned.iter().all(|h| h.copy_id.is_none()));
    let again = koreader::import(&storage, &synthetic_dir().join("Middlemarch.sdr"), false)
        .await
        .expect("re-import");
    assert_eq!(again.imported[0].updated, 0);
    let copies = storage.copies_for_book(book_id).await.expect("copies");
    assert_eq!(copies.len(), 1);
    assert!(
        storage
            .list_highlights(book_id)
            .await
            .expect("list")
            .iter()
            .all(|h| h.copy_id == Some(copies[0].id))
    );
}

#[tokio::test]
async fn the_same_passage_from_two_origins_is_two_rows_in_one_group() {
    use bookmole::{HighlightOrigin, NewHighlight, same_passages};

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let book_id = storage
        .upsert_book(
            &Book {
                title: Some("Grouping".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("book");
    let make = |text: &str, when: &str, source: &str| NewHighlight {
        text: text.into(),
        chapter: None,
        page: None,
        pos0: None,
        pos1: None,
        ko_datetime: Some(when.into()),
        ko_datetime_updated: None,
        color: None,
        note: None,
        source: source.into(),
    };
    let a = storage
        .insert_highlight(
            book_id,
            &make("It\u{2019}s  a Long \u{2014} road.", "t1", "koreader"),
        )
        .await
        .unwrap()
        .unwrap();
    let b = storage
        .insert_highlight(book_id, &make("it's a long - road.", "t2", "user"))
        .await
        .unwrap()
        .unwrap();
    let lone = storage
        .insert_highlight(book_id, &make("Something else entirely.", "t3", "user"))
        .await
        .unwrap()
        .unwrap();

    let all = storage.list_highlights(book_id).await.unwrap();
    assert_eq!(all.len(), 3, "never merged");
    assert_eq!(same_passages(&all), vec![vec![a, b]]);
    let origin = |id: i64| all.iter().find(|h| h.id == id).unwrap().origin.clone();
    assert_eq!(origin(a), HighlightOrigin::Koreader);
    assert_eq!(origin(b), HighlightOrigin::User);
    assert_eq!(origin(lone), HighlightOrigin::User);
}

#[tokio::test]
async fn import_records_the_paired_device_on_the_reader_place() {
    use bookmole::copies::PlaceKind;

    let storage = mem_storage().await;
    seed_books(
        &storage,
        &json!([{ "title": "Middlemarch", "authors": ["George Eliot"] }]),
    )
    .await;
    let md5 = middlemarch_md5().await;
    let sdr = synthetic_dir().join("Middlemarch.sdr");

    let first = koreader::import(&storage, &sdr, false)
        .await
        .expect("import");
    let book_id = first.imported[0].book_id;
    let place = |copies: Vec<bookmole::Copy>| copies[0].places[0].clone();
    let copies = storage.copies_for_book(book_id).await.unwrap();
    assert_eq!(place(copies).detail, None);

    koreader::import_for_device(&storage, &sdr, false, Some("kobo-1"))
        .await
        .expect("import for device");
    let copies = storage.copies_for_book(book_id).await.unwrap();
    assert_eq!(copies.len(), 1);
    let p = place(copies);
    assert_eq!(
        (p.kind, p.reference.as_str()),
        (PlaceKind::Reader, md5.as_str())
    );
    assert_eq!(p.detail.as_deref(), Some("kobo-1"));

    koreader::import(&storage, &sdr, false)
        .await
        .expect("plain");
    koreader::import_for_device(&storage, &sdr, false, Some("kobo-2"))
        .await
        .expect("other device");
    let copies = storage.copies_for_book(book_id).await.unwrap();
    assert_eq!(place(copies).detail.as_deref(), Some("kobo-1"));
}

async fn file_storage(dir: &Path) -> (Storage, sqlx::SqlitePool) {
    let url = format!("sqlite://{}?mode=rwc", dir.join("app.db").display());
    let storage = Storage::connect(&url).await.expect("open db");
    let pool = sqlx::SqlitePool::connect(&url)
        .await
        .expect("second handle");
    (storage, pool)
}

async fn stored_hashes(pool: &sqlx::SqlitePool) -> Vec<String> {
    sqlx::query_scalar("SELECT identity_hash FROM highlights ORDER BY identity_hash")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn one_sidecar_hashes_alike_in_two_libraries() {
    let fixture = "Middlemarch.sdr";
    let books = manifest()[fixture]["books"].clone();
    let dir = synthetic_dir().join(fixture);

    let (tmp_a, tmp_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, pool_a) = file_storage(tmp_a.path()).await;
    let (b, pool_b) = file_storage(tmp_b.path()).await;
    seed_books(&a, &books).await;
    // Other books first, so the same book has another local id in the second library.
    seed_books(
        &b,
        &json!([{ "title": "Silas Marner" }, { "title": "Adam Bede" }]),
    )
    .await;
    seed_books(&b, &books).await;

    let in_a = koreader::import(&a, &dir, false).await.expect("import a");
    let in_b = koreader::import(&b, &dir, false).await.expect("import b");
    assert_ne!(in_a.imported[0].book_id, in_b.imported[0].book_id);
    assert!(in_a.imported[0].inserted > 0);

    let hashes = stored_hashes(&pool_a).await;
    assert_eq!(hashes.len(), in_a.imported[0].inserted);
    assert_eq!(hashes, stored_hashes(&pool_b).await);
}

#[tokio::test]
async fn a_reimport_after_a_merge_adds_nothing() {
    let fixture = "Gen-Stats.sdr";
    let books = manifest()[fixture]["books"].clone();
    let dir = synthetic_dir().join(fixture);
    let tmp = tempfile::tempdir().unwrap();
    let (storage, pool) = file_storage(tmp.path()).await;
    seed_books(&storage, &books).await;

    let first = koreader::import(&storage, &dir, false)
        .await
        .expect("first");
    let src = first.imported[0].book_id;
    assert!(first.imported[0].inserted > 0);
    let before = stored_hashes(&pool).await;

    let dst = storage
        .upsert_book(
            &Book {
                title: Some("A Counted Book (another record)".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let remains = storage.merge_books(src, dst).await.unwrap().remains;
    assert_eq!(
        stored_hashes(&pool).await,
        before,
        "a merge moves highlights without rehashing them"
    );

    let again = koreader::import(&storage, &dir, false)
        .await
        .expect("again");
    assert_eq!(
        again.imported[0].book_id, remains,
        "the device link moved too"
    );
    assert_eq!(again.imported[0].inserted, 0);
    assert_eq!(
        storage.list_highlights(remains).await.unwrap().len(),
        before.len()
    );
}

/// A rehash that failed once, then a re-import, then a rehash that succeeds: the re-import's
/// duplicates fold into the original rows, never the other way round.
#[tokio::test]
async fn a_late_rehash_keeps_the_original_rows_and_every_annotation() {
    let fixture = "Middlemarch.sdr";
    let books = manifest()[fixture]["books"].clone();
    let dir = synthetic_dir().join(fixture);
    let tmp = tempfile::tempdir().unwrap();
    let (storage, pool) = file_storage(tmp.path()).await;
    seed_books(&storage, &books).await;
    let book = koreader::import(&storage, &dir, false)
        .await
        .expect("import")
        .imported[0]
        .book_id;

    // Any hash without the current prefix reads as the earlier formula.
    sqlx::query("UPDATE highlights SET identity_hash = 'earlier-' || id, created_at = id")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE UPDATE OF identity_hash ON highlights
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let originals: Vec<(i64, i64)> =
        sqlx::query_as("SELECT id, created_at FROM highlights ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    drop(storage);
    let url = format!("sqlite://{}?mode=rwc", tmp.path().join("app.db").display());
    let storage = Storage::connect(&url)
        .await
        .expect("opens despite the refusal");

    let first = originals[0].0;
    storage
        .set_annotation(first, Some("on the original"))
        .await
        .unwrap();
    let again = koreader::import(&storage, &dir, false)
        .await
        .expect("re-import");
    assert_eq!(
        again.imported[0].inserted,
        originals.len(),
        "duplicates appeared"
    );
    let duplicate: i64 = sqlx::query_scalar(
        "SELECT d.id FROM highlights d JOIN highlights o
           ON o.id = ? AND d.text = o.text AND d.id <> o.id",
    )
    .bind(first)
    .fetch_one(&pool)
    .await
    .unwrap();
    storage
        .set_annotation(duplicate, Some("on the duplicate"))
        .await
        .unwrap();

    sqlx::query("DROP TRIGGER refuse")
        .execute(&pool)
        .await
        .unwrap();
    drop(storage);
    let storage = Storage::connect(&url).await.unwrap();

    let after: Vec<(i64, i64)> =
        sqlx::query_as("SELECT id, created_at FROM highlights ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(after, originals, "the original ids and created_at survive");
    let kept = storage.get_highlight(first).await.unwrap().unwrap();
    assert_eq!(kept.annotation.as_deref(), Some("on the original"));
    let set_aside: Vec<String> = storage
        .annotation_alternatives(first)
        .await
        .unwrap()
        .into_iter()
        .map(|a| a.text)
        .collect();
    assert_eq!(set_aside, ["on the duplicate"]);
    assert_eq!(
        storage.list_highlights(book).await.unwrap().len(),
        originals.len()
    );
}
