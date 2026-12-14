//! Preview: PDF annotations imported as highlights. Fixtures are assembled as raw bytes, not by
//! `lopdf`, so the parser does not build its own goldens.

mod common;
use std::path::Path;

use bookmole::pdf_helper::Operation;

use bookmole::preview::{
    AnnotKind, PdfAnnotation, PdfScan, RescanOutcome, SyntheticPage, highlights_of,
    import_pdf_annotations, rescan_path_place, scan_pdf_annotations, synthetic_annotated_pdf,
    synthetic_annotated_pdf_in_catalog, synthetic_stream, synthetic_typeset_pdf,
};
use bookmole::{
    CopyForm, DiagnosticKind, HighlightMark, HighlightOrigin, LearnedFrom, NewCopy, NewPlace,
    PlaceKind, PosKind, Tenure,
};
use common::{engine, seed_book};

const LINE: &str = "The quick brown fox jumps over the lazy dog";

fn quad(from: usize, to: usize) -> String {
    let (x0, x1) = (72.0 + 7.2 * from as f64, 72.0 + 7.2 * to as f64);
    format!("{x0:.1} 712 {x1:.1} 712 {x0:.1} 697 {x1:.1} 697")
}

fn markup(subtype: &str, from: usize, to: usize, extra: &str) -> String {
    let q = quad(from, to);
    let (x0, x1) = (72.0 + 7.2 * from as f64, 72.0 + 7.2 * to as f64);
    format!(
        "/Subtype /{subtype} /Rect [{x0:.1} 697 {x1:.1} 712] /QuadPoints [{q}] /C [1 1 0] {extra}"
    )
}

fn page_one(sticky_note: &str) -> SyntheticPage {
    SyntheticPage {
        lines: vec![(72.0, 700.0, 1, LINE.to_string())],
        annots: vec![
            markup(
                "Highlight",
                10,
                19,
                "/NM (nm-high) /Contents (why the fox) /M (D:20260105211408+01'00') /T (A. Reader)",
            ),
            markup("Underline", 35, 43, "/NM (nm-under)"),
            markup("StrikeOut", 4, 9, "/NM (nm-strike)"),
            format!(
                "/Subtype /Text /Rect [300 600 320 620] /NM (nm-sticky) /Contents ({sticky_note})"
            ),
            "/Subtype /FreeText /Rect [50 500 250 530] /NM (nm-free) /Contents (typed on the page)"
                .into(),
            "/Subtype /Link /Rect [0 0 10 10]".into(),
        ],
    }
}

fn page_two() -> SyntheticPage {
    SyntheticPage {
        lines: vec![(72.0, 700.0, 2, "set in helvetica with no widths".into())],
        annots: vec![
            markup("Highlight", 0, 8, "/NM (nm-unmeasured) /Contents (scanned)"),
            "/Subtype /Highlight /Rect [72 300 150 315] /QuadPoints [72 315 150 315 72 300 150 300]".into(),
        ],
    }
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn fixture(sticky: &str) -> Vec<u8> {
    synthetic_annotated_pdf(&[page_one(sticky), page_two()])
}

#[tokio::test]
async fn one_of_each_annotation_becomes_a_preview_highlight() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("remember this"));

    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(
        (sum.inserted, sum.updated, sum.unchanged, sum.unparsed),
        (7, 0, 0, 0)
    );
    assert!(sum.diagnostics.is_empty());

    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 7);
    for r in &rows {
        assert_eq!(r.origin, HighlightOrigin::Preview);
        assert_eq!(r.source, "preview");
        assert_eq!(r.pos_kind, Some(PosKind::PdfRect));
        assert!(r.page == Some(1) || r.page == Some(2));
    }
    let by = |nm: &str| {
        rows.iter()
            .find(|r| r.origin_id.as_deref() == Some(nm))
            .unwrap()
    };

    let high = by("nm-high");
    assert_eq!(high.text, "brown fox");
    assert!(!high.text_unavailable);
    assert_eq!(high.origin_note.as_deref(), Some("why the fox"));
    assert_eq!(high.page, Some(1));
    assert_eq!(high.ko_datetime.as_deref(), Some("2026-01-05 20:14:08"));
    assert_eq!(by("nm-under").text, "lazy dog");
    assert_eq!(by("nm-strike").text, "quick");

    for (nm, note) in [
        ("nm-sticky", "remember this"),
        ("nm-free", "typed on the page"),
    ] {
        let r = by(nm);
        assert_eq!(r.text, "");
        assert!(!r.text_unavailable);
        assert_eq!(r.origin_note.as_deref(), Some(note));
        assert_eq!(r.page, Some(1));
    }

    let built = highlights_of(
        &scan_pdf_annotations(&p, &Operation::batch()).unwrap(),
        None,
    );
    let b = |nm: &str| {
        built
            .iter()
            .find(|h| h.origin_id.as_deref() == Some(nm))
            .unwrap()
    };
    assert_eq!(b("nm-high").color.as_deref(), Some("#ffff00"));
    assert_eq!(
        b("nm-high").pos0.as_deref(),
        Some("p1:h:144,712,208.8,712,144,697,208.8,697")
    );
    assert_eq!(b("nm-sticky").pos0.as_deref(), Some("p1:t:300,600,320,620"));
    assert_eq!(b("nm-high").pos1, None);

    for (nm, mark) in [
        ("nm-high", HighlightMark::Highlight),
        ("nm-under", HighlightMark::Underline),
        ("nm-strike", HighlightMark::Strikeout),
        ("nm-sticky", HighlightMark::Note),
        ("nm-free", HighlightMark::Text),
    ] {
        assert_eq!(by(nm).mark, Some(mark), "{nm}");
        assert_eq!(by(nm).page_label, None, "the file numbers no pages");
    }
}

fn one_mark_on_each_of(pages: usize) -> Vec<SyntheticPage> {
    (0..pages)
        .map(|i| SyntheticPage {
            lines: vec![(72.0, 700.0, 1, LINE.to_string())],
            annots: vec![markup("Highlight", 10, 19, &format!("/NM (p{})", i + 1))],
        })
        .collect()
}

async fn labels_by_page(catalog: &str, pages: usize) -> Vec<Option<String>> {
    let (tmp, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    let bytes = synthetic_annotated_pdf_in_catalog(&one_mark_on_each_of(pages), catalog);
    let p = write(tmp.path(), "labelled.pdf", &bytes);
    import_pdf_annotations(e.storage(), book, None, &p, &Operation::batch())
        .await
        .unwrap();
    let rows = e
        .storage()
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    (1..=pages)
        .map(|n| {
            let row = rows
                .iter()
                .find(|r| r.origin_id.as_deref() == Some(&format!("p{n}")))
                .unwrap();
            assert_eq!(row.page, Some(n as i64), "the position in the file stays");
            row.page_label.clone()
        })
        .collect()
}

/// Front matter in roman numerals, then the journal's own page numbers, then an appendix: the
/// label is what a citation gives, and it is not the page's position in the file.
#[tokio::test]
async fn a_mark_takes_the_label_the_file_gives_its_page() {
    let labels = labels_by_page(
        "/PageLabels << /Nums [0 << /S /r >> 2 << /S /D /St 1234 >> 4 << /S /A /P (App-) >> \
         5 << /P (Plate) >> ] >>",
        6,
    )
    .await;
    let some = |s: &str| Some(s.to_string());
    assert_eq!(
        labels,
        [
            some("i"),
            some("ii"),
            some("1234"),
            some("1235"),
            some("App-A"),
            some("Plate")
        ]
    );
}

/// Pages before the first range, a range that is not well formed, and a number no numeral
/// writes take no label; the pages after them are not shifted.
#[tokio::test]
async fn a_page_the_file_does_not_number_has_no_label() {
    let labels = labels_by_page(
        "/PageLabels << /Nums [1 << /S /D >> 2 << /S /Q >> 3 << /S /R /St 4000 >> \
         4 << /S /D /St 0 >> 5 << >> ] >>",
        6,
    )
    .await;
    assert_eq!(
        labels,
        [None, Some("1".to_string()), None, None, None, None]
    );
    assert_eq!(labels_by_page("", 2).await, [None, None]);
}

/// A label tree split into kids, as larger files write it.
#[tokio::test]
async fn page_labels_are_read_through_a_tree_of_kids() {
    let labels = labels_by_page(
        "/PageLabels << /Kids [ << /Nums [0 << /S /D /St 7 >>] >> \
         << /Kids [ << /Nums [1 << /S /a >>] >> ] >> ] >>",
        3,
    )
    .await;
    let some = |s: &str| Some(s.to_string());
    assert_eq!(labels, [some("7"), some("a"), some("b")]);
}

/// A file that gains page labels, as when a publisher's copy replaces a preprint, refreshes
/// the label of a mark already imported and nothing else about it.
#[tokio::test]
async fn a_re_import_refreshes_the_page_label() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "Middlemarch").await;
    let pages = one_mark_on_each_of(1);
    let p = write(tmp.path(), "a.pdf", &synthetic_annotated_pdf(&pages));
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    let labelled = synthetic_annotated_pdf_in_catalog(
        &pages,
        "/PageLabels << /Nums [0 << /S /D /St 301 >>] >>",
    );
    write(tmp.path(), "a.pdf", &labelled);
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((sum.inserted, sum.updated, sum.unchanged), (0, 1, 0));
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows[0].page_label.as_deref(), Some("301"));
    assert_eq!(rows[0].page, Some(1));
    let again = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((again.inserted, again.updated, again.unchanged), (0, 0, 1));
}

#[tokio::test]
async fn words_that_cannot_be_read_keep_the_highlight() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("n"));
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    let page2: Vec<_> = rows.iter().filter(|r| r.page == Some(2)).collect();
    assert_eq!(page2.len(), 2);
    for r in page2 {
        assert!(r.text_unavailable);
        assert_eq!(r.text, "");
        assert_eq!(r.pos_kind, Some(PosKind::PdfRect));
    }
    assert!(
        rows.iter()
            .any(|r| r.text_unavailable && r.origin_note.as_deref() == Some("scanned"))
    );
}

