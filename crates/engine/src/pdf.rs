//! What a PDF says about itself: a page count and sometimes a title, and the identifiers and
//! titles it carries in its metadata and on its first pages.
//! Zero is never a page count: an unknown length is absent.

use std::collections::HashMap;
use std::path::Path;

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::diagnostic::{Diagnostic, ErrorClass};
use crate::error::{EngineError, Result};
use crate::identifiers;
use crate::identify::{FoundIdentifier, FoundIn};
use crate::preview::{self, Budget, Mat, Widths, deref, head, operand, pdf_text, string_of};
use crate::xmlscan;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PdfInfo {
    /// Page count; never `Some(0)`, since zero means unknown.
    pub page_count: Option<i64>,
    /// The document's own title; never `Some("")`.
    pub title: Option<String>,
}

/// Reads a PDF's metadata. `Err` means unparseable; `Ok` with nothing set means it parsed and
/// would not say (encrypted included). Only xref, catalog and `/Info` are read, not page contents.
#[tracing::instrument(fields(path = %path.display()))]
pub fn pdf_info(path: &Path) -> Result<PdfInfo> {
    let meta = lopdf::Document::load_metadata(path)
        .map_err(|e| EngineError::Pdf(format!("{}: {e}", path.display())))?;

    // lopdf reports 0 for every way of not knowing, so 0 is absence, not an empty document.
    let page_count = (meta.page_count > 0).then_some(i64::from(meta.page_count));
    let title = meta.title.as_deref().and_then(title_or_none);

    tracing::debug!(page_count, has_title = title.is_some(), "read pdf metadata");
    Ok(PdfInfo { page_count, title })
}

/// Extensions that show up in `/Info /Title` when a producer echoed a source filename.
/// Deliberately narrow: a broader filename heuristic would discard real titles like *Sync*.
const AUTHORING_EXTENSIONS: [&str; 10] = [
    ".doc", ".docx", ".rtf", ".odt", ".pages", ".tex", ".indd", ".qxd", ".pdf", ".ps",
];

fn title_or_none(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if AUTHORING_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
        tracing::debug!("pdf title looks like a source filename; falling back");
        return None;
    }
    Some(t.to_string())
}

/// Largest XMP packet read, in bytes.
const MAX_XMP_BYTES: usize = 1024 * 1024;
/// Most values of one XMP property read.
const MAX_XMP_VALUES: usize = 64;
/// Longest `/Info` string read, in bytes.
const MAX_INFO_BYTES: usize = 4 * 1024;
/// Pages whose text may name the file's own DOI or arXiv id: the first only, since a paper's
/// later pages cite other works by theirs.
const IDENTITY_PAGES: usize = 1;
/// Pages searched for a copyright page's ISBN, in a file long enough to be a book.
const ISBN_PAGES: usize = 6;
/// Fewest pages a file has for an ISBN in its text to count: a paper's reference list can carry
/// the ISBNs of the books it cites.
const MIN_BOOK_PAGES: usize = 48;
/// Most distinct ISBNs a copyright page states (hardback, paperback, e-book); more is a list of
/// other books.
const MAX_TEXT_ISBNS: usize = 4;
/// Most text kept from one page, in bytes.
const MAX_PAGE_TEXT_BYTES: usize = 64 * 1024;
/// Most lines kept from one page.
const MAX_PAGE_LINES: usize = 4_000;
/// Most content operations of one page walked.
const MAX_PAGE_OPERATIONS: usize = 400_000;
/// Most strings and spacings of one `TJ` array read.
const MAX_RUN_PARTS: usize = 10_000;
/// Longest title read from a first page's largest text, in bytes.
const MAX_HEADING_BYTES: usize = 512;
/// Most lines one heading spans.
const MAX_HEADING_LINES: usize = 4;
/// How much larger than the page's usual text a heading is.
const HEADING_SCALE: f64 = 1.15;

/// What a PDF says about what it is, read offline from its metadata and first pages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PdfEvidence {
    /// Strongest source first; an identifier found twice is listed once, where it was found first.
    pub identifiers: Vec<FoundIdentifier>,
    /// The titles the file states, strongest first: XMP, `/Info`, the first page's largest text.
    pub titles: Vec<String>,
}

impl PdfEvidence {
    fn identifier(&mut self, scheme: &'static str, value: String, found_in: FoundIn) {
        if !self
            .identifiers
            .iter()
            .any(|f| f.scheme == scheme && f.value == value)
        {
            self.identifiers.push(FoundIdentifier {
                scheme,
                value,
                found_in,
            });
        }
    }

    fn title(&mut self, raw: &str) {
        if let Some(t) = title_or_none(raw)
            && !self.titles.contains(&t)
        {
            self.titles.push(t);
        }
    }
}

/// Reads what a PDF says about what it is. `Err` is the same [`Diagnostic`] an annotation scan
/// gives (not a PDF, truncated, encrypted, too large), never a panic. Text that cannot be read
/// (a font with no map to Unicode, a page over a cap) is no evidence, not an error.
pub fn pdf_evidence(path: &Path) -> std::result::Result<PdfEvidence, Diagnostic> {
    let doc = preview::load_untrusted(path)?;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| evidence_of(&doc))).map_err(|_| {
        Diagnostic::pdf_unreadable(path.to_path_buf(), ErrorClass::Parse, "malformed PDF")
    })
}

fn evidence_of(doc: &Document) -> PdfEvidence {
    let mut ev = PdfEvidence::default();
    xmp_evidence(doc, &mut ev);
    info_evidence(doc, &mut ev);
    text_evidence(doc, &mut ev);
    tracing::debug!(
        identifiers = ev.identifiers.len(),
        titles = ev.titles.len(),
        "read what a pdf says it is"
    );
    ev
}

