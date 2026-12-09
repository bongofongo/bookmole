//! A measurement over the PDFs dropped into `tests/fixtures/pdf/real/` (gitignored): what each
//! says it is, read offline, and how its annotations read. It prints, per file, the identifiers
//! it names and where, whether it states a title, how many annotations were read and how many
//! of those have no text, and each annotation as it was read. Asserts only that nothing panics.

mod common;

use std::path::Path;

#[test]
fn real_pdfs_say_what_they_are() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/real");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
        .collect();
    files.sort();
    if files.is_empty() {
        common::skipped(
            &format!("real_pdfs_say_what_they_are: no .pdf in {}", dir.display()),
            "drop a PDF there to measure it",
        );
        return;
    }
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match bookmole::pdf::pdf_evidence(&path) {
            Ok(ev) => {
                let ids: Vec<String> = ev
                    .identifiers
                    .iter()
                    .map(|f| format!("{}:{} ({})", f.scheme, f.value, f.found_in.as_str()))
                    .collect();
                println!(
                    "{name}: identifiers [{}]; title evidence: {}",
                    ids.join(", "),
                    if ev.titles.is_empty() { "none" } else { "yes" }
                );
            }
            Err(d) => println!("{name}: no evidence ({d})"),
        }
        match bookmole::preview::scan_pdf_annotations(&path) {
            Ok(scan) => {
                let rows = bookmole::preview::highlights_of(&scan, None);
                let unavailable = rows.iter().filter(|h| h.text_unavailable).count();
                println!(
                    "{name}: {} annotations read, {unavailable} with no extractable text",
                    rows.len()
                );
                for h in &rows {
                    println!(
                        "  p{} ({}) {}: {}{}",
                        h.page.unwrap_or(0),
                        h.page_label.as_deref().unwrap_or("-"),
                        h.mark.map_or("-", |m| m.as_str()),
                        h.text,
                        h.origin_note
                            .as_deref()
                            .map(|n| format!(" [{n}]"))
                            .unwrap_or_default()
                    );
                }
            }
            Err(d) => println!("{name}: annotations not read ({d})"),
        }
    }
}