#[tokio::test]
async fn a_second_identical_import_is_all_unchanged() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("n"));
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    let again = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(
        (
            again.inserted,
            again.updated,
            again.unchanged,
            again.removed
        ),
        (0, 0, 7, 0)
    );
    assert_eq!(
        s.imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap()
            .len(),
        7
    );
}

#[tokio::test]
async fn an_edited_note_updates_and_the_annotation_is_untouched() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("before"));
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    let sticky = rows
        .iter()
        .find(|r| r.origin_id.as_deref() == Some("nm-sticky"))
        .unwrap()
        .id;
    s.set_annotation(sticky, Some("my own thought"))
        .await
        .unwrap();

    write(tmp.path(), "a.pdf", &fixture("after"));
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((sum.inserted, sum.updated, sum.unchanged), (0, 1, 6));
    let r = s.get_highlight(sticky).await.unwrap().unwrap();
    assert_eq!(r.origin_note.as_deref(), Some("after"));
    assert_eq!(r.annotation.as_deref(), Some("my own thought"));
}

#[tokio::test]
async fn without_a_name_identity_is_page_kind_and_rounded_rect() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let mk = |dx: f64, note: &str| {
        let (x0, x1) = (144.0 + dx, 208.8 + dx);
        synthetic_annotated_pdf(&[SyntheticPage {
            lines: vec![(72.0, 700.0, 1, LINE.into())],
            annots: vec![format!(
                "/Subtype /Highlight /Rect [{x0} 697 {x1} 712] /QuadPoints [{x0} 712 {x1} 712 {x0} 697 {x1} 697] /Contents ({note})"
            )],
        }])
    };
    let p = write(tmp.path(), "a.pdf", &mk(0.0, "one"));
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    write(tmp.path(), "a.pdf", &mk(0.2, "two"));
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((sum.inserted, sum.updated), (0, 1));
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].origin_id, None);
}

#[tokio::test]
async fn identical_unnamed_annotations_are_two_highlights() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let a = markup("Highlight", 10, 19, "");
    let bytes = synthetic_annotated_pdf(&[SyntheticPage {
        lines: vec![(72.0, 700.0, 1, LINE.into())],
        annots: vec![a.clone(), a],
    }]);
    let p = write(tmp.path(), "a.pdf", &bytes);
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(sum.inserted, 2);
    assert_eq!(
        import_pdf_annotations(s, book, None, &p, &Operation::batch())
            .await
            .unwrap()
            .unchanged,
        2
    );
}

async fn copy_with_path(e: &bookmole::Engine, book: i64, path: &Path) -> (i64, String) {
    let s = e.storage();
    let copy = s
        .create_copy(&NewCopy::new(
            book,
            Some(CopyForm::File),
            Tenure::Own,
            LearnedFrom::FileImport,
        ))
        .await
        .unwrap();
    let reference = path.display().to_string();
    let mut place = NewPlace::new(PlaceKind::Path, reference.clone());
    place.last_hash = Some(bookmole::files::sha256_of(path).unwrap());
    place.last_mtime = std::fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64);
    s.attach_place(copy.id, &place).await.unwrap();
    (copy.id, reference)
}

fn bump_mtime(p: &Path, secs: u64) {
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(secs))
        .unwrap();
}

#[tokio::test]
async fn rescan_skips_an_unchanged_mtime_and_keeps_one_copy_on_changed_bytes() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("before"));
    let (copy, reference) = copy_with_path(&e, book, &p).await;
    let hash_before = s.get_copy(copy).await.unwrap().unwrap().places[0]
        .last_hash
        .clone();

    let r = rescan_path_place(s, copy, &reference, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(r.outcome, RescanOutcome::Unchanged);
    assert!(
        s.imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap()
            .is_empty()
    );

    write(tmp.path(), "a.pdf", &fixture("after"));
    bump_mtime(&p, 100);
    let r = rescan_path_place(s, copy, &reference, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(r.outcome, RescanOutcome::Reimported);
    assert_eq!(r.summary.inserted, 7);

    let copies = s.copies_for_book(book).await.unwrap();
    assert_eq!(copies.len(), 1, "same place, new bytes is the same copy");
    let place = &copies[0].places[0];
    assert_ne!(place.last_hash, hash_before);
    assert_eq!(
        place.last_hash.as_deref(),
        Some(bookmole::files::sha256_of(&p).unwrap().as_str())
    );
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert!(rows.iter().all(|r| r.copy_id == Some(copy)));

    let r = rescan_path_place(s, copy, &reference, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(r.outcome, RescanOutcome::Unchanged);
}

#[tokio::test]
async fn a_missing_file_marks_the_place_and_leaves_the_copy() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("n"));
    let (copy, reference) = copy_with_path(&e, book, &p).await;
    std::fs::remove_file(&p).unwrap();

    let r = rescan_path_place(s, copy, &reference, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(r.outcome, RescanOutcome::Missing);
    let c = s.get_copy(copy).await.unwrap().unwrap();
    assert!(c.places[0].missing_since.is_some());
    assert_eq!(s.copies_for_book(book).await.unwrap().len(), 1);

    write(tmp.path(), "a.pdf", &fixture("n"));
    bump_mtime(&p, 100);
    let r = rescan_path_place(s, copy, &reference, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(r.outcome, RescanOutcome::Reimported);
    assert!(
        s.get_copy(copy).await.unwrap().unwrap().places[0]
            .missing_since
            .is_none()
    );
}

#[tokio::test]
async fn a_removed_annotation_is_removed_unless_it_carries_ours() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("n"));
    let (copy, _) = copy_with_path(&e, book, &p).await;
    import_pdf_annotations(s, book, Some(copy), &p, &Operation::batch())
        .await
        .unwrap();
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    let id_of = |nm: &str| {
        rows.iter()
            .find(|r| r.origin_id.as_deref() == Some(nm))
            .unwrap()
            .id
    };
    s.set_annotation(id_of("nm-under"), Some("mine"))
        .await
        .unwrap();

    let mut one = page_one("n");
    one.annots.truncate(1);
    write(
        tmp.path(),
        "a.pdf",
        &synthetic_annotated_pdf(&[one, page_two()]),
    );
    let sum = import_pdf_annotations(s, book, Some(copy), &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(sum.removed, 3);
    let kept: Vec<_> = sum
        .diagnostics
        .iter()
        .filter(|d| matches!(d.kind, DiagnosticKind::PdfAnnotationsKept { count: 1, .. }))
        .collect();
    assert_eq!(kept.len(), 1);
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().any(|r| r.id == id_of("nm-under")));
}

#[tokio::test]
async fn no_copy_means_nothing_is_removed() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("n"));
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    write(
        tmp.path(),
        "a.pdf",
        &synthetic_annotated_pdf(&[SyntheticPage::default()]),
    );
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(sum.removed, 0);
    assert_eq!(
        s.imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap()
            .len(),
        7
    );
}

#[tokio::test]
async fn a_file_with_no_annotations_is_an_empty_import() {
    let (tmp, e) = engine().await;
    let book = seed_book(&e, "A").await;
    let bytes = synthetic_annotated_pdf(&[SyntheticPage {
        lines: vec![(72.0, 700.0, 1, LINE.into())],
        annots: vec![],
    }]);
    let p = write(tmp.path(), "a.pdf", &bytes);
    let sum = import_pdf_annotations(e.storage(), book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(
        (
            sum.inserted,
            sum.updated,
            sum.unchanged,
            sum.removed,
            sum.unparsed
        ),
        (0, 0, 0, 0, 0)
    );
    assert!(sum.diagnostics.is_empty());
}

#[tokio::test]
async fn hostile_files_degrade_to_a_diagnostic_and_remove_nothing() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let good = write(tmp.path(), "good.pdf", &fixture("n"));
    let (copy, _) = copy_with_path(&e, book, &good).await;
    import_pdf_annotations(s, book, Some(copy), &good, &Operation::batch())
        .await
        .unwrap();

    let full = fixture("n");
    let mut encrypted = String::from_utf8(full.clone()).unwrap();
    encrypted = encrypted.replace(
        "/Root 1 0 R",
        "/Root 1 0 R /Encrypt << /Filter /Standard /V 1 /R 2 /Length 40 \
         /O (00000000000000000000000000000000) /U (00000000000000000000000000000000) /P -4 >>",
    );
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("text.pdf", b"this is not a pdf".to_vec()),
        ("empty.pdf", Vec::new()),
        ("truncated.pdf", full[..full.len() / 2].to_vec()),
        (
            "garbage.pdf",
            (0..4096u32).map(|i| (i * 31 % 251) as u8).collect(),
        ),
        ("encrypted.pdf", encrypted.into_bytes()),
    ];
    for (name, bytes) in cases {
        let p = write(tmp.path(), name, &bytes);
        let sum = import_pdf_annotations(s, book, Some(copy), &p, &Operation::batch())
            .await
            .unwrap();
        assert_eq!(
            sum.inserted + sum.updated + sum.unchanged + sum.removed,
            0,
            "{name}"
        );
        assert_eq!(sum.diagnostics.len(), 1, "{name}");
        assert!(
            matches!(
                sum.diagnostics[0].kind,
                DiagnosticKind::PdfUnreadable { .. } | DiagnosticKind::PdfEncrypted { .. }
            ),
            "{name}: {:?}",
            sum.diagnostics[0].kind
        );
        if name == "encrypted.pdf" {
            assert!(matches!(
                sum.diagnostics[0].kind,
                DiagnosticKind::PdfEncrypted { .. }
            ));
        }
    }
    let sum = import_pdf_annotations(
        s,
        book,
        Some(copy),
        &tmp.path().join("nope.pdf"),
        &Operation::batch(),
    )
    .await
    .unwrap();
    assert!(matches!(
        sum.diagnostics[0].kind,
        DiagnosticKind::PdfUnreadable { .. }
    ));
    assert_eq!(
        s.imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap()
            .len(),
        7
    );
}