fn xmp_of(doc: &Document) -> Option<String> {
    let catalog = doc.catalog().ok()?;
    let stream = deref(doc, catalog.get(b"Metadata").ok()?)?
        .as_stream()
        .ok()?;
    let bytes = stream.decompressed_content_with_limit(MAX_XMP_BYTES).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Each `rdf:li` of a property, or its text where it has none.
fn xmp_values(e: &xmlscan::Element<'_>) -> Vec<String> {
    let items = e
        .inner
        .map(|inner| xmlscan::elements(inner, "rdf:li", MAX_XMP_VALUES))
        .unwrap_or_default();
    if items.is_empty() {
        vec![e.text()]
    } else {
        items.iter().map(xmlscan::Element::text).collect()
    }
}

/// XMP properties that hold the document's DOI and nothing else.
const XMP_DOI: [&str; 3] = ["prism:doi", "pdfx:doi", "crossmark:DOI"];

fn xmp_evidence(doc: &Document, ev: &mut PdfEvidence) {
    let Some(xmp) = xmp_of(doc) else {
        return;
    };
    let descriptions = xmlscan::elements(&xmp, "rdf:Description", MAX_XMP_VALUES);
    for name in XMP_DOI {
        let written = xmlscan::elements(&xmp, name, MAX_XMP_VALUES)
            .iter()
            .flat_map(xmp_values)
            .chain(descriptions.iter().filter_map(|d| d.attr(name)))
            .collect::<Vec<_>>();
        for value in written {
            if let Some(doi) = identifiers::normalise_doi(&value) {
                ev.identifier("doi", doi, FoundIn::Xmp);
            }
        }
    }
    for e in xmlscan::elements(&xmp, "dc:identifier", MAX_XMP_VALUES) {
        for value in xmp_values(&e) {
            if let Some((scheme, value)) = crate::identify::labelled(&value) {
                ev.identifier(scheme, value, FoundIn::Xmp);
            }
        }
    }
    let titles: Vec<String> = xmlscan::elements(&xmp, "dc:title", MAX_XMP_VALUES)
        .iter()
        .flat_map(xmp_values)
        .collect();
    for t in titles {
        ev.title(&t);
    }
}

fn info_of(doc: &Document) -> Option<&Dictionary> {
    deref(doc, doc.trailer.get(b"Info").ok()?)?.as_dict().ok()
}

fn info_text(doc: &Document, info: &Dictionary, key: &[u8]) -> Option<String> {
    info.get(key)
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(string_of)
        .map(|b| pdf_text(head(b, MAX_INFO_BYTES)))
}

fn info_evidence(doc: &Document, ev: &mut PdfEvidence) {
    let Some(info) = info_of(doc) else {
        return;
    };
    if let Some(title) = info_text(doc, info, b"Title") {
        ev.title(&title);
    }
    for key in [b"doi".as_slice(), b"DOI"] {
        if let Some(doi) = info_text(doc, info, key).and_then(|t| identifiers::normalise_doi(&t)) {
            ev.identifier("doi", doi, FoundIn::Info);
        }
    }
    // A subject or keywords line may name the document's DOI or arXiv id among other words; one
    // of each is taken, and none where it names several.
    for key in [b"Subject".as_slice(), b"Keywords"] {
        let Some(text) = info_text(doc, info, key) else {
            continue;
        };
        if let [doi] =
            crate::identify::distinct(crate::identify::dois_labelled_in(&text)).as_slice()
        {
            ev.identifier("doi", doi.clone(), FoundIn::Info);
        }
        if let [id] =
            crate::identify::distinct(crate::identify::arxiv_labelled_in(&text)).as_slice()
        {
            ev.identifier("arxiv", id.clone(), FoundIn::Info);
        }
    }
}

/// The first page names the document's own DOI or arXiv id; later pages are where it cites other
/// works. A first page naming more than one distinct DOI names none it can be told by.
fn text_evidence(doc: &Document, ev: &mut PdfEvidence) {
    let pages = doc.get_pages();
    let isbn_pages = if pages.len() >= MIN_BOOK_PAGES {
        ISBN_PAGES
    } else {
        0
    };
    let mut budget = Budget::new();
    let mut fonts = TextFonts::default();
    let mut isbns: Vec<String> = Vec::new();
    for (i, page_id) in pages
        .values()
        .take(IDENTITY_PAGES.max(isbn_pages))
        .enumerate()
    {
        let lines = page_lines(doc, *page_id, &mut fonts, &mut budget);
        if i < IDENTITY_PAGES {
            let stamps = crate::identify::distinct(
                lines
                    .iter()
                    .flat_map(|l| crate::identify::arxiv_stamps_in(&l.text)),
            );
            if let [id] = stamps.as_slice() {
                ev.identifier("arxiv", id.clone(), FoundIn::ArxivStamp);
            }
            let dois = crate::identify::distinct(
                lines
                    .iter()
                    .flat_map(|l| crate::identify::dois_labelled_in(&l.text)),
            );
            if let [doi] = dois.as_slice() {
                ev.identifier("doi", doi.clone(), FoundIn::FirstPage);
            }
            if i == 0
                && let Some(heading) = heading_of(&lines)
            {
                ev.title(&heading);
            }
        }
        if i < isbn_pages {
            isbns.extend(
                lines
                    .iter()
                    .flat_map(|l| crate::identify::isbns_labelled_in(&l.text)),
            );
        }
    }
    let isbns = crate::identify::distinct(isbns);
    if isbns.len() <= MAX_TEXT_ISBNS {
        for isbn in isbns {
            ev.identifier("isbn", isbn, FoundIn::CopyrightPage);
        }
    }
}

/// One line of a page's text as drawn: runs that continue each other along one baseline.
#[derive(Debug, Clone)]
struct TextLine {
    text: String,
    /// The largest text height on the line, in points.
    height: f64,
    upright: bool,
}

/// The first page's largest upright text, where it is larger than the page's usual text.
fn heading_of(lines: &[TextLine]) -> Option<String> {
    let lettered: Vec<&TextLine> = lines
        .iter()
        .filter(|l| l.upright && l.text.chars().filter(|c| c.is_alphabetic()).count() >= 2)
        .collect();
    let largest = lettered.iter().map(|l| l.height).fold(0.0_f64, f64::max);
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for l in &lettered {
        *counts.entry((l.height * 2.0).round() as i64).or_default() += l.text.len();
    }
    let usual = counts
        .iter()
        .max_by_key(|(h, n)| (**n, -**h))
        .map(|(h, _)| *h as f64 / 2.0)?;
    if largest < usual * HEADING_SCALE {
        return None;
    }
    let mut heading = String::new();
    for l in lettered
        .iter()
        .filter(|l| l.height >= largest - 0.5)
        .take(MAX_HEADING_LINES)
    {
        if heading.len() + l.text.len() + 1 > MAX_HEADING_BYTES {
            break;
        }
        if !heading.is_empty() {
            heading.push(' ');
        }
        heading.push_str(&l.text);
    }
    (!heading.is_empty()).then_some(heading)
}

struct TextFont<'a> {
    encoding: Option<lopdf::Encoding<'a>>,
    widths: Option<Widths>,
}

