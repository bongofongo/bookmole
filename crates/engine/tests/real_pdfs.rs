//! A measurement over the PDFs dropped into `tests/fixtures/pdf/real/` (gitignored): what each
//! says it is, read offline, and how its annotations read. It prints, per file, the identifiers
//! it names and where, whether it states a title, how many annotations were read and how many
//! of those have no text, and each annotation as it was read. Asserts only that nothing panics.

mod common;

use std::path::Path;

use bookmole::pdf_helper::Operation;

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
        match bookmole::pdf::pdf_evidence(&path, &Operation::batch()) {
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
        match bookmole::preview::scan_pdf_annotations(&path, &Operation::batch()) {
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

/// One word as `pdftotext -bbox` reports it, in PDF points from the page's bottom left.
struct Word {
    x0: f64,
    x1: f64,
    mid_y: f64,
    text: String,
}

fn attr(tag: &str, name: &str) -> Option<f64> {
    let from = tag.find(&format!("{name}=\""))? + name.len() + 2;
    tag[from..].split('"').next()?.parse().ok()
}

fn unescaped(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// The words poppler reads on one page; `None` where it could not be run or read.
fn poppler_words(path: &Path, page: u32) -> Option<Vec<Word>> {
    let out = std::process::Command::new("pdftotext")
        .args(["-bbox", "-f", &page.to_string(), "-l", &page.to_string()])
        .arg(path)
        .arg("-")
        .output()
        .ok()?;
    let xml = String::from_utf8_lossy(&out.stdout).into_owned();
    let height = attr(&xml[xml.find("<page ")?..], "height")?;
    let mut words = Vec::new();
    for part in xml.split("<word ").skip(1) {
        let (tag, rest) = part.split_once('>')?;
        let text = rest.split("</word>").next()?;
        let (y0, y1) = (attr(tag, "yMin")?, attr(tag, "yMax")?);
        words.push(Word {
            x0: attr(tag, "xMin")?,
            x1: attr(tag, "xMax")?,
            mid_y: height - f64::midpoint(y0, y1),
            text: unescaped(text),
        });
    }
    Some(words)
}

/// Letters joined in print are compared written apart, as both readers may write them.
fn plain(text: &str) -> String {
    text.replace('\u{FB00}', "ff")
        .replace('\u{FB01}', "fi")
        .replace('\u{FB02}', "fl")
        .replace('\u{FB03}', "ffi")
        .replace('\u{FB04}', "ffl")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// How far past a side of a quad a word may reach and still be wholly the mark's, in points.
const EDGE_TOLERANCE: f64 = 1.0;

/// A second reading of the same marks, by poppler: for every highlight, underline and
/// strike-out in the PDFs dropped into `tests/fixtures/pdf/real/`, whether the words this
/// engine reads under its quads are the words `pdftotext -bbox` places there. The two are
/// compared both ways. Every word poppler places inside a quad, to within
/// [`EDGE_TOLERANCE`] of its sides, must be among the engine's words, quad after quad in
/// order, so a reading that stops short disagrees. And the engine's words must be found
/// within all the words poppler has touching the quads: poppler's words are whole, so a word
/// a quad's side cuts may be read in part or left out, and nothing else may be added.
/// Prints the counts, those of marks of three quads or more apart, and each difference;
/// asserts nothing, since neither reader is the truth (poppler drops symbols this engine
/// keeps). Needs poppler-utils:
/// `cargo test -p bookmole --test real_pdfs -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement against poppler and PDFs that are not in the repository"]
fn real_pdfs_read_as_poppler_reads_them() {
    let name = "real_pdfs_read_as_poppler_reads_them";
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
            &format!("{name}: no .pdf in {}", dir.display()),
            "drop an annotated PDF there to measure it",
        );
        return;
    }
    if std::process::Command::new("pdftotext")
        .arg("-v")
        .output()
        .is_err()
    {
        common::skipped(
            &format!("{name}: pdftotext is not installed"),
            "install poppler-utils",
        );
        return;
    }
    let (mut marks, mut agree, mut long_marks, mut long_agree, mut short) = (0, 0, 0, 0, 0);
    for path in files {
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let Ok(scan) = bookmole::preview::scan_pdf_annotations(&path, &Operation::batch()) else {
            println!("{file}: annotations not read");
            continue;
        };
        let mut pages: std::collections::HashMap<u32, Option<Vec<Word>>> =
            std::collections::HashMap::new();
        for a in scan.annotations.iter().filter(|a| !a.quads.is_empty()) {
            let Some(words) = pages
                .entry(a.page)
                .or_insert_with(|| poppler_words(&path, a.page))
            else {
                println!("{file} p{}: poppler read no words", a.page);
                continue;
            };
            let mut theirs = String::new();
            // The words wholly inside each quad, which the engine must have read.
            let mut inside: Vec<String> = Vec::new();
            for q in &a.quads {
                let xs = [q[0], q[2], q[4], q[6]];
                let ys = [q[1], q[3], q[5], q[7]];
                let (x0, x1) = (
                    xs.iter().copied().fold(f64::INFINITY, f64::min),
                    xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                );
                let (y0, y1) = (
                    ys.iter().copied().fold(f64::INFINITY, f64::min),
                    ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                );
                let mut whole = String::new();
                for w in words
                    .iter()
                    .filter(|w| w.x1 > x0 && w.x0 < x1 && (y0..=y1).contains(&w.mid_y))
                {
                    theirs.push_str(&w.text);
                    theirs.push(' ');
                    if w.x0 >= x0 - EDGE_TOLERANCE && w.x1 <= x1 + EDGE_TOLERANCE {
                        whole.push_str(&w.text);
                        whole.push(' ');
                    }
                }
                inside.push(plain(&whole));
            }
            let (ours, theirs) = (plain(a.text.as_deref().unwrap_or("")), plain(&theirs));
            let mut from = 0;
            let all_read = inside.iter().all(|whole| {
                ours[from..].find(whole.as_str()).is_some_and(|at| {
                    from += at + whole.len();
                    true
                })
            });
            let nothing_added = theirs.contains(&ours);
            let long = a.quads.len() >= 3;
            marks += 1;
            long_marks += usize::from(long);
            if !ours.is_empty() && all_read && nothing_added {
                agree += 1;
                long_agree += usize::from(long);
            } else {
                short += usize::from(!all_read && nothing_added && !ours.is_empty());
                println!(
                    "{file} p{} ({} quads{}):\n   here   : {ours}\n   poppler: {theirs}",
                    a.page,
                    a.quads.len(),
                    if all_read {
                        ""
                    } else {
                        ", words inside a quad not read"
                    }
                );
            }
        }
    }
    println!(
        "{agree} of {marks} marks read as poppler reads them, both ways, to {EDGE_TOLERANCE} pt \
         at a quad's sides; {long_agree} of the {long_marks} marks of three quads or more; \
         {short} differ only by words inside a quad that were not read"
    );
}