fn twin(note: &str) -> SyntheticPage {
    SyntheticPage {
        lines: vec![(72.0, 700.0, 1, LINE.into())],
        annots: vec![
            markup(
                "Highlight",
                10,
                19,
                &format!("/NM (nm-same) /Contents ({note})"),
            ),
            markup("Underline", 35, 43, &format!("/Contents ({note})")),
        ],
    }
}

fn counts(s: &bookmole::HighlightImportSummary) -> (usize, usize, usize, usize) {
    (s.inserted, s.updated, s.unchanged, s.removed)
}

#[tokio::test]
async fn two_copies_annotated_at_the_same_place_are_two_highlights() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let pa = write(
        tmp.path(),
        "a.pdf",
        &synthetic_annotated_pdf(&[twin("in a")]),
    );
    let pb = write(
        tmp.path(),
        "b.pdf",
        &synthetic_annotated_pdf(&[twin("in b")]),
    );
    let (ca, _) = copy_with_path(&e, book, &pa).await;
    let (cb, _) = copy_with_path(&e, book, &pb).await;

    let a = import_pdf_annotations(s, book, Some(ca), &pa, &Operation::batch())
        .await
        .unwrap();
    let b = import_pdf_annotations(s, book, Some(cb), &pb, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(counts(&a), (2, 0, 0, 0));
    assert_eq!(
        counts(&b),
        (2, 0, 0, 0),
        "B's same /NM and same place are B's own"
    );
    let rows_of = |copy: i64| {
        let s = s.clone();
        async move {
            s.imported_highlights(book, HighlightOrigin::Preview)
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.copy_id == Some(copy))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(rows_of(ca).await.len(), 2);
    assert_eq!(rows_of(cb).await.len(), 2);

    write(
        tmp.path(),
        "b.pdf",
        &synthetic_annotated_pdf(&[twin("edited in b")]),
    );
    let b = import_pdf_annotations(s, book, Some(cb), &pb, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(counts(&b), (0, 2, 0, 0));
    assert!(
        rows_of(ca)
            .await
            .iter()
            .all(|r| r.origin_note.as_deref() == Some("in a"))
    );
    assert!(
        rows_of(cb)
            .await
            .iter()
            .all(|r| r.origin_note.as_deref() == Some("edited in b"))
    );
    let a = import_pdf_annotations(s, book, Some(ca), &pa, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(counts(&a), (0, 0, 2, 0));

    write(
        tmp.path(),
        "b.pdf",
        &synthetic_annotated_pdf(&[SyntheticPage::default()]),
    );
    let b = import_pdf_annotations(s, book, Some(cb), &pb, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(counts(&b), (0, 0, 0, 2));
    assert!(rows_of(cb).await.is_empty());
    assert_eq!(rows_of(ca).await.len(), 2);
}

#[tokio::test]
async fn a_merged_copy_re_imports_both_files_without_duplicating_or_removing() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let pa = write(
        tmp.path(),
        "a.pdf",
        &synthetic_annotated_pdf(&[twin("in a")]),
    );
    let pb = write(
        tmp.path(),
        "b.pdf",
        &synthetic_annotated_pdf(&[twin("in b")]),
    );
    let (ca, _) = copy_with_path(&e, book, &pa).await;
    let (cb, _) = copy_with_path(&e, book, &pb).await;
    import_pdf_annotations(s, book, Some(ca), &pa, &Operation::batch())
        .await
        .unwrap();
    import_pdf_annotations(s, book, Some(cb), &pb, &Operation::batch())
        .await
        .unwrap();

    s.merge_copies(ca, cb).await.unwrap();
    for p in [&pb, &pa] {
        let sum = import_pdf_annotations(s, book, Some(ca), p, &Operation::batch())
            .await
            .unwrap();
        assert_eq!(counts(&sum), (0, 0, 2, 0), "{}", p.display());
    }
    let all = || {
        let s = s.clone();
        async move {
            s.imported_highlights(book, HighlightOrigin::Preview)
                .await
                .unwrap()
        }
    };
    assert_eq!(all().await.len(), 4);

    // With two files behind one copy a row's source file is unknown, so a file that lost its
    // annotations removes nothing.
    write(
        tmp.path(),
        "a.pdf",
        &synthetic_annotated_pdf(&[SyntheticPage::default()]),
    );
    let sum = import_pdf_annotations(s, book, Some(ca), &pa, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(sum.removed, 0);
    assert_eq!(all().await.len(), 4);
}

#[tokio::test]
async fn a_first_import_with_no_copy_is_claimed_by_the_copy() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("n"));
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    let (copy, _) = copy_with_path(&e, book, &p).await;
    let sum = import_pdf_annotations(s, book, Some(copy), &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(counts(&sum), (0, 0, 7, 0));
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().all(|r| r.copy_id == Some(copy)));
}

#[tokio::test]
async fn a_run_past_the_glyph_cap_leaves_its_page_text_unavailable() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let hostile = SyntheticPage {
        lines: vec![
            (72.0, 700.0, 1, LINE.into()),
            (72.0, 600.0, 1, "x".repeat(500_000)),
        ],
        annots: vec![markup(
            "Highlight",
            10,
            19,
            "/NM (nm-long) /Contents (kept)",
        )],
    };
    let p = write(
        tmp.path(),
        "long.pdf",
        &synthetic_annotated_pdf(&[hostile, page_one("n")]),
    );
    let started = std::time::Instant::now();
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    assert_eq!(sum.inserted, 1 + 5);
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    let by = |nm: &str| {
        rows.iter()
            .find(|r| r.origin_id.as_deref() == Some(nm))
            .unwrap()
    };
    let long = by("nm-long");
    assert!(long.text_unavailable);
    assert_eq!(long.text, "");
    assert_eq!(long.origin_note.as_deref(), Some("kept"));
    assert_eq!(by("nm-high").text, "brown fox");
}

fn pos0_numbers(pos0: &str) -> Vec<f64> {
    let nums = pos0.splitn(3, ':').nth(2).unwrap();
    nums.split(',')
        .filter(|n| !n.is_empty())
        .map(|n| n.parse::<f64>().unwrap())
        .collect()
}

fn assert_finite_place(h: &bookmole::ImportedHighlight) {
    let pos0 = h.pos0.as_deref().unwrap();
    for text in [pos0, h.identity.as_str()] {
        let lower = text.to_ascii_lowercase();
        assert!(!lower.contains("inf") && !lower.contains("nan"), "{text}");
    }
    for n in pos0_numbers(pos0) {
        assert!(n.is_finite() && n.abs() <= 100_000.0, "{pos0}");
    }
}

#[tokio::test]
async fn non_finite_and_far_off_coordinates_never_reach_a_place() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    // `lopdf` reads a real as f32, so fifty digits are an infinity; 1e20 is finite but
    // nowhere near a 612 x 792 page.
    let inf = format!("1{}.0", "0".repeat(50));
    let huge = "100000000000000000000.0";
    let page = SyntheticPage {
        lines: vec![(72.0, 700.0, 1, LINE.into())],
        annots: vec![
            format!(
                "/Subtype /Highlight /Rect [{inf} 697 -{inf} 712] \
                 /QuadPoints [{inf} 712 {inf} 712 -{inf} 697 {inf} 697]"
            ),
            format!(
                "/Subtype /Highlight /NM (huge-quads) /Rect [144 697 208.8 712] \
                 /QuadPoints [{huge} 712 -{huge} 712 144 697 208.8 697]"
            ),
            format!(
                "/Subtype /Highlight /NM (huge-rect) /Rect [-{huge} 697 {huge} 712] \
                 /QuadPoints [{}]",
                quad(10, 19)
            ),
            format!("/Subtype /Text /NM (inf-note) /Rect [-{inf} 0 0 0] /Contents (a note)"),
        ],
    };
    let p = write(tmp.path(), "a.pdf", &synthetic_annotated_pdf(&[page]));
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((sum.inserted, sum.unparsed), (3, 1));

    let built = highlights_of(
        &scan_pdf_annotations(&p, &Operation::batch()).unwrap(),
        None,
    );
    assert_eq!(built.len(), 3);
    built.iter().for_each(assert_finite_place);
    let b = |nm: &str| {
        built
            .iter()
            .find(|h| h.origin_id.as_deref() == Some(nm))
            .unwrap()
    };
    assert!(b("huge-quads").text_unavailable);
    assert_eq!(
        b("huge-quads").pos0.as_deref(),
        Some("p1:h:144,697,208.8,712")
    );
    assert_eq!(b("huge-rect").text, "brown fox");
    assert_eq!(
        b("huge-rect").pos0.as_deref(),
        Some("p1:h:144,712,208.8,712,144,697,208.8,697")
    );
    assert_eq!(b("inf-note").pos0.as_deref(), Some("p1:t:"));

    let hand = PdfScan {
        annotations: vec![
            PdfAnnotation {
                page: 1,
                page_label: None,
                kind: AnnotKind::Highlight,
                name: None,
                rect: Some([f64::NAN, 0.0, f64::INFINITY, 1.0]),
                quads: vec![[1.0; 8], [f64::NAN; 8]],
                contents: None,
                made_at: None,
                color: None,
                text: None,
            },
            PdfAnnotation {
                page: 1,
                page_label: None,
                kind: AnnotKind::Underline,
                name: None,
                rect: None,
                quads: vec![[1e300; 8]; 256],
                contents: None,
                made_at: None,
                color: None,
                text: None,
            },
        ],
        unparsed: 0,
        truncated: false,
    };
    let built = highlights_of(&hand, None);
    for h in &built {
        let pos0 = h.pos0.as_deref().unwrap();
        assert!(pos0.len() <= 24 * 1024, "{}", pos0.len());
        for text in [pos0, h.identity.as_str()] {
            assert!(!text.to_ascii_lowercase().contains("nan"), "{text}");
            assert!(!text.to_ascii_lowercase().contains("inf"), "{text}");
        }
        assert!(pos0_numbers(pos0).iter().all(|n| n.is_finite()));
    }
    assert_eq!(built[0].pos0.as_deref(), Some("p1:h:"));
    assert_eq!(built[0].identity, "1|h|0,0,0,0");
}