/// Fonts read once per file, keyed by the font dictionary's address.
#[derive(Default)]
struct TextFonts<'a> {
    fonts: Vec<TextFont<'a>>,
    by_dict: HashMap<usize, usize>,
}

impl<'a> TextFonts<'a> {
    fn index(&mut self, doc: &'a Document, dict: &'a Dictionary, budget: &mut Budget) -> usize {
        let key = dict as *const Dictionary as usize;
        if let Some(&i) = self.by_dict.get(&key) {
            return i;
        }
        let composite = dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| deref(doc, o))
            .and_then(|o| o.as_name().ok())
            == Some(b"Type0");
        // A composite font's codes are glyph numbers: only its map to Unicode says what they are,
        // and lopdf would otherwise read them as one-byte text.
        let mapped = !composite
            || dict
                .get(b"ToUnicode")
                .ok()
                .and_then(|o| deref(doc, o))
                .is_some_and(|o| o.as_stream().is_ok());
        let encoding = if mapped {
            preview::probed_encoding(doc, dict, budget).ok().flatten()
        } else {
            None
        };
        let widths = if composite {
            None
        } else {
            preview::font_widths(doc, dict)
        };
        self.fonts.push(TextFont { encoding, widths });
        self.by_dict.insert(key, self.fonts.len() - 1);
        self.fonts.len() - 1
    }
}

/// Lines being put together from a page's runs.
#[derive(Default)]
struct Lines {
    done: Vec<TextLine>,
    open: Option<OpenLine>,
    bytes: usize,
    full: bool,
}

struct OpenLine {
    line: TextLine,
    /// Where the last run ended, in page space.
    end: (f64, f64),
}

impl Lines {
    /// Adds a run drawn at `origin`, along the unit direction `dir`, ending at `end`.
    fn run(&mut self, text: &str, origin: (f64, f64), end: (f64, f64), dir: (f64, f64), h: f64) {
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if text.trim().is_empty() || self.full {
            return;
        }
        let upright = dir.0 > 0.99 && dir.1.abs() < 0.01;
        if let Some(open) = &mut self.open {
            let (dx, dy) = (origin.0 - open.end.0, origin.1 - open.end.1);
            let along = dir.0 * dx + dir.1 * dy;
            let across = (dir.0 * dy - dir.1 * dx).abs();
            let size = h.max(open.line.height).max(1.0);
            if open.line.upright == upright
                && across <= 0.5 * size
                && (-0.5 * size..=3.0 * size).contains(&along)
            {
                if along > 0.2 * size && !open.line.text.ends_with(' ') && !text.starts_with(' ') {
                    open.line.text.push(' ');
                }
                open.line.text.push_str(&text);
                open.line.height = open.line.height.max(h);
                open.end = end;
                self.bytes += text.len();
                self.cap();
                return;
            }
        }
        self.close();
        self.bytes += text.len();
        self.open = Some(OpenLine {
            line: TextLine {
                text,
                height: h,
                upright,
            },
            end,
        });
        self.cap();
    }

    fn cap(&mut self) {
        if self.bytes > MAX_PAGE_TEXT_BYTES || self.done.len() >= MAX_PAGE_LINES {
            self.full = true;
        }
    }

    fn close(&mut self) {
        if let Some(mut open) = self.open.take() {
            open.line.text = open
                .line
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !open.line.text.is_empty() {
                self.done.push(open.line);
            }
        }
    }

    fn finish(mut self) -> Vec<TextLine> {
        self.close();
        self.done
    }
}

/// A string's text and its advance in text space, at `size`; `None` when its font cannot say
/// what it reads.
fn decode_run(font: Option<&TextFont<'_>>, bytes: &[u8], size: f64) -> Option<(String, f64)> {
    let font = font?;
    let text = Document::decode_text(font.encoding.as_ref()?, bytes).ok()?;
    let chars = text.chars().count();
    let em = match &font.widths {
        Some(w) if chars == bytes.len() => bytes.iter().map(|c| w.of(*c)).sum::<f64>() / 1000.0,
        // Unknown widths: half an em a character, enough to tell a gap from a continuation.
        _ => 0.5 * chars as f64,
    };
    Some((text, em * size))
}