#[tokio::test]
async fn a_file_past_the_quad_budget_stops_there_and_counts_the_rest() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    // 200 annotations of 256 quads is 51 200 quads; the file's budget is 50 000.
    let quads = vec![quad(10, 19); 256].join(" ");
    let annot = format!("/Subtype /Highlight /Rect [144 697 208.8 712] /QuadPoints [{quads}]");
    let page = SyntheticPage {
        lines: vec![(72.0, 700.0, 1, LINE.into())],
        annots: vec![annot; 200],
    };
    let p = write(tmp.path(), "many.pdf", &synthetic_annotated_pdf(&[page]));
    let scan = scan_pdf_annotations(&p, &Operation::batch()).unwrap();
    assert_eq!((scan.annotations.len(), scan.unparsed), (195, 5));
    let total: usize = scan.annotations.iter().map(|a| a.quads.len()).sum();
    assert!(total <= 50_000);

    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((sum.inserted, sum.unparsed), (195, 5));
}

#[tokio::test]
async fn rows_from_a_full_scan_survive_a_later_capped_scan() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let quads = vec![quad(10, 19); 256].join(" ");
    let marked = format!(
        "/Subtype /Highlight /NM (x-marks) /Rect [144 697 208.8 712] /QuadPoints [{quads}]"
    );
    let page = |annots: Vec<String>| SyntheticPage {
        lines: vec![(72.0, 700.0, 1, LINE.into())],
        annots,
    };
    let p = write(
        tmp.path(),
        "many.pdf",
        &synthetic_annotated_pdf(&[page(vec![marked.clone()])]),
    );
    let (copy, _) = copy_with_path(&e, book, &p).await;
    let first = import_pdf_annotations(s, book, Some(copy), &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((first.inserted, first.unparsed), (1, 0));
    assert!(
        !first
            .diagnostics
            .iter()
            .any(|d| matches!(d.kind, DiagnosticKind::PdfScanIncomplete { .. })),
        "a complete scan says nothing"
    );

    let filler = format!("/Subtype /Highlight /Rect [144 697 208.8 712] /QuadPoints [{quads}]");
    let mut annots = vec![filler; 196];
    annots.push(marked);
    write(
        tmp.path(),
        "many.pdf",
        &synthetic_annotated_pdf(&[page(annots)]),
    );
    let scan = scan_pdf_annotations(&p, &Operation::batch()).unwrap();
    assert!(!scan.is_complete());

    let second = import_pdf_annotations(s, book, Some(copy), &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((second.inserted, second.unparsed), (195, 2));
    assert_eq!(second.removed, 0, "an incomplete scan removes nothing");
    assert!(
        second
            .diagnostics
            .iter()
            .any(|d| matches!(d.kind, DiagnosticKind::PdfScanIncomplete { .. }))
    );
    assert!(
        s.imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap()
            .iter()
            .any(|r| r.origin_id.as_deref() == Some("x-marks"))
    );
}

#[tokio::test]
async fn the_facade_adds_a_named_pdf_and_rescans_the_books_pdfs() {
    use bookmole::EngineError;
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("first"));

    let sum = e.import_preview_file(book, &p).await.unwrap();
    assert_eq!(counts(&sum), (7, 0, 0, 0));
    let copies = s.copies_for_book(book).await.unwrap();
    assert_eq!(copies.len(), 1, "added as a file of the book: one copy");
    let paths = copies[0]
        .places
        .iter()
        .filter(|pl| pl.kind == PlaceKind::Path)
        .count();
    assert_eq!(paths, 1);
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert!(rows.iter().all(|r| r.copy_id == Some(copies[0].id)));

    let again = e.import_preview_file(book, &p).await.unwrap();
    assert_eq!(counts(&again), (0, 0, 7, 0));
    assert_eq!(s.copies_for_book(book).await.unwrap().len(), 1);

    let r = e.import_preview_annotations(book).await.unwrap();
    assert_eq!(r.places.len(), 1);
    assert_eq!(r.places[0].copy_id, copies[0].id);
    assert_eq!(r.places[0].outcome, RescanOutcome::Unchanged);
    assert_eq!(r.totals.inserted, 0);

    write(tmp.path(), "a.pdf", &fixture("second"));
    bump_mtime(&p, 100);
    let r = e.import_preview_annotations(book).await.unwrap();
    assert_eq!(r.places[0].outcome, RescanOutcome::Reimported);
    assert_eq!((r.totals.updated, r.totals.unchanged), (1, 6));
    assert!(r.totals.diagnostics.is_empty());

    std::fs::remove_file(&p).unwrap();
    let r = e.import_preview_annotations(book).await.unwrap();
    assert_eq!(r.places[0].outcome, RescanOutcome::Missing);

    let missing = e
        .import_preview_file(book, &tmp.path().join("nope.pdf"))
        .await;
    assert!(
        matches!(missing, Err(EngineError::NotFound(_))),
        "{missing:?}"
    );
    let txt = write(tmp.path(), "notes.txt", b"not a pdf");
    let wrong = e.import_preview_file(book, &txt).await;
    assert!(
        matches!(wrong, Err(EngineError::InvalidInput(_))),
        "{wrong:?}"
    );
    let dir = tmp.path().join("folder.pdf");
    std::fs::create_dir_all(&dir).unwrap();
    let wrong = e.import_preview_file(book, &dir).await;
    assert!(
        matches!(wrong, Err(EngineError::InvalidInput(_))),
        "{wrong:?}"
    );
    let nobody = e.import_preview_annotations(9_999).await;
    assert!(
        matches!(nobody, Err(EngineError::NotFound(_))),
        "{nobody:?}"
    );

    let other = seed_book(&e, "B").await;
    let theirs = write(tmp.path(), "b.pdf", &fixture("third"));
    e.import_preview_file(book, &theirs).await.unwrap();
    let taken = e.import_preview_file(other, &theirs).await;
    assert!(
        matches!(taken, Err(EngineError::InvalidInput(_))),
        "{taken:?}"
    );
    assert!(s.copies_for_book(other).await.unwrap().is_empty());
}

#[tokio::test]
async fn adding_an_annotated_pdf_as_a_file_reads_its_annotations() {
    use bookmole::{FileImportOptions, FileOutcome};
    let (tmp, e) = engine().await;
    let s = e.storage();

    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("already there"));
    let report = e.add_file_to_book(book, &p).await.unwrap();
    assert_eq!(report.outcome, FileOutcome::Stored);
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 7, "every annotation in the file, read on add");
    let copy = s.copies_for_book(book).await.unwrap()[0].id;
    assert!(rows.iter().all(|r| r.origin == HighlightOrigin::Preview));
    assert!(rows.iter().all(|r| r.copy_id == Some(copy)));
    let r = e.import_preview_annotations(book).await.unwrap();
    assert_eq!(r.places.len(), 1);
    assert_eq!(r.places[0].outcome, RescanOutcome::Unchanged);
    assert_eq!(counts(&r.totals), (0, 0, 0, 0));

    let q = write(tmp.path(), "a-second-book.pdf", &fixture("also there"));
    let report = e
        .import_file(&q, FileImportOptions { new: true })
        .await
        .unwrap();
    let made = report.book_id.unwrap();
    assert_ne!(made, book);
    let rows = s
        .imported_highlights(made, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 7);
    let r = e.import_preview_annotations(made).await.unwrap();
    assert_eq!(r.places[0].outcome, RescanOutcome::Unchanged);

    write(tmp.path(), "a.pdf", &fixture("edited before the re-add"));
    e.add_file_to_book(book, &p).await.unwrap();
    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 7);
    assert!(
        rows.iter()
            .any(|r| r.origin_note.as_deref() == Some("edited before the re-add"))
    );

    let fresh = seed_book(&e, "C").await;
    let named = write(tmp.path(), "c.pdf", &fixture("named"));
    let sum = e.import_preview_file(fresh, &named).await.unwrap();
    assert_eq!(counts(&sum), (7, 0, 0, 0));
}

#[tokio::test]
async fn finding_a_moved_pdf_reads_its_annotations_into_the_same_copy() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "A").await;
    let p = write(tmp.path(), "a.pdf", &fixture("before"));
    e.import_preview_file(book, &p).await.unwrap();
    let copy = s.copies_for_book(book).await.unwrap()[0].id;

    std::fs::remove_file(&p).unwrap();
    let moved_dir = tmp.path().join("moved");
    std::fs::create_dir_all(&moved_dir).unwrap();
    let q = write(&moved_dir, "a.pdf", &fixture("after the move"));

    let found = e.relocate_copy_file(copy, &q).await.unwrap();
    assert_eq!(found.id, copy);
    let paths: Vec<&str> = found
        .places
        .iter()
        .filter(|pl| pl.kind == PlaceKind::Path)
        .map(|pl| pl.reference.as_str())
        .collect();
    assert_eq!(paths, vec![q.display().to_string().as_str()]);
    assert_eq!(s.copies_for_book(book).await.unwrap().len(), 1);

    let rows = s
        .imported_highlights(book, HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(rows.len(), 7, "the same highlights, not a second set");
    assert!(rows.iter().all(|r| r.copy_id == Some(copy)));
    assert!(
        rows.iter()
            .any(|r| r.origin_note.as_deref() == Some("after the move")
                || r.text == "after the move"),
        "the annotations at the new place were read"
    );

    let r = e.import_preview_annotations(book).await.unwrap();
    assert_eq!(r.places.len(), 1);
    assert_eq!(r.places[0].outcome, RescanOutcome::Unchanged);

    let sources = e.copy_highlight_sources(book).await.unwrap();
    let preview = sources
        .iter()
        .find(|s| s.origin == HighlightOrigin::Preview)
        .unwrap();
    assert_eq!(preview.copy_id, Some(copy));
    assert!(preview.last_read_at.is_some());
}