/// Puts a run of `adv` points of text space at the text matrix, and moves the matrix past it.
fn show(lines: &mut Lines, tm: &mut Mat, ctm: Mat, size: f64, text: &str, adv: f64) {
    let render = tm.then(ctm);
    let origin = render.apply(0.0, 0.0);
    let end = render.apply(adv, 0.0);
    let (a, b) = (render.0[0], render.0[1]);
    let norm = (a * a + b * b).sqrt();
    let dir = if norm > 0.0 && norm.is_finite() {
        (a / norm, b / norm)
    } else {
        (1.0, 0.0)
    };
    let h = size.abs() * (render.0[2].powi(2) + render.0[3].powi(2)).sqrt();
    if origin.0.is_finite()
        && origin.1.is_finite()
        && end.0.is_finite()
        && end.1.is_finite()
        && h.is_finite()
    {
        lines.run(text, origin, end, dir, h);
    }
    *tm = Mat::translate(adv, 0.0).then(*tm);
}

/// A page's text as lines, in the order drawn. Text in a font that does not say what it reads
/// is left out; a page past a cap stops where it reached it.
#[expect(clippy::too_many_lines)]
fn page_lines<'a>(
    doc: &'a Document,
    page_id: ObjectId,
    fonts: &mut TextFonts<'a>,
    budget: &mut Budget,
) -> Vec<TextLine> {
    let limit = preview::MAX_PAGE_CONTENT_BYTES.min(budget.content_bytes);
    let Ok(bytes) = doc.get_page_content_with_limit(page_id, limit) else {
        budget.content_bytes -= limit;
        return Vec::new();
    };
    budget.content_bytes -= bytes.len().min(budget.content_bytes);
    let Ok(content) = Content::decode(&bytes) else {
        return Vec::new();
    };
    drop(bytes);
    let names: HashMap<Vec<u8>, &Dictionary> = doc
        .get_page_fonts(page_id)
        .map(|f| f.into_iter().collect())
        .unwrap_or_default();

    let mut lines = Lines::default();
    let mut ctm = Mat::ID;
    let mut stack: Vec<Mat> = Vec::new();
    let (mut tm, mut tlm) = (Mat::ID, Mat::ID);
    let (mut font, mut size, mut leading): (Option<usize>, f64, f64) = (None, 0.0, 0.0);

    for op in content.operations.iter().take(MAX_PAGE_OPERATIONS) {
        let a = &op.operands;
        match op.operator.as_str() {
            "q" => {
                if stack.len() < preview::MAX_GSTATE_DEPTH {
                    stack.push(ctm);
                }
            }
            "Q" => ctm = stack.pop().unwrap_or(ctm),
            "cm" if a.len() == 6 => {
                ctm = Mat([
                    operand(a, 0),
                    operand(a, 1),
                    operand(a, 2),
                    operand(a, 3),
                    operand(a, 4),
                    operand(a, 5),
                ])
                .then(ctm)
            }
            "BT" => {
                tm = Mat::ID;
                tlm = Mat::ID;
            }
            "Tf" if a.len() == 2 => {
                font = a[0]
                    .as_name()
                    .ok()
                    .and_then(|n| names.get(n))
                    .map(|d| fonts.index(doc, d, budget));
                size = operand(a, 1);
            }
            "TL" => leading = operand(a, 0),
            "Td" | "TD" if a.len() == 2 => {
                if op.operator == "TD" {
                    leading = -operand(a, 1);
                }
                tlm = Mat::translate(operand(a, 0), operand(a, 1)).then(tlm);
                tm = tlm;
            }
            "Tm" if a.len() == 6 => {
                tlm = Mat([
                    operand(a, 0),
                    operand(a, 1),
                    operand(a, 2),
                    operand(a, 3),
                    operand(a, 4),
                    operand(a, 5),
                ]);
                tm = tlm;
            }
            "T*" => {
                tlm = Mat::translate(0.0, -leading).then(tlm);
                tm = tlm;
            }
            "Tj" | "'" | "\"" => {
                if op.operator != "Tj" {
                    tlm = Mat::translate(0.0, -leading).then(tlm);
                    tm = tlm;
                }
                let string = if op.operator == "Tj" {
                    a.first()
                } else {
                    a.last()
                };
                if let Some(Object::String(b, _)) = string
                    && let Some((text, adv)) = decode_run(font.map(|i| &fonts.fonts[i]), b, size)
                {
                    show(&mut lines, &mut tm, ctm, size, &text, adv);
                }
            }
            "TJ" => {
                let Some(Object::Array(items)) = a.first() else {
                    continue;
                };
                // One run: kerning inside it is not a gap, and a wide negative adjustment is a space.
                let mut text = String::new();
                let mut adv = 0.0;
                let mut readable = true;
                for item in items.iter().take(MAX_RUN_PARTS) {
                    match item {
                        Object::String(b, _) => {
                            match decode_run(font.map(|i| &fonts.fonts[i]), b, size) {
                                Some((t, w)) => {
                                    text.push_str(&t);
                                    adv += w;
                                }
                                None => readable = false,
                            }
                        }
                        Object::Integer(_) | Object::Real(_) => {
                            let n = operand(std::slice::from_ref(item), 0);
                            if n <= -200.0 && !text.ends_with(' ') {
                                text.push(' ');
                            }
                            adv -= n / 1000.0 * size;
                        }
                        _ => {}
                    }
                    if text.len() > MAX_PAGE_TEXT_BYTES {
                        break;
                    }
                }
                if readable {
                    show(&mut lines, &mut tm, ctm, size, &text, adv);
                } else {
                    tm = Mat::translate(adv, 0.0).then(tm);
                }
            }
            _ => {}
        }
        if lines.full {
            break;
        }
    }
    lines.finish()
}