/// Annotations read from a PDF of a book in Recently deleted are kept under it; it stays
/// there, the summary says so, and they are newer work.
#[tokio::test]
async fn a_pdf_of_a_removed_book_keeps_its_annotations_there() {
    let (tmp, e) = engine().await;
    let book = seed_book(&e, "A").await;
    e.remove_book(book).await.unwrap();
    let p = write(tmp.path(), "a.pdf", &fixture("remember this"));

    let sum = e.import_preview_file(book, &p).await.unwrap();
    assert_eq!(sum.inserted, 7);
    assert!(
        sum.diagnostics.iter().any(|d| matches!(
            d.kind,
            bookmole::DiagnosticKind::BookInRecentlyDeleted { book_id, .. } if book_id == book
        )),
        "{:?}",
        sum.diagnostics
    );
    assert!(e.book_removal(book).await.unwrap().unwrap().newer_work);
}

const COURIER: &str =
    "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>";
const HELVETICA: &str =
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

/// A highlight over the line at `y`, from `x0` to `x1`.
fn over(x0: f64, x1: f64, y: f64) -> String {
    let (lo, hi) = (y - 3.0, y + 12.0);
    format!(
        "/Subtype /Highlight /Rect [{x0} {lo} {x1} {hi}] \
         /QuadPoints [{x0} {hi} {x1} {hi} {x0} {lo} {x1} {lo}]"
    )
}

/// What the one-page file's highlights read, in the file's order; `None` where the words could
/// not be stated.
fn words_under(
    content: &str,
    resources: &str,
    objects: &[String],
    marks: &[String],
) -> Vec<Option<String>> {
    let dir = tempfile::tempdir().unwrap();
    let pdf = write(
        dir.path(),
        "typeset.pdf",
        &synthetic_typeset_pdf(content, resources, objects, marks),
    );
    let scan = scan_pdf_annotations(&pdf, &Operation::batch()).unwrap();
    assert_eq!(scan.annotations.len(), marks.len());
    scan.annotations.into_iter().map(|a| a.text).collect()
}

/// A typesetter draws no spaces: it moves the pen between words, inside one string's kerning or
/// with a new position. The words come apart where the pen moved, and nowhere a kern is.
#[test]
fn words_set_apart_by_moving_the_pen_read_as_words() {
    let content = "BT /F1 12 Tf 72 700 Td [(Middle) -100 (march) -400 (is) -400 (long)] TJ \
                   250 0 Td (indeed) Tj ET";
    let got = words_under(
        content,
        "/Font << /F1 5 0 R >>",
        &[COURIER.into()],
        &[over(60.0, 400.0, 700.0)],
    );
    assert_eq!(got, [Some("Middlemarch is long indeed".to_string())]);
}

/// Space the file asks for between every letter moves the letters, and is not a gap between
/// words.
#[test]
fn letters_spaced_by_the_file_stay_one_word() {
    let content = "BT /F1 12 Tf 3 Tc 72 700 Td (Dorothea) Tj ET";
    let got = words_under(
        content,
        "/Font << /F1 5 0 R >>",
        &[COURIER.into()],
        // Unspaced, the word ends at 129.6; spaced, its last letter starts at 143.4.
        &[over(60.0, 200.0, 700.0), over(140.0, 200.0, 700.0)],
    );
    assert_eq!(got, [Some("Dorothea".to_string()), Some("a".to_string())]);
}

/// A page whose words are drawn by a form, as a paper stamped after it was made is: the words
/// are read where the form's matrix puts them.
#[test]
fn words_drawn_by_a_form_are_read_where_the_form_puts_them() {
    let form = synthetic_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Matrix [1 0 0 1 100 -50] \
         /Resources << /Font << /F1 6 0 R >> >>",
        "BT /F1 12 Tf 72 700 Td (Dorothea Brooke) Tj ET",
    );
    let got = words_under(
        "q /Fm1 Do Q",
        "/XObject << /Fm1 5 0 R >>",
        &[form, COURIER.into()],
        &[
            over(172.0, 172.0 + 8.0 * 7.2, 650.0),
            over(72.0, 300.0, 700.0),
        ],
    );
    assert_eq!(got, [Some("Dorothea".to_string()), None]);
}

/// A form that draws itself ends at a cap, and no highlight on its page claims words.
#[test]
fn a_form_that_draws_itself_ends_and_leaves_the_page_unread() {
    let form = synthetic_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] \
         /Resources << /Font << /F1 6 0 R >> /XObject << /Fm1 5 0 R >> >>",
        "BT /F1 12 Tf 72 700 Td (Dorothea Brooke) Tj ET /Fm1 Do",
    );
    let got = words_under(
        "/Fm1 Do",
        "/XObject << /Fm1 5 0 R >>",
        &[form, COURIER.into()],
        &[over(72.0, 300.0, 700.0)],
    );
    assert_eq!(got, [None]);
}

/// A composite font, as most papers not set by TeX use: two bytes a glyph, widths by glyph
/// number, and a map to Unicode in which one glyph may read as two letters or as a joined one.
/// A glyph the map leaves out makes its line unreadable, and only its line.
#[test]
fn a_composite_font_is_read_through_its_map_to_unicode() {
    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /Body /Encoding /Identity-H \
                /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>";
    let descendant = "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Body \
                      /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
                      /DW 1000 /W [1 [600 600 600] 4 6 600] >>";
    let map = synthetic_stream(
        "",
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
         /CMapName /Body def /CMapType 2 def \
         1 begincodespacerange <0000> <FFFF> endcodespacerange \
         6 beginbfchar <0001> <00660069> <0002> <006E> <0003> <0064> <0004> <FB02> \
         <0005> <0061> <0006> <0077> endbfchar \
         endcmap CMapName currentdict /CMap defineresource pop end end",
    );
    // "find", then a pen move, then "flaw"; on the next line "find" with a glyph the map omits.
    let content = "BT /F1 12 Tf 72 700 Td [<000100020003> -500 <000400050006>] TJ \
                   0 -40 Td <0001000200030009> Tj ET";
    let got = words_under(
        content,
        "/Font << /F1 5 0 R >>",
        &[font.into(), descendant.into(), map],
        &[over(60.0, 300.0, 700.0), over(60.0, 300.0, 660.0)],
    );
    assert_eq!(got, [Some("find flaw".to_string()), None]);
}

/// Text that cannot be read refuses the lines it runs into, not the lines it runs beside: a
/// stamp set up the margin leaves the page's lines readable.
#[test]
fn unreadable_text_up_the_margin_leaves_the_lines_readable() {
    let content = "BT /F2 12 Tf 0 1 -1 0 30 300 Tm (stamped up the margin) Tj ET \
                   BT /F1 12 Tf 72 700 Td (Dorothea Brooke) Tj ET \
                   BT /F2 12 Tf 20 500 Td (unread) Tj /F1 12 Tf 100 0 Td (Casaubon) Tj ET";
    let got = words_under(
        content,
        "/Font << /F1 5 0 R /F2 6 0 R >>",
        &[COURIER.into(), HELVETICA.into()],
        &[over(60.0, 300.0, 700.0), over(110.0, 300.0, 500.0)],
    );
    assert_eq!(got, [Some("Dorothea Brooke".to_string()), None]);
}

/// Three lines set solid, the middle one marked: each line's baseline, 12 points apart, in
/// 12-point Courier, whose letters reach about 9.5 points above the baseline and 2.6 below.
const SOLID: &str = "BT /F1 12 Tf 72 712 Td (Miss Brooke had that kind) Tj \
                     0 -12 Td (of beauty which seems to be) Tj \
                     0 -12 Td (thrown into relief by poor dress) Tj ET";
const MIDDLE: &str = "of beauty which seems to be";

/// A highlight whose one quad has these corners, in this order.
fn quad_of(corners: [(f64, f64); 4]) -> String {
    let points: String = corners.iter().map(|(x, y)| format!("{x} {y} ")).collect();
    format!("/Subtype /Highlight /Rect [72 690 300 715] /QuadPoints [{points}]")
}

/// Apps disagree on the order a quad's corners are written in: the standard says anticlockwise
/// from the bottom left, most apps write the top edge first, and some the bottom edge first.
/// The same line is read whichever it is.
#[test]
fn a_quad_reads_the_same_line_in_whatever_order_its_corners_are_written() {
    let (x0, x1, lo, hi) = (72.0, 72.0 + 27.0 * 7.2, 697.4, 709.5);
    let (tl, tr, bl, br) = ((x0, hi), (x1, hi), (x0, lo), (x1, lo));
    let marks = [
        quad_of([tl, tr, bl, br]),
        quad_of([bl, br, tr, tl]),
        quad_of([bl, br, tl, tr]),
        quad_of([tr, tl, br, bl]),
    ];
    let got = words_under(SOLID, "/Font << /F1 5 0 R >>", &[COURIER.into()], &marks);
    assert_eq!(got, vec![Some(MIDDLE.to_string()); marks.len()]);
}

/// Apps disagree on how tall a quad is: the letters' own box, the whole line from one baseline
/// gap to the next, or that with a margin, and an underline may be drawn as a thin box at the
/// baseline's foot. On lines set solid, each still reads its own line and no neighbour's.
#[test]
fn a_quad_reads_its_own_line_however_tall_its_app_draws_it() {
    let (x0, x1) = (72.0, 72.0 + 27.0 * 7.2);
    let boxed = |lo: f64, hi: f64| quad_of([(x0, hi), (x1, hi), (x0, lo), (x1, lo)]);
    let marks = [
        // The letters: descender to ascender.
        boxed(700.0 - 2.6, 700.0 + 9.5),
        // The line: a whole leading, hung from the ascender.
        boxed(700.0 + 9.5 - 12.0, 700.0 + 9.5),
        // The line with two points of margin above and below.
        boxed(700.0 - 2.6 - 2.0, 700.0 + 9.5 + 2.0),
        // The x-height only, as a tight highlighter draws.
        boxed(700.0, 700.0 + 6.0),
    ];
    let got = words_under(SOLID, "/Font << /F1 5 0 R >>", &[COURIER.into()], &marks);
    assert_eq!(got, vec![Some(MIDDLE.to_string()); marks.len()]);

    // An underline drawn as a sliver under the baseline holds no letter's middle: it has a
    // place and no words, and never a neighbour's.
    let sliver = [boxed(700.0 - 2.0, 700.0 - 1.0)];
    let got = words_under(SOLID, "/Font << /F1 5 0 R >>", &[COURIER.into()], &sliver);
    assert_eq!(got, [None]);
}

/// A quad's sides overhang its first and last letters by an app's margin, or stop a little
/// inside them; the words are the same.
#[test]
fn a_quad_reads_whole_words_whether_its_sides_overhang_or_fall_short() {
    // "beauty": letters 3 to 9 of the middle line.
    let (from, to) = (72.0 + 3.0 * 7.2, 72.0 + 9.0 * 7.2);
    let boxed = |x0: f64, x1: f64| quad_of([(x0, 709.5), (x1, 709.5), (x0, 697.4), (x1, 697.4)]);
    let marks = [
        boxed(from, to),
        boxed(from - 2.0, to + 2.0),
        boxed(from + 1.5, to - 1.5),
    ];
    let got = words_under(SOLID, "/Font << /F1 5 0 R >>", &[COURIER.into()], &marks);
    assert_eq!(got, vec![Some("beauty".to_string()); marks.len()]);
}

/// A paper whose first page is drawn by a form still states its title: the first-page reader
/// enters the form as the reader of marks does.
#[test]
fn a_title_drawn_by_a_form_is_read_from_the_first_page() {
    let form = synthetic_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] \
         /Resources << /Font << /F1 6 0 R >> >>",
        "BT /F1 24 Tf 72 700 Td (A Study of Provincial Life) Tj ET \
         BT /F1 10 Tf 72 660 Td (Miss Brooke had that kind of beauty which seems to be) Tj \
         0 -12 Td (thrown into relief by poor dress, and her hand and wrist were) Tj \
         0 -12 Td (so finely formed that she could wear sleeves not less bare) Tj ET",
    );
    let dir = tempfile::tempdir().unwrap();
    let pdf = write(
        dir.path(),
        "wrapped.pdf",
        &synthetic_typeset_pdf(
            "q /Fm1 Do Q",
            "/XObject << /Fm1 5 0 R >>",
            &[form, COURIER.into()],
            &[],
        ),
    );
    let evidence = bookmole::pdf::pdf_evidence(&pdf, &Operation::batch()).unwrap();
    assert!(
        format!("{:?}", evidence.titles).contains("A Study of Provincial Life"),
        "{:?}",
        evidence.titles
    );
}

/// A Type 1 font the page names no encoding for, its program in the file: `entries` are the
/// program's own table, and every code is 600 wide.
fn font_with_its_own_table(entries: &str) -> [String; 3] {
    let program = format!(
        "%!PS-AdobeFont-1.0: Symbols\n/FontName /Symbols def\n/Encoding 256 array\n\
         0 1 255 {{1 index exch /.notdef put}} for\n{entries}\nreadonly def\n\
         currentdict end\ncurrentfile eexec\n"
    );
    let widths = "600 ".repeat(256);
    [
        format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Symbols /FirstChar 0 /LastChar 255 \
             /Widths [{widths}] /FontDescriptor 6 0 R >>"
        ),
        "<< /Type /FontDescriptor /FontName /Symbols /Flags 4 /FontFile 7 0 R >>".to_string(),
        synthetic_stream(&format!("/Length1 {}", program.len()), &program),
    ]
}

/// A font that names no encoding reads as its own program says: in TeX's symbol font the
/// codes of `f` and `g` are the two braces. A code the program names with a glyph this reader
/// does not know leaves its line without words, as does a program that cannot be read.
#[test]
fn a_font_with_no_encoding_reads_as_its_own_program_says() {
    let own = font_with_its_own_table(
        "dup 102 /braceleft put dup 103 /braceright put dup 114 /r put dup 97 /a put \
         dup 99 /c put dup 101 /e put dup 120 /summationdisplay put",
    );
    let content = "BT /F1 12 Tf 72 700 Td (fraceg) Tj 0 -40 Td (racex) Tj ET";
    let marks = [over(60.0, 300.0, 700.0), over(60.0, 300.0, 660.0)];
    let got = words_under(content, "/Font << /F1 5 0 R >>", &own, &marks);
    assert_eq!(got, [Some("{race}".to_string()), None]);

    let mut unread = own;
    unread[2] = synthetic_stream("/Length1 9", "%!PS-junk");
    let got = words_under(content, "/Font << /F1 5 0 R >>", &unread, &marks);
    assert_eq!(got, [None, None]);
}

/// A highlight over the box from `(x0, y0)` to `(x1, y1)`.
fn boxed(x0: f64, y0: f64, x1: f64, y1: f64) -> String {
    format!(
        "/Subtype /Highlight /Rect [{x0} {y0} {x1} {y1}] \
         /QuadPoints [{x0} {y1} {x1} {y1} {x0} {y0} {x1} {y0}]"
    )
}

/// Text runs whichever way its matrix turns it: up a rotated page, down it, or upside down.
/// The gap between two words is measured along the way the text runs, so the words come
/// apart there as they do on a line that runs to the right.
#[test]
fn text_turned_on_the_page_reads_as_its_words() {
    const WORDS: &str = "[(Middlemarch) -400 (is) -400 (a) -400 (novel)] TJ";
    let read = |matrix: &str, marks: &[String]| {
        words_under(
            &format!("BT /F1 12 Tf {matrix} Tm {WORDS} ET"),
            "/Font << /F1 5 0 R >>",
            &[COURIER.into()],
            marks,
        )
    };
    let all = Some("Middlemarch is a novel".to_string());
    let last = Some("novel".to_string());
    // Up the page from (300, 100): the last word starts 115.2 along.
    assert_eq!(
        read(
            "0 1 -1 0 300 100",
            &[
                boxed(288.0, 98.0, 304.0, 254.0),
                boxed(288.0, 214.0, 304.0, 254.0)
            ]
        ),
        [all.clone(), last.clone()]
    );
    // Down the page from (300, 700).
    assert_eq!(
        read(
            "0 -1 1 0 300 700",
            &[
                boxed(296.0, 546.0, 312.0, 702.0),
                boxed(296.0, 546.0, 312.0, 586.0)
            ]
        ),
        [all.clone(), last.clone()]
    );
    // Upside down, leftwards from (300, 700).
    assert_eq!(
        read(
            "-1 0 0 -1 300 700",
            &[
                boxed(146.0, 688.0, 302.0, 704.0),
                boxed(146.0, 688.0, 186.0, 704.0)
            ]
        ),
        [all, last]
    );
}

/// A script written right to left is drawn in an order that is not its reading order, so a
/// mark over it states no words; a line of the same font beside it is read.
#[test]
fn text_written_right_to_left_states_no_words() {
    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /Body /Encoding /Identity-H \
                /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>";
    let descendant = "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Body /DW 600 >>";
    let map = synthetic_stream(
        "",
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
         /CMapName /Body def /CMapType 2 def \
         1 begincodespacerange <0000> <FFFF> endcodespacerange \
         5 beginbfchar <0001> <05D0> <0002> <05D1> <0003> <05D2> <0004> <0061> <0005> <0062> \
         endbfchar \
         endcmap CMapName currentdict /CMap defineresource pop end end",
    );
    let got = words_under(
        "BT /F1 12 Tf 72 700 Td <000300020001> Tj 0 -40 Td <00040005> Tj ET",
        "/Font << /F1 5 0 R >>",
        &[font.into(), descendant.into(), map],
        &[over(60.0, 300.0, 700.0), over(60.0, 300.0, 660.0)],
    );
    assert_eq!(got, [None, Some("ab".to_string())]);
}

/// A simple font, every code 600 wide, with `rest` in its dictionary.
fn simple_font(rest: &str) -> String {
    let widths = "600 ".repeat(256);
    format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Body /FirstChar 0 /LastChar 255 \
         /Widths [{widths}] {rest} >>"
    )
}

/// What `(ABCD fg)` and, a line below, `(CD fg)` read as in a font.
fn two_lines_in(objects: &[String]) -> Vec<Option<String>> {
    words_under(
        "BT /F1 12 Tf 72 700 Td (ABCD fg) Tj 0 -40 Td (CD fg) Tj ET",
        "/Font << /F1 5 0 R >>",
        objects,
        &[over(60.0, 300.0, 700.0), over(60.0, 300.0, 660.0)],
    )
}

fn some(text: &str) -> Option<String> {
    Some(text.to_string())
}

/// An encoding is read where the file states it exactly, code by code, and a code it does not
/// state leaves its line without words: nothing falls back to the standard encoding unasked.
#[test]
fn an_encoding_is_read_exactly_or_its_codes_are_left_unread() {
    let read = |rest: &str| two_lines_in(&[simple_font(rest)]);
    assert_eq!(
        read("/Encoding /WinAnsiEncoding"),
        [some("ABCD fg"), some("CD fg")]
    );
    // A dictionary that does not say it is an encoding is one all the same.
    assert_eq!(
        read("/Encoding << /Differences [65 /B] >>"),
        [some("BBCD fg"), some("CD fg")]
    );
    assert_eq!(
        read(
            "/Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [65 /uni0414 /uni0430 /Dcroat] >>"
        ),
        [some("ДаĐD fg"), some("ĐD fg")]
    );
    // Glyphs named by a number say nothing; the codes around them are still read.
    assert_eq!(
        read("/Encoding << /Type /Encoding /Differences [65 /g1 /g2] >>"),
        [None, some("CD fg")]
    );
    assert_eq!(read("/Encoding /FooEncoding"), [None, None]);
    assert_eq!(read("/Encoding [1 2 3]"), [None, None]);
    assert_eq!(read("/Encoding 99 0 R"), [None, None]);
    assert_eq!(
        read("/Encoding << /BaseEncoding /FooEncoding /Differences [65 /B] >>"),
        [None, None]
    );
    assert_eq!(read("/Encoding << /Differences [300 /B] >>"), [None, None]);
    let long = "/B ".repeat(600);
    assert_eq!(
        read(&format!("/Encoding << /Differences [0 {long}] >>")),
        [None, None]
    );

    // A map to Unicode that cannot be read is not the standard encoding.
    let garbage = synthetic_stream("", "garbage, not a map");
    assert_eq!(
        two_lines_in(&[simple_font("/ToUnicode 6 0 R"), garbage]),
        [None, None]
    );
}