/// One run of text on a synthetic page: at `(x, y)`, `size` points, in `font`.
#[cfg(any(test, feature = "internals"))]
#[derive(Debug, Clone)]
pub struct SyntheticText {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub font: SyntheticFont,
    pub text: String,
}

#[cfg(any(test, feature = "internals"))]
impl SyntheticText {
    /// Courier at `size` points.
    pub fn at(x: f64, y: f64, size: f64, text: &str) -> Self {
        SyntheticText {
            x,
            y,
            size,
            font: SyntheticFont::Courier,
            text: text.into(),
        }
    }
}

#[cfg(any(test, feature = "internals"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticFont {
    /// Measurable: every character 600 units wide.
    Courier,
    /// A standard font with no widths given.
    Helvetica,
    /// A composite font with no map to Unicode: its text cannot be read.
    Type0,
}

/// What a synthetic PDF holds besides its pages' count.
#[cfg(any(test, feature = "internals"))]
#[derive(Debug, Clone, Default)]
pub struct SyntheticPdf {
    /// At least as many pages as `text` has entries.
    pub pages: usize,
    /// Each page's runs, from the first page.
    pub text: Vec<Vec<SyntheticText>>,
    /// `/Info` entries, as key and raw string bytes.
    pub info: Vec<(String, Vec<u8>)>,
    /// The XMP packet the catalog's `/Metadata` holds.
    pub xmp: Option<String>,
}

/// Builds a classic (PDF 1.4, uncompressed xref) document so no test commits a binary fixture.
/// Assembled by hand so the fixture owes nothing to `lopdf`.
#[cfg(any(test, feature = "internals"))]
pub fn synthetic_pdf(pages: usize, title: Option<&[u8]>) -> Vec<u8> {
    SyntheticPdf {
        pages,
        info: title
            .map(|t| vec![("Title".to_string(), t.to_vec())])
            .unwrap_or_default(),
        ..Default::default()
    }
    .build()
}