/// A map to Unicode for one-byte codes, with `entries` as `<code> <unicode>` pairs.
fn one_byte_map(entries: &[(&str, &str)]) -> String {
    let pairs: String = entries
        .iter()
        .map(|(c, u)| format!("<{c}> <{u}> "))
        .collect();
    synthetic_stream(
        "",
        &format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
             /CMapName /Body def /CMapType 2 def \
             1 begincodespacerange <00> <FF> endcodespacerange \
             {} beginbfchar {pairs}endbfchar \
             endcmap CMapName currentdict /CMap defineresource pop end end",
            entries.len()
        ),
    )
}

/// A simple font's map to Unicode is read before the encoding it names, which reads the codes
/// the map leaves out, and all of them where the map cannot be read.
#[test]
fn a_map_to_unicode_is_read_before_the_encoding_a_font_names() {
    let font = simple_font("/Encoding /WinAnsiEncoding /ToUnicode 6 0 R");
    let map = one_byte_map(&[("41", "0414"), ("66", "0444")]);
    assert_eq!(
        two_lines_in(&[font.clone(), map]),
        [some("ДBCD фg"), some("CD фg")]
    );
    let garbage = synthetic_stream("", "garbage, not a map");
    assert_eq!(
        two_lines_in(&[font, garbage]),
        [some("ABCD fg"), some("CD fg")]
    );
}

/// A font that reads a code as a control, a mark that turns text around or a private character
/// says nothing a reader could read: the line with it states no words.
#[test]
fn a_code_read_as_no_readable_character_leaves_its_line_without_words() {
    for read_as in ["0000", "001B", "202E", "2066", "E000", "FFFD"] {
        let map = one_byte_map(&[
            ("41", read_as),
            ("42", "0042"),
            ("43", "0043"),
            ("44", "0044"),
            ("20", "0020"),
            ("66", "0066"),
            ("67", "0067"),
        ]);
        assert_eq!(
            two_lines_in(&[simple_font("/ToUnicode 6 0 R"), map]),
            [None, some("CD fg")],
            "{read_as}"
        );
    }
}

/// With no encoding named, only a Type 1 font with no program in the file, which is one of the
/// standard fonts, reads in the standard order. A TrueType font's codes are its program's.
/// `/Differences` with no base, over a program that is in the file and not read here, say only
/// the codes they name.
#[test]
fn the_standard_order_is_taken_only_where_the_format_says_so() {
    assert_eq!(
        two_lines_in(&[simple_font("")]),
        [some("ABCD fg"), some("CD fg")]
    );
    let truetype = simple_font("").replace("/Type1", "/TrueType");
    assert_eq!(two_lines_in(&[truetype]), [None, None]);
    let embedded = [
        simple_font(
            "/FontDescriptor 6 0 R /Encoding << /Differences [67 /C /D 32 /space 102 /f /g] >>",
        )
        .replace("/Type1", "/TrueType"),
        "<< /Type /FontDescriptor /FontName /Body /Flags 32 /FontFile2 7 0 R >>".to_string(),
        synthetic_stream("", "not a program this reader reads"),
    ];
    assert_eq!(two_lines_in(&embedded), [None, some("CD fg")]);
    // With no program in the file, they lie over the standard order, as the format says.
    let unembedded =
        simple_font("/Encoding << /Differences [65 /B] >>").replace("/Type1", "/TrueType");
    assert_eq!(
        two_lines_in(&[unembedded]),
        [some("BBCD fg"), some("CD fg")]
    );
}

/// A Type 3 font's glyphs are as wide as its own matrix makes them, so a mark over the second
/// of two letters reads it.
#[test]
fn a_type3_font_s_glyphs_are_as_wide_as_its_matrix_makes_them() {
    let widths = "60 ".repeat(35);
    let font = format!(
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 100 100] \
         /FontMatrix [0.01 0 0 0.01 0 0] /CharProcs << >> \
         /Encoding << /Type /Encoding /Differences [32 /space 65 /A /B] >> \
         /FirstChar 32 /LastChar 66 /Widths [{widths}] >>"
    );
    // A runs from 72 to 79.2, the space to 86.4, B to 93.6.
    let got = words_under(
        "BT /F1 12 Tf 72 700 Td (A B) Tj ET",
        "/Font << /F1 5 0 R >>",
        std::slice::from_ref(&font),
        &[over(60.0, 80.0, 700.0), over(85.0, 100.0, 700.0)],
    );
    assert_eq!(got, [some("A"), some("B")]);
    let slanted = font.replace("[0.01 0 0 0.01 0 0]", "[0.01 0 0.002 0.01 0 0]");
    let got = words_under(
        "BT /F1 12 Tf 72 700 Td (A B) Tj ET",
        "/Font << /F1 5 0 R >>",
        &[slanted],
        &[over(60.0, 100.0, 700.0)],
    );
    assert_eq!(got, [None]);
}

/// A later reading that cannot state a mark's words says nothing of them: the words read
/// before are kept while the rest of the mark is refreshed, and words read again replace them.
#[tokio::test]
async fn a_rescan_that_reads_no_words_keeps_the_words_read_before() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let book = seed_book(&e, "Middlemarch").await;
    let pdf = |text: &str, encoding: &str, note: &str| {
        synthetic_typeset_pdf(
            &format!("BT /F1 12 Tf 72 700 Td ({text}) Tj ET"),
            "/Font << /F1 5 0 R >>",
            &[simple_font(&format!("/Encoding /{encoding}"))],
            &[format!("{} /Contents ({note})", over(60.0, 300.0, 700.0))],
        )
    };
    let read = || async {
        let rows = s
            .imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        (r.text.clone(), r.text_unavailable, r.origin_note.clone())
    };
    let p = write(
        tmp.path(),
        "a.pdf",
        &pdf("ABCD fg", "WinAnsiEncoding", "first"),
    );
    import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(
        read().await,
        ("ABCD fg".into(), false, Some("first".into()))
    );

    write(
        tmp.path(),
        "a.pdf",
        &pdf("ABCD fg", "FooEncoding", "second"),
    );
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((sum.inserted, sum.updated), (0, 1));
    assert_eq!(
        read().await,
        ("ABCD fg".into(), false, Some("second".into()))
    );
    let again = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!((again.updated, again.unchanged), (0, 1));

    write(
        tmp.path(),
        "a.pdf",
        &pdf("CD fg", "WinAnsiEncoding", "second"),
    );
    let sum = import_pdf_annotations(s, book, None, &p, &Operation::batch())
        .await
        .unwrap();
    assert_eq!(sum.updated, 1);
    assert_eq!(read().await, ("CD fg".into(), false, Some("second".into())));
}

/// A font whose own codes are symbols says nothing by having no encoding, and its
/// `/Differences` say only what they name.
#[test]
fn a_symbol_font_s_own_codes_are_not_taken_for_letters() {
    let symbol = "<< /Type /Font /Subtype /Type1 /BaseFont /Symbol /FirstChar 0 /LastChar 255 \
                  /Widths [600 600] >>";
    assert_eq!(two_lines_in(&[symbol.to_string()]), [None, None]);
    let flagged = [
        simple_font(
            "/FontDescriptor 6 0 R /Encoding << /Differences [67 /C /D 32 /space 102 /f /g] >>",
        ),
        "<< /Type /FontDescriptor /FontName /Body /Flags 4 >>".to_string(),
    ];
    assert_eq!(two_lines_in(&flagged), [None, some("CD fg")]);
}

/// `/Differences` with no base named change the font's own table, which for a font whose
/// program is in the file is the program's and not the standard one.
#[test]
fn differences_are_laid_over_the_font_s_own_program() {
    let mut own = font_with_its_own_table(
        "dup 102 /braceleft put dup 103 /braceright put dup 67 /C put dup 68 /D put \
         dup 32 /space put",
    );
    own[0] = own[0].replace(
        "/FontDescriptor",
        "/Encoding << /Type /Encoding /Differences [65 /A] >> /FontDescriptor",
    );
    // `B` is a code neither the differences nor the program name.
    assert_eq!(two_lines_in(&own), [None, some("CD {}")]);
}

/// A program names its encoding near its start, so one far larger than this reader inflates
/// is still read for it.
#[test]
fn a_large_program_that_names_the_standard_encoding_is_read() {
    let clear = "%!PS-AdobeFont-1.0: Body\n/FontName /Body def\n\
                 /Encoding StandardEncoding def\ncurrentfile eexec\n";
    let program = format!("{clear}{}", "x".repeat(1024 * 1024));
    let objects = [
        simple_font("/FontDescriptor 6 0 R"),
        "<< /Type /FontDescriptor /FontName /Body /Flags 32 /FontFile 7 0 R >>".to_string(),
        synthetic_stream(&format!("/Length1 {}", clear.len()), &program),
    ];
    assert_eq!(two_lines_in(&objects), [some("ABCD fg"), some("CD fg")]);
}

/// Numbers a file may write that once overflowed: a first code at the far end of the
/// integers, and a range in a map to Unicode that counts past `FFFF`. The first is a font
/// with no widths to give; the second is a font whose codes are not read.
#[test]
fn numbers_at_the_edge_of_their_range_are_refused_and_not_added() {
    let far = simple_font("/Encoding /WinAnsiEncoding")
        .replace("/FirstChar 0", "/FirstChar -9223372036854775808");
    assert_eq!(two_lines_in(&[far]), [some("ABCD fg"), some("CD fg")]);

    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /Body /Encoding /Identity-H \
                /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>";
    let descendant = "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Body /DW 600 >>";
    let map = synthetic_stream(
        "",
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
         /CMapName /Body def /CMapType 2 def \
         1 begincodespacerange <0000> <FFFF> endcodespacerange \
         1 beginbfrange <0000> <FFFF> <FFFFFFF0> endbfrange \
         endcmap CMapName currentdict /CMap defineresource pop end end",
    );
    let got = words_under(
        "BT /F1 12 Tf 72 700 Td <00410042> Tj ET",
        "/Font << /F1 5 0 R >>",
        &[font.into(), descendant.into(), map],
        &[over(60.0, 300.0, 700.0)],
    );
    assert_eq!(got, [None]);
}

/// A form restores only what it saved: one that restores more leaves the page's saved states
/// as they were, so what the page draws after it is where the page put it.
#[test]
fn a_form_that_restores_more_than_it_saved_leaves_the_page_s_states() {
    let form = synthetic_stream("/Type /XObject /Subtype /Form /BBox [0 0 1 1]", "Q Q Q");
    let got = words_under(
        "q 1 0 0 1 100 0 cm /Fm1 Do Q BT /F1 12 Tf 72 700 Td (Dorothea) Tj ET",
        "/XObject << /Fm1 5 0 R >> /Font << /F1 6 0 R >>",
        &[form, COURIER.into()],
        &[over(60.0, 140.0, 700.0), over(160.0, 240.0, 700.0)],
    );
    assert_eq!(got, [some("Dorothea"), None]);
}

/// A page may draw more forms than this reader enters. Those past the cap are not drawn, and
/// only a mark that touches where one would have drawn is left without words: the rest of the
/// page reads, and the list of marks is still whole.
#[test]
fn forms_past_the_cap_are_skipped_and_the_page_is_still_read() {
    const DRAWN: usize = 16_384 + 16;
    let form = synthetic_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
         /Resources << /Font << /F1 6 0 R >> >>",
        "BT /F1 12 Tf 10 50 Td (x) Tj ET",
    );
    let content = format!(
        "{}BT /F1 12 Tf 72 700 Td (Dorothea Brooke) Tj ET",
        "/Fm1 Do ".repeat(DRAWN)
    );
    let dir = tempfile::tempdir().unwrap();
    let pdf = write(
        dir.path(),
        "forms.pdf",
        &synthetic_typeset_pdf(
            &content,
            "/XObject << /Fm1 5 0 R >> /Font << /F1 6 0 R >>",
            &[form, COURIER.into()],
            &[over(60.0, 300.0, 700.0), boxed(5.0, 40.0, 95.0, 70.0)],
        ),
    );
    let scan = scan_pdf_annotations(&pdf, &Operation::batch()).unwrap();
    assert!(scan.is_complete());
    let words: Vec<_> = scan.annotations.into_iter().map(|a| a.text).collect();
    assert_eq!(words, [some("Dorothea Brooke"), None]);

    // One draw fewer than the cap and the form's own words are read, every time it drew them.
    let content = "/Fm1 Do ".repeat(40);
    let got = words_under(
        &content,
        "/XObject << /Fm1 5 0 R >>",
        &[
            synthetic_stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
                 /Resources << /Font << /F1 6 0 R >> >>",
                "BT /F1 12 Tf 10 50 Td (x) Tj ET",
            ),
            COURIER.into(),
        ],
        &[boxed(5.0, 40.0, 95.0, 70.0)],
    );
    assert_eq!(got[0].as_ref().map(|t| t.matches('x').count()), Some(40));
}

async fn pdf_book(e: &bookmole::Engine, dir: &Path, title: &str) -> (i64, std::path::PathBuf) {
    let book = seed_book(e, title).await;
    let p = write(
        dir,
        &format!("{title}.pdf"),
        &fixture(&format!("{title} first")),
    );
    e.import_preview_file(book, &p).await.unwrap();
    (book, p)
}

fn outcomes(r: &bookmole::PreviewBookImport) -> Vec<(String, RescanOutcome)> {
    r.places
        .iter()
        .map(|pl| {
            let name = pl.path.file_name().unwrap().to_string_lossy().into_owned();
            (name, pl.outcome)
        })
        .collect()
}

#[tokio::test]
async fn a_library_rescan_reads_only_changed_pdfs_of_copies_not_ended() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let (a, pa) = pdf_book(&e, tmp.path(), "A").await;
    let (b, pb) = pdf_book(&e, tmp.path(), "B").await;
    let (c, pc) = pdf_book(&e, tmp.path(), "C").await;
    let mut ended = s.copies_for_book(c).await.unwrap().remove(0);
    ended.have_now = Some(false);
    e.update_copy(&ended).await.unwrap();

    let r = e.rescan_preview_files().await.unwrap();
    assert_eq!(
        outcomes(&r),
        vec![
            ("A.pdf".into(), RescanOutcome::Unchanged),
            ("B.pdf".into(), RescanOutcome::Unchanged),
        ]
    );
    assert_eq!(r.totals, bookmole::HighlightImportSummary::default());

    // Bytes no parser could read, under the mtime already recorded: a rescan that reads files
    // would report them.
    let recorded = std::fs::metadata(&pb).unwrap().modified().unwrap();
    std::fs::write(&pb, b"not a pdf").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&pb)
        .unwrap()
        .set_modified(recorded)
        .unwrap();
    write(tmp.path(), "A.pdf", &fixture("A second"));
    bump_mtime(&pa, 100);
    write(tmp.path(), "C.pdf", &fixture("C second"));
    bump_mtime(&pc, 100);

    let r = e.rescan_preview_files().await.unwrap();
    assert_eq!(
        outcomes(&r),
        vec![
            ("A.pdf".into(), RescanOutcome::Reimported),
            ("B.pdf".into(), RescanOutcome::Unchanged),
        ]
    );
    assert_eq!(counts(&r.totals), (0, 1, 6, 0));
    assert!(r.totals.diagnostics.is_empty(), "{:?}", r.totals);
    assert_eq!(counts(&r.places[1].summary), (0, 0, 0, 0));
    let note_of = |book: i64| async move {
        s.imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|h| h.origin_note)
            .collect::<Vec<_>>()
    };
    assert!(note_of(a).await.contains(&"A second".to_string()));
    assert_eq!(
        s.imported_highlights(b, HighlightOrigin::Preview)
            .await
            .unwrap()
            .len(),
        7
    );
    assert!(
        note_of(c).await.contains(&"C first".to_string()),
        "an ended copy's file is not read"
    );

    let r = e.rescan_preview_files().await.unwrap();
    assert!(
        r.places
            .iter()
            .all(|pl| pl.outcome == RescanOutcome::Unchanged)
    );
    assert_eq!(r.totals, bookmole::HighlightImportSummary::default());

    std::fs::remove_file(&pa).unwrap();
    let r = e.rescan_preview_files().await.unwrap();
    assert_eq!(
        outcomes(&r),
        vec![
            ("A.pdf".into(), RescanOutcome::Missing),
            ("B.pdf".into(), RescanOutcome::Unchanged),
        ]
    );
    let place = &s.copies_for_book(a).await.unwrap()[0].places[0];
    assert!(place.missing_since.is_some());
}

#[tokio::test]
async fn two_library_rescans_at_once_read_a_changed_pdf_once() {
    let (tmp, e) = engine().await;
    let (_, pa) = pdf_book(&e, tmp.path(), "A").await;
    pdf_book(&e, tmp.path(), "B").await;
    write(tmp.path(), "A.pdf", &fixture("A second"));
    bump_mtime(&pa, 100);

    let (one, two) = tokio::join!(e.rescan_preview_files(), e.rescan_preview_files());
    let reimported = [one.unwrap(), two.unwrap()]
        .iter()
        .flat_map(|r| r.places.iter())
        .filter(|pl| pl.outcome == RescanOutcome::Reimported)
        .count();
    assert_eq!(reimported, 1);
}

#[tokio::test]
async fn a_place_that_cannot_be_read_is_a_diagnostic_and_the_rest_are_scanned() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let (_, pa) = pdf_book(&e, tmp.path(), "A").await;
    let (b, _) = pdf_book(&e, tmp.path(), "B").await;
    write(tmp.path(), "a-file", b"words");
    let through_a_file = tmp.path().join("a-file").join("C.pdf");
    let copy = s.copies_for_book(b).await.unwrap()[0].id;
    s.attach_place(
        copy,
        &NewPlace::new(PlaceKind::Path, through_a_file.display().to_string()),
    )
    .await
    .unwrap();
    write(tmp.path(), "A.pdf", &fixture("A second"));
    bump_mtime(&pa, 100);

    let r = e.rescan_preview_files().await.unwrap();
    assert_eq!(
        outcomes(&r),
        vec![
            ("A.pdf".into(), RescanOutcome::Reimported),
            ("B.pdf".into(), RescanOutcome::Unchanged),
        ]
    );
    assert!(
        matches!(
            &r.totals.diagnostics[..],
            [d] if matches!(&d.kind, DiagnosticKind::PdfUnreadable { path, .. } if *path == through_a_file)
        ),
        "{:?}",
        r.totals.diagnostics
    );
}

#[tokio::test]
async fn a_library_rescan_skips_a_book_in_recently_deleted() {
    let (tmp, e) = engine().await;
    let s = e.storage();
    let (a, pa) = pdf_book(&e, tmp.path(), "A").await;
    pdf_book(&e, tmp.path(), "B").await;
    write(tmp.path(), "A.pdf", &fixture("A second"));
    bump_mtime(&pa, 100);
    e.remove_book(a).await.unwrap();

    let r = e.rescan_preview_files().await.unwrap();
    assert_eq!(
        outcomes(&r),
        vec![("B.pdf".into(), RescanOutcome::Unchanged)]
    );
    let notes: Vec<String> = s
        .imported_highlights(a, HighlightOrigin::Preview)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|h| h.origin_note)
        .collect();
    assert!(notes.contains(&"A first".to_string()), "{notes:?}");
    assert!(!notes.contains(&"A second".to_string()), "{notes:?}");
}