#[cfg(any(test, feature = "internals"))]
impl SyntheticPdf {
    #[expect(clippy::too_many_lines)]
    pub fn build(&self) -> Vec<u8> {
        let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
        let mut offsets: Vec<usize> = Vec::new();
        let push = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| -> usize {
            offsets.push(out.len());
            let n = offsets.len();
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
            n
        };
        let pages = self.pages.max(self.text.len());
        // Objects in number order: catalog, page tree, three fonts, the XMP, then each page and its
        // content, then `/Info`.
        let fonts = 3;
        let xmp_at = self.xmp.as_ref().map(|_| fonts + 3);
        let first_page = fonts + 3 + usize::from(xmp_at.is_some());
        let mut page_nums = Vec::new();
        let mut next = first_page;
        for i in 0..pages {
            page_nums.push(next);
            next += 1 + usize::from(self.text.get(i).is_some_and(|t| !t.is_empty()));
        }
        let metadata = xmp_at
            .map(|n| format!(" /Metadata {n} 0 R"))
            .unwrap_or_default();
        push(
            &mut out,
            &mut offsets,
            format!("<< /Type /Catalog /Pages 2 0 R{metadata} >>").as_bytes(),
        );
        let kids: String = page_nums.iter().map(|n| format!("{n} 0 R ")).collect();
        push(
            &mut out,
            &mut offsets,
            format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>").as_bytes(),
        );
        push(
            &mut out,
            &mut offsets,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>",
        );
        push(
            &mut out,
            &mut offsets,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        );
        push(
            &mut out,
            &mut offsets,
            b"<< /Type /Font /Subtype /Type0 /BaseFont /Embedded /Encoding /Identity-H \
              /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Embedded \
              /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> >>] >>",
        );
        if let Some(xmp) = &self.xmp {
            let mut body = format!(
                "<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n",
                xmp.len()
            )
            .into_bytes();
            body.extend_from_slice(xmp.as_bytes());
            body.extend_from_slice(b"\nendstream");
            push(&mut out, &mut offsets, &body);
        }
        for (i, page_num) in page_nums.iter().enumerate() {
            let runs = self.text.get(i).filter(|t| !t.is_empty());
            let contents = runs
                .map(|_| format!(" /Contents {} 0 R", page_num + 1))
                .unwrap_or_default();
            push(
                &mut out,
                &mut offsets,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                     /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >>{contents} >>"
                )
                .as_bytes(),
            );
            if let Some(runs) = runs {
                let mut stream = String::new();
                for r in runs {
                    let (name, string) = match r.font {
                        SyntheticFont::Courier | SyntheticFont::Helvetica => (
                            if r.font == SyntheticFont::Courier {
                                1
                            } else {
                                2
                            },
                            format!(
                                "({})",
                                r.text
                                    .replace('\\', "\\\\")
                                    .replace('(', "\\(")
                                    .replace(')', "\\)")
                            ),
                        ),
                        SyntheticFont::Type0 => (
                            3,
                            format!(
                                "<{}>",
                                r.text
                                    .encode_utf16()
                                    .map(|u| format!("{u:04X}"))
                                    .collect::<String>()
                            ),
                        ),
                    };
                    stream.push_str(&format!(
                        "BT /F{name} {} Tf {} {} Td {string} Tj ET\n",
                        r.size, r.x, r.y
                    ));
                }
                push(
                    &mut out,
                    &mut offsets,
                    format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()).as_bytes(),
                );
            }
        }
        let info_at = (!self.info.is_empty()).then(|| {
            let mut body = b"<<".to_vec();
            for (key, value) in &self.info {
                body.extend_from_slice(format!(" /{key} (").as_bytes());
                for &b in value {
                    if matches!(b, b'(' | b')' | b'\\') {
                        body.push(b'\\');
                    }
                    body.push(b);
                }
                body.push(b')');
            }
            body.extend_from_slice(b" >>");
            push(&mut out, &mut offsets, &body)
        });

        let count = offsets.len() + 1;
        let xref_at = out.len();
        out.extend_from_slice(format!("xref\n0 {count}\n").as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            // Exactly twenty bytes per entry, which the format requires.
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        let info = info_at
            .map(|n| format!(" /Info {n} 0 R"))
            .unwrap_or_default();
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {count} /Root 1 0 R{info} >>\nstartxref\n{xref_at}\n%%EOF\n"
            )
            .as_bytes(),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(bytes: &[u8], name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("write");
        (dir, path)
    }

    #[test]
    fn reads_the_page_count_and_the_title() {
        let (_d, p) = write(&synthetic_pdf(7, Some(b"Long Walk to Freedom")), "a.pdf");
        let info = pdf_info(&p).unwrap();
        assert_eq!(info.page_count, Some(7));
        assert_eq!(info.title.as_deref(), Some("Long Walk to Freedom"));
    }

    #[test]
    fn a_pdf_with_no_info_dictionary_has_no_title_and_still_has_a_length() {
        let (_d, p) = write(&synthetic_pdf(3, None), "b.pdf");
        let info = pdf_info(&p).unwrap();
        assert_eq!(info.page_count, Some(3));
        assert_eq!(info.title, None);
    }

    #[test]
    fn a_length_that_could_not_be_read_is_absent_and_never_zero() {
        let (_d, p) = write(&synthetic_pdf(0, None), "empty.pdf");
        let info = pdf_info(&p).unwrap();
        assert_eq!(info.page_count, None, "zero pages must read as absence");
    }

    #[test]
    fn a_pdf_with_no_catalog_is_absence_rather_than_zero() {
        let mut bytes = synthetic_pdf(4, None);
        let s = String::from_utf8(bytes.clone()).unwrap();
        bytes = s.replace("/Root 1 0 R", "").into_bytes();
        let (_d, p) = write(&bytes, "rootless.pdf");
        match pdf_info(&p) {
            Ok(info) => assert_eq!(info.page_count, None),
            Err(EngineError::Pdf(_)) => {}
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn bytes_that_are_not_a_pdf_are_a_typed_error() {
        let (_d, p) = write(b"this is a text file, not a pdf", "c.pdf");
        assert!(matches!(pdf_info(&p), Err(EngineError::Pdf(_))));
    }

    #[test]
    fn a_truncated_pdf_is_a_typed_error_rather_than_a_panic() {
        let full = synthetic_pdf(5, Some(b"Cut Short"));
        let (_d, p) = write(&full[..full.len() / 2], "d.pdf");
        assert!(matches!(pdf_info(&p), Err(EngineError::Pdf(_))));
    }

    #[test]
    fn a_missing_file_is_an_error_and_not_a_page_count() {
        assert!(pdf_info(Path::new("/nonexistent/nope.pdf")).is_err());
    }

    #[test]
    fn a_producers_echo_of_a_source_filename_is_not_a_title() {
        for junk in [
            "Microsoft Word - chapter3final.doc",
            "thesis.tex",
            "  report.DOCX  ",
            "scan_0001.pdf",
        ] {
            assert_eq!(title_or_none(junk), None, "{junk:?} should be refused");
        }
    }

    #[test]
    fn a_real_title_survives_the_filter() {
        for good in [
            "Long Walk to Freedom",
            "The C Programming Language",
            // Ends in a word that is also an extension but with no dot: the narrow rule must keep these.
            "Learning Pages",
            "Ghosts of the Tsunami",
        ] {
            assert_eq!(title_or_none(good).as_deref(), Some(good.trim()));
        }
    }

    #[test]
    fn an_empty_title_is_absence() {
        assert_eq!(title_or_none(""), None);
        assert_eq!(title_or_none("   \n "), None);
    }

    #[test]
    fn a_real_pdf_reports_a_plausible_length() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/real");
        let files: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
            .collect();

        if files.is_empty() {
            let msg = format!(
                "SKIPPED: a_real_pdf_reports_a_plausible_length — no .pdf in {}",
                dir.display()
            );
            assert!(
                std::env::var("BOOKMOLE_REQUIRE_FIXTURES").is_err(),
                "{msg} (BOOKMOLE_REQUIRE_FIXTURES=1)"
            );
            println!("{msg}");
            return;
        }

        for path in files {
            let info = pdf_info(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            match info.page_count {
                Some(n) => assert!(n > 0, "{}: a page count of {n}", path.display()),
                None => println!(
                    "note: {} parsed but would not give a length",
                    path.display()
                ),
            }
            assert_ne!(
                info.title.as_deref(),
                Some(""),
                "{}: an empty title must be absence",
                path.display()
            );
        }
    }

    fn evidence(pdf: &SyntheticPdf) -> PdfEvidence {
        let (_d, p) = write(&pdf.build(), "e.pdf");
        pdf_evidence(&p).expect("readable")
    }

    fn found(ev: &PdfEvidence) -> Vec<(&'static str, &str, FoundIn)> {
        ev.identifiers
            .iter()
            .map(|f| (f.scheme, f.value.as_str(), f.found_in))
            .collect()
    }

    fn page(lines: &[&str]) -> Vec<SyntheticText> {
        lines
            .iter()
            .enumerate()
            .map(|(i, l)| SyntheticText::at(72.0, 700.0 - 14.0 * i as f64, 10.0, l))
            .collect()
    }

    const XMP: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:prism="http://prismstandard.org/namespaces/basic/2.0/" pdfx:doi="10.5555/Own.1">
  <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Provincial Life in Middlemarch</rdf:li></rdf:Alt></dc:title>
  <dc:identifier>doi:10.5555/own.1</dc:identifier>
  <prism:doi>10.5555/own.1</prism:doi>
</rdf:Description></rdf:RDF></x:xmpmeta>
<?xpacket end="w"?>"#;

    #[test]
    fn the_xmp_packet_names_the_doi_and_the_title() {
        let ev = evidence(&SyntheticPdf {
            pages: 2,
            xmp: Some(XMP.into()),
            ..Default::default()
        });
        assert_eq!(found(&ev), [("doi", "10.5555/own.1", FoundIn::Xmp)]);
        assert_eq!(ev.titles, ["Provincial Life in Middlemarch"]);
    }

    #[test]
    fn the_info_dictionary_names_the_doi_and_its_subject_an_arxiv_id() {
        let ev = evidence(&SyntheticPdf {
            pages: 2,
            info: vec![
                ("Title".into(), b"Provincial Life in Middlemarch".to_vec()),
                ("doi".into(), b"10.5555/Own.2".to_vec()),
                (
                    "Subject".into(),
                    b"J. Prov. Stud. 12 (1871) 45-67. Preprint arXiv:2401.00002".to_vec(),
                ),
            ],
            ..Default::default()
        });
        assert_eq!(
            found(&ev),
            [
                ("doi", "10.5555/own.2", FoundIn::Info),
                ("arxiv", "2401.00002", FoundIn::Info)
            ]
        );
        assert_eq!(ev.titles, ["Provincial Life in Middlemarch"]);
    }

    #[test]
    fn a_labelled_doi_on_the_first_page_is_the_file_s() {
        let ev = evidence(&SyntheticPdf {
            pages: 3,
            text: vec![page(&[
                "Journal of Provincial Studies 12 (1871) 45-67",
                "https://doi.org/10.5555/Own.3",
                "Received 1 May 1871",
            ])],
            ..Default::default()
        });
        assert_eq!(found(&ev), [("doi", "10.5555/own.3", FoundIn::FirstPage)]);
    }

    #[test]
    fn arxiv_s_stamp_names_the_e_print() {
        let mut first = page(&["Provincial Life in Middlemarch"]);
        first.push(SyntheticText {
            x: 20.0,
            y: 300.0,
            size: 20.0,
            font: SyntheticFont::Helvetica,
            text: "arXiv:2401.00001v2  [cs.CL]  1 Jan 2024".into(),
        });
        let ev = evidence(&SyntheticPdf {
            pages: 1,
            text: vec![first],
            ..Default::default()
        });
        assert_eq!(found(&ev), [("arxiv", "2401.00001", FoundIn::ArxivStamp)]);
    }

    #[test]
    fn a_copyright_page_names_a_book_s_isbns_and_a_paper_s_pages_do_not() {
        let mut text = vec![Vec::new(); 4];
        text[3] = page(&[
            "First published 1871",
            "ISBN 978-1-900000-17-8 (hardback)",
            "ISBN-10: 1-900000-17-2",
        ]);
        let book = evidence(&SyntheticPdf {
            pages: 300,
            text: text.clone(),
            ..Default::default()
        });
        assert_eq!(
            found(&book),
            [
                ("isbn", "9781900000178", FoundIn::CopyrightPage),
                ("isbn", "1900000172", FoundIn::CopyrightPage)
            ]
        );
        let paper = evidence(&SyntheticPdf {
            pages: 12,
            text,
            ..Default::default()
        });
        assert!(found(&paper).is_empty(), "{:?}", found(&paper));
    }

    /// A paper's reference list names the DOIs of other works: a DOI read off any page but the
    /// first is never taken, nor one off a first page that names several.
    #[test]
    fn the_dois_of_cited_works_are_never_the_file_s() {
        let mut text = vec![page(&["Provincial Life in Middlemarch", "Introduction"])];
        text.extend(vec![Vec::new(); 3]);
        text.push(page(&[
            "References",
            "[1] Brooke, D. Lowick. J. Prov. 3 (1870). doi:10.5555/cited.1",
            "[2] Garth, C. Stone Court. https://doi.org/10.5555/cited.2",
            "[3] Ladislaw, W. Rome. arXiv:2401.00009v1 [cs.CL]",
        ]));
        let later_only = evidence(&SyntheticPdf {
            pages: 5,
            text,
            ..Default::default()
        });
        assert!(found(&later_only).is_empty(), "{:?}", found(&later_only));

        let several = evidence(&SyntheticPdf {
            pages: 2,
            text: vec![page(&[
                "doi:10.5555/own.4",
                "This extends Brooke (1870), doi:10.5555/cited.1",
            ])],
            ..Default::default()
        });
        assert!(found(&several).is_empty(), "{:?}", found(&several));

        let cited_e_print = evidence(&SyntheticPdf {
            pages: 1,
            text: vec![page(&["As arXiv:2401.00009 shows, the bank failed."])],
            ..Default::default()
        });
        assert!(found(&cited_e_print).is_empty());
    }

    #[test]
    fn the_first_page_s_largest_text_is_a_title_it_states() {
        let mut first = vec![
            SyntheticText::at(72.0, 720.0, 20.0, "Provincial Life in"),
            SyntheticText::at(72.0, 696.0, 20.0, "Middlemarch"),
        ];
        first.extend(page(&[
            "Dorothea Brooke",
            "Abstract. A study of a town.",
            "1 Introduction",
        ]));
        let ev = evidence(&SyntheticPdf {
            pages: 1,
            text: vec![first],
            ..Default::default()
        });
        assert_eq!(ev.titles, ["Provincial Life in Middlemarch"]);

        let plain = evidence(&SyntheticPdf {
            pages: 1,
            text: vec![page(&["All one size", "and nothing larger"])],
            ..Default::default()
        });
        assert!(plain.titles.is_empty(), "{:?}", plain.titles);
    }

    #[test]
    fn text_in_a_font_with_no_map_to_unicode_is_no_evidence_and_no_error() {
        let ev = evidence(&SyntheticPdf {
            pages: 1,
            text: vec![vec![
                SyntheticText {
                    x: 72.0,
                    y: 720.0,
                    size: 20.0,
                    font: SyntheticFont::Type0,
                    text: "Provincial Life in Middlemarch".into(),
                },
                SyntheticText {
                    x: 72.0,
                    y: 700.0,
                    size: 10.0,
                    font: SyntheticFont::Type0,
                    text: "doi:10.5555/own.5".into(),
                },
            ]],
            ..Default::default()
        });
        assert_eq!(ev, PdfEvidence::default());
    }

    #[test]
    fn text_in_a_font_with_no_widths_is_still_read() {
        let ev = evidence(&SyntheticPdf {
            pages: 1,
            text: vec![vec![SyntheticText {
                x: 72.0,
                y: 700.0,
                size: 10.0,
                font: SyntheticFont::Helvetica,
                text: "DOI: 10.5555/own.6".into(),
            }]],
            ..Default::default()
        });
        assert_eq!(found(&ev), [("doi", "10.5555/own.6", FoundIn::FirstPage)]);
    }

    #[test]
    fn hostile_files_give_the_diagnostics_an_annotation_scan_gives() {
        use crate::diagnostic::DiagnosticKind;
        let full = synthetic_pdf(3, Some(b"Middlemarch"));
        let encrypted = String::from_utf8(full.clone()).unwrap().replace(
            "/Root 1 0 R",
            "/Root 1 0 R /Encrypt << /Filter /Standard /V 1 /R 2 /Length 40 \
             /O (00000000000000000000000000000000) /U (00000000000000000000000000000000) /P -4 >>",
        );
        for (name, bytes) in [
            ("text.pdf", b"this is not a pdf".to_vec()),
            ("empty.pdf", Vec::new()),
            ("truncated.pdf", full[..full.len() / 2].to_vec()),
            (
                "garbage.pdf",
                (0..4096u32).map(|i| (i * 31 % 251) as u8).collect(),
            ),
            ("encrypted.pdf", encrypted.into_bytes()),
        ] {
            let (_d, p) = write(&bytes, name);
            let d = pdf_evidence(&p).expect_err(name);
            match d.kind {
                DiagnosticKind::PdfEncrypted { .. } => assert_eq!(name, "encrypted.pdf"),
                DiagnosticKind::PdfUnreadable { .. } => assert_ne!(name, "encrypted.pdf"),
                other => panic!("{name}: {other:?}"),
            }
        }
    }

    #[test]
    fn an_oversized_xmp_packet_and_an_overlong_page_are_cut_at_their_caps() {
        let huge = format!(
            "<x:xmpmeta><prism:doi>10.5555/own.7</prism:doi>{}</x:xmpmeta>",
            " ".repeat(MAX_XMP_BYTES)
        );
        let ev = evidence(&SyntheticPdf {
            pages: 1,
            xmp: Some(huge),
            ..Default::default()
        });
        assert!(
            ev.identifiers.is_empty(),
            "a packet over the cap is not read"
        );

        let long_line = "x".repeat(1000);
        let many: Vec<&str> = std::iter::repeat_n(long_line.as_str(), 200).collect();
        let mut lines = page(&many);
        lines.push(SyntheticText::at(72.0, 20.0, 10.0, "doi:10.5555/own.8"));
        let ev = evidence(&SyntheticPdf {
            pages: 1,
            text: vec![lines],
            ..Default::default()
        });
        assert!(
            ev.identifiers.is_empty(),
            "text past the page's cap is not read: {:?}",
            ev.identifiers
        );
    }

    /// A measurement over PDFs dropped into the fixture folder: what each says it is, read
    /// offline, and how its annotations read. Asserts only that nothing panics.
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
            let msg = format!(
                "SKIPPED: real_pdfs_say_what_they_are — no .pdf in {}",
                dir.display()
            );
            assert!(
                std::env::var("BOOKMOLE_REQUIRE_FIXTURES").is_err(),
                "{msg} (BOOKMOLE_REQUIRE_FIXTURES=1)"
            );
            println!("{msg}");
            return;
        }
        for path in files {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match pdf_evidence(&path) {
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
            match crate::preview::scan_pdf_annotations(&path) {
                Ok(scan) => {
                    let rows = crate::preview::highlights_of(&scan, None);
                    let unavailable = rows.iter().filter(|h| h.text_unavailable).count();
                    println!(
                        "{name}: {} annotations read, {unavailable} with text_unavailable",
                        rows.len()
                    );
                }
                Err(d) => println!("{name}: annotations not read ({d})"),
            }
        }
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn a_reported_length_is_never_zero(pages in 0usize..24) {
                let (_d, p) = write(&synthetic_pdf(pages, None), "p.pdf");
                if let Ok(info) = pdf_info(&p) {
                    prop_assert!(info.page_count.is_none_or(|n| n > 0));
                    if pages > 0 {
                        prop_assert_eq!(info.page_count, Some(pages as i64));
                    }
                }
            }

            #[test]
            fn a_title_is_absent_or_non_empty(s in ".{0,80}") {
                match title_or_none(&s) {
                    Some(t) => {
                        prop_assert!(!t.is_empty());
                        prop_assert_eq!(t, s.trim());
                    }
                    None => prop_assert!(
                        s.trim().is_empty()
                            || AUTHORING_EXTENSIONS
                                .iter()
                                .any(|e| s.trim().to_ascii_lowercase().ends_with(e))
                    ),
                }
            }
        }
    }
}
