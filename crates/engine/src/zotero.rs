//! Zotero's local API, read only: the reader's own library as Zotero 7 serves it to other
//! applications on this computer once the reader allows it. Read whole the first time, then only
//! what changed since. Zotero owns what it holds: each work's details, its Zotero identifier and
//! its annotations' words, note and colour are refreshed toward Zotero on every read, a value the
//! reader gave here stays, and nothing is written back.
//!
//! The local API names no deletion: an item or an annotation gone from Zotero stays here.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::Value;

use crate::Engine;
use crate::book::{Book, normalize_isbn};
use crate::error::{EngineError, Result};
use crate::highlight_origin::{
    HighlightImportSummary, HighlightMark, HighlightOrigin, ImportedHighlight, ImportedOutcome,
    PosKind,
};
use crate::identifiers;
use crate::koreader::MatchCandidate;
use crate::providers::{RELATION_SUFFIX, bounded, normalize_language};
use crate::storage::item_records::RecordWrite;
use crate::storage::{CHILD_TYPES, Source, ZoteroRow};

/// Where Zotero 7 serves its local API.
pub const DEFAULT_BASE: &str = "http://127.0.0.1:23119/api";
/// The reader's own library, as the `zotero` identifier spells it.
pub const LIBRARY: &str = "library";
/// Items asked for in one request.
const PAGE: usize = 100;
/// Most items read at one time. A larger library's read is not complete, and is asked again
/// from the same place.
const MAX_ITEMS: usize = 100_000;
/// Largest answer read for one page.
const MAX_PAGE_BYTES: usize = 32 * 1024 * 1024;
/// Largest item kept, as JSON; a larger one is counted and left.
const MAX_ITEM_BYTES: usize = 1024 * 1024;
/// Most attachments looked under for one work, and annotations for one attachment.
const MAX_CHILDREN: usize = 10_000;
/// Most runs of digits looked at in a date.
const MAX_DATE_PARTS: usize = 16;
/// Longest wait for one page.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Most creators read from one work.
const MAX_CREATORS: usize = 200;
/// Most editors kept; they are written as one detail, which has a size limit.
const MAX_EDITORS: usize = 40;
const MAX_EDITORS_BYTES: usize = 8 * 1024;
/// Most ISBNs read from one work.
const MAX_ISBNS: usize = 16;
/// Most lines of a work's `extra` looked at.
const MAX_EXTRA_LINES: usize = 64;
const MAX_TITLE_BYTES: usize = 1024;
const MAX_NAME_BYTES: usize = 256;
const MAX_DETAIL_BYTES: usize = 512;
const MAX_NUMBER_BYTES: usize = 64;
const MAX_ABSTRACT_BYTES: usize = 16 * 1024;
/// Longest passage or note kept from one annotation.
const MAX_ANNOTATION_BYTES: usize = 64 * 1024;
const MAX_PAGE_LABEL_BYTES: usize = 32;
/// Most rectangles read from one annotation's position.
const MAX_RECTS: usize = 512;
/// Longest EPUB position kept.
const MAX_CFI_BYTES: usize = 1024;
/// The largest page index read; a larger one is no page.
const MAX_PAGE_INDEX: u64 = 1_000_000;

/// What a read does beyond reading.
#[derive(Debug, Clone, Default)]
pub struct ZoteroOptions {
    /// Another address for the local API (a test's server); [`DEFAULT_BASE`] when `None`.
    pub base: Option<String>,
    /// Make a book for a work even where books in the library are near it.
    pub new: bool,
}

/// What a read did.
#[derive(Debug, Default)]
pub struct ZoteroReport {
    /// Items read from Zotero this time, of every type.
    pub read: usize,
    /// Whether every change was read. If not, the next read asks again from where this one
    /// started.
    pub complete: bool,
    /// Each work placed this time: those read now and those an earlier read could not place.
    pub works: Vec<ZoteroWork>,
    /// The annotations written as highlights.
    pub highlights: HighlightImportSummary,
    /// Annotations of a kind no highlight holds (an image, a drawing).
    pub annotations_left: usize,
    /// Annotations whose work has no book here yet: they come with it.
    pub annotations_waiting: usize,
    /// Items larger than this build keeps.
    pub items_too_large: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ZoteroWork {
    /// Zotero's key for the work.
    pub key: String,
    pub title: Option<String>,
    pub outcome: ZoteroOutcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ZoteroOutcome {
    Created {
        book_id: i64,
    },
    Matched {
        book_id: i64,
        by: ZoteroMatch,
    },
    /// Books in the library are near it, and none is surely it: nothing was made. The reader
    /// places it with [`Engine::link_zotero_work`], or makes a book of it by reading with `new`.
    Unmatched {
        candidates: Vec<MatchCandidate>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoteroMatch {
    /// The reader said which book it is.
    Reader,
    /// The book holds the work's `zotero` identifier.
    Identifier,
    Isbn,
    Title,
}

/// The `zotero` identifier of the reader's own work `key`.
fn own_id(key: &str) -> String {
    format!("{LIBRARY}/items/{key}")
}

fn zotero_error(message: impl Into<String>) -> EngineError {
    EngineError::Other(format!("Zotero: {}", message.into()))
}

/// One page of the library's items changed since `since`, with the library's version.
struct Page {
    items: Vec<Value>,
    version: Option<i64>,
    total: Option<usize>,
}

async fn page(client: &reqwest::Client, base: &str, since: i64, start: usize) -> Result<Page> {
    let mut url = url::Url::parse(base).map_err(|e| zotero_error(format!("address: {e}")))?;
    url.path_segments_mut()
        .map_err(|()| zotero_error("the address cannot take a path"))?
        .pop_if_empty()
        .extend(["users", "0", "items"]);
    url.query_pairs_mut()
        .append_pair("since", &since.to_string())
        .append_pair("format", "json")
        .append_pair("limit", &PAGE.to_string())
        .append_pair("start", &start.to_string());
    let mut resp = client
        .get(url)
        .header("Zotero-API-Version", "3")
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    match resp.status() {
        reqwest::StatusCode::FORBIDDEN => {
            return Err(zotero_error(
                "its local API is off; in Zotero's settings, under Advanced, allow other \
                 applications on this computer to communicate with Zotero",
            ));
        }
        reqwest::StatusCode::NOT_FOUND => {
            return Err(zotero_error(
                "this Zotero has no local API; Zotero 7 or later has one",
            ));
        }
        s if !s.is_success() => return Err(zotero_error(format!("HTTP {s}"))),
        _ => {}
    }
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<i64>().ok())
    };
    let version = header("Last-Modified-Version");
    let total = header("Total-Results").and_then(|t| usize::try_from(t).ok());
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? {
        if body.len() + chunk.len() > MAX_PAGE_BYTES {
            return Err(zotero_error("an answer larger than any page of items"));
        }
        body.extend_from_slice(&chunk);
    }
    let items: Vec<Value> = serde_json::from_slice(&body)
        .map_err(|e| zotero_error(format!("an answer that is not a list of items: {e}")))?;
    Ok(Page {
        items,
        version,
        total,
    })
}

/// Whether an item is a work of its own, not a note, attachment or annotation under one.
fn is_work(row: &ZoteroRow) -> bool {
    row.parent_key.is_none() && !CHILD_TYPES.contains(&row.item_type.as_str())
}

/// An item's key: eight letters and digits, as Zotero makes them.
fn item_key(v: &Value) -> Option<String> {
    let key = v.get("key")?.as_str()?;
    (key.len() == 8 && key.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| key.to_ascii_uppercase())
}

/// The row an item is kept as; `None` for an item with no key, version, type or data.
fn row_of(v: &Value) -> Option<ZoteroRow> {
    let key = item_key(v)?;
    let version = v.get("version")?.as_i64()?;
    let data = v.get("data")?;
    let item_type = bounded(data.get("itemType")?.as_str()?, MAX_NUMBER_BYTES)?;
    let parent_key = data
        .get("parentItem")
        .and_then(Value::as_str)
        .filter(|p| p.len() == 8 && p.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_ascii_uppercase);
    Some(ZoteroRow {
        key,
        version,
        item_type,
        parent_key,
        data: data.to_string(),
    })
}

fn text(data: &Value, name: &str, max: usize) -> Option<String> {
    bounded(data.get(name)?.as_str()?, max)
}

/// The first of `names` the work holds.
fn first_text(data: &Value, names: &[&str], max: usize) -> Option<String> {
    names.iter().find_map(|n| text(data, n, max))
}

/// The value of a `Name: value` line of the work's `extra`, where Zotero keeps what it has no
/// field for.
fn extra(data: &Value, name: &str) -> Option<String> {
    data.get("extra")?
        .as_str()?
        .lines()
        .take(MAX_EXTRA_LINES)
        .find_map(|line| {
            let (head, value) = line.split_once(':')?;
            head.trim()
                .eq_ignore_ascii_case(name)
                .then(|| bounded(value, MAX_DETAIL_BYTES))
                .flatten()
        })
}

/// The kind and CSL type of a Zotero item type.
fn types_of(item_type: &str) -> (Option<&'static str>, Option<&'static str>) {
    match item_type {
        "journalArticle" => (Some("paper"), Some("article-journal")),
        "conferencePaper" => (Some("paper"), Some("paper-conference")),
        "preprint" => (Some("paper"), Some("article")),
        "book" => (Some("book"), Some("book")),
        "bookSection" => (Some("chapter"), Some("chapter")),
        "thesis" => (Some("thesis"), Some("thesis")),
        "report" => (Some("report"), Some("report")),
        "magazineArticle" => (Some("article"), Some("article-magazine")),
        "newspaperArticle" => (Some("article"), Some("article-newspaper")),
        "dataset" => (None, Some("dataset")),
        "standard" => (None, Some("standard")),
        _ => (None, None),
    }
}

/// A creator as a person says them: `First Last`, or the single name Zotero keeps.
fn creator_name(c: &Value) -> Option<String> {
    let part = |n: &str| {
        c.get(n)
            .and_then(Value::as_str)
            .and_then(|v| bounded(v, MAX_NAME_BYTES))
    };
    match (part("firstName"), part("lastName")) {
        (Some(f), Some(l)) => bounded(&format!("{f} {l}"), MAX_NAME_BYTES),
        (None, Some(l)) => Some(l),
        (Some(f), None) => Some(f),
        (None, None) => part("name"),
    }
}

/// A creator as CSL names one.
fn creator_csl(c: &Value) -> Option<Value> {
    let mut name = serde_json::Map::new();
    for (from, to) in [("lastName", "family"), ("firstName", "given")] {
        if let Some(v) = c
            .get(from)
            .and_then(Value::as_str)
            .and_then(|v| bounded(v, MAX_NAME_BYTES))
        {
            name.insert(to.into(), v.into());
        }
    }
    if name.is_empty()
        && let Some(n) = c
            .get("name")
            .and_then(Value::as_str)
            .and_then(|v| bounded(v, MAX_NAME_BYTES))
    {
        name.insert("literal".into(), n.into());
    }
    (!name.is_empty()).then_some(Value::Object(name))
}

/// The first year a Zotero date names: four digits standing alone, as in `1871`, `March 1871`
/// or `1871-12-01`.
fn year_of(date: &str) -> Option<i64> {
    let year = date
        .split(|c: char| !c.is_ascii_digit())
        .take(MAX_DATE_PARTS)
        .find(|run| run.len() == 4)?
        .parse::<i64>()
        .ok()?;
    (1..=9999).contains(&year).then_some(year)
}

/// `text` cut to at most `max` bytes at a character, its lines kept; `None` when only space is
/// left.
fn cut(text: &str, max: usize) -> Option<String> {
    let text = text.trim();
    let mut end = 0;
    for (at, c) in text.char_indices() {
        if at + c.len_utf8() > max {
            break;
        }
        end = at + c.len_utf8();
    }
    let kept = text.get(..end)?.trim_end();
    (!kept.is_empty()
        && !kept
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t'))
    .then(|| kept.to_string())
}

/// A language Zotero holds as a code (`en`, `en-GB`, `fre`), as the library keeps one; a name
/// written out (`English`) is not read.
fn language_of(raw: &str) -> Option<String> {
    let primary = raw.trim().split(['-', '_']).next()?;
    ((2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| normalize_language(primary))
}

/// What a work says, as a provider's record would: the book's columns, its details and the
/// identifiers it names.
struct Work {
    book: Book,
    fields: Vec<(String, String)>,
    related: Vec<(String, String)>,
}

fn work_of(data: &Value) -> Work {
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    let (kind, csl) = types_of(item_type);
    let creators: Vec<&Value> = data
        .get("creators")
        .and_then(Value::as_array)
        .map(|c| c.iter().take(MAX_CREATORS).collect())
        .unwrap_or_default();
    let of_type = |t: &'static str| {
        creators
            .iter()
            .filter(move |c| c.get("creatorType").and_then(Value::as_str) == Some(t))
    };
    let isbns: Vec<String> = data
        .get("ISBN")
        .and_then(Value::as_str)
        .map(|s| {
            s.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .take(MAX_ISBNS)
                .filter_map(normalize_isbn)
                .collect()
        })
        .unwrap_or_default();
    let is_book = item_type == "book";
    let mut book = Book {
        title: text(data, "title", MAX_TITLE_BYTES),
        authors: authors_of(&creators),
        translators: of_type("translator")
            .filter_map(|c| creator_name(c))
            .collect(),
        publisher: first_text(
            data,
            &["publisher", "university", "institution"],
            MAX_DETAIL_BYTES,
        ),
        publish_year: data.get("date").and_then(Value::as_str).and_then(year_of),
        language: data
            .get("language")
            .and_then(Value::as_str)
            .and_then(language_of),
        description: text(data, "abstractNote", MAX_ABSTRACT_BYTES),
        page_count: text(data, "numPages", MAX_NUMBER_BYTES)
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|n| *n > 0),
        kind: kind.map(str::to_string),
        ..Default::default()
    };
    let mut fields: Vec<(String, String)> = Vec::new();
    if is_book {
        book.isbn_13 = isbns.iter().find(|i| i.len() == 13).cloned();
        book.isbn_10 = isbns.iter().find(|i| i.len() == 10).cloned();
    } else if let Some(isbn) = isbns.first() {
        // CSL's `ISBN` of a chapter is its book's.
        fields.push(("ISBN".into(), isbn.clone()));
    }
    for (name, value) in [
        (
            "container-title",
            first_text(
                data,
                &[
                    "publicationTitle",
                    "bookTitle",
                    "proceedingsTitle",
                    "encyclopediaTitle",
                    "dictionaryTitle",
                ],
                MAX_DETAIL_BYTES,
            ),
        ),
        ("volume", text(data, "volume", MAX_NUMBER_BYTES)),
        ("issue", text(data, "issue", MAX_NUMBER_BYTES)),
        ("page", text(data, "pages", MAX_NUMBER_BYTES)),
        ("type", csl.map(str::to_string)),
        (
            crate::citekey::FIELD,
            text(data, "citationKey", MAX_DETAIL_BYTES).or_else(|| extra(data, "Citation Key")),
        ),
    ] {
        if let Some(value) = value {
            fields.push((name.into(), value));
        }
    }
    if let Some(editors) = editors_of(of_type("editor")) {
        fields.push(("editor".into(), editors));
    }
    Work {
        book,
        fields,
        related: related_of(data),
    }
}

fn role(c: &Value) -> Option<&str> {
    c.get("creatorType").and_then(Value::as_str)
}

/// The work's authors; where none is named an author (a report's, a film's), its creators by
/// their own word.
fn authors_of(creators: &[&Value]) -> Vec<String> {
    let authors: Vec<String> = creators
        .iter()
        .filter(|c| role(c) == Some("author"))
        .filter_map(|c| creator_name(c))
        .collect();
    if !authors.is_empty() {
        return authors;
    }
    creators
        .iter()
        .filter(|c| {
            !matches!(
                role(c),
                Some(
                    "editor"
                        | "seriesEditor"
                        | "translator"
                        | "contributor"
                        | "bookAuthor"
                        | "reviewedAuthor"
                )
            )
        })
        .filter_map(|c| creator_name(c))
        .collect()
}

/// The editors as CSL JSON names, as many as fit.
fn editors_of<'a>(editors: impl Iterator<Item = &'a &'a Value>) -> Option<String> {
    let mut kept: Vec<Value> = Vec::new();
    let mut bytes = 0;
    for editor in editors.take(MAX_EDITORS).filter_map(|c| creator_csl(c)) {
        bytes += editor.to_string().len() + 1;
        if bytes > MAX_EDITORS_BYTES {
            break;
        }
        kept.push(editor);
    }
    (!kept.is_empty()).then(|| Value::Array(kept).to_string())
}

/// The DOI and arXiv id the item names, in a field, an `extra` line or an arXiv address.
fn related_of(data: &Value) -> Vec<(String, String)> {
    let mut related: Vec<(String, String)> = Vec::new();
    let doi = text(data, "DOI", MAX_DETAIL_BYTES).or_else(|| extra(data, "DOI"));
    if let Some(doi) = doi.as_deref().and_then(identifiers::normalise_doi) {
        related.push(("doi".into(), doi));
    }
    let arxiv = extra(data, "arXiv").or_else(|| {
        text(data, "url", MAX_DETAIL_BYTES)
            .filter(|u| u.to_ascii_lowercase().contains("arxiv.org/abs/"))
    });
    if let Some(id) = arxiv.as_deref().and_then(identifiers::normalise_arxiv) {
        related.push(("arxiv".into(), id));
    }
    related
}

/// The mark, and the tag a PDF place spells it with, of an annotation type a highlight holds.
fn mark_of(annotation_type: &str) -> Option<(HighlightMark, char)> {
    Some(match annotation_type {
        "highlight" => (HighlightMark::Highlight, 'h'),
        "underline" => (HighlightMark::Underline, 'u'),
        "note" => (HighlightMark::Note, 't'),
        "text" => (HighlightMark::Text, 'f'),
        _ => return None,
    })
}

/// Where an annotation sits: in a PDF its page and rectangles (Zotero's `pageIndex` from 0,
/// rectangles as `[x1, y1, x2, y2]` in points), each written as the quad a PDF marks words with;
/// in an EPUB its CFI.
fn place_of(position: &Value, tag: char) -> (Option<i64>, Option<PosKind>, Option<String>) {
    if let Some(index) = position.get("pageIndex").and_then(Value::as_u64)
        && index < MAX_PAGE_INDEX
        && let Ok(page) = u32::try_from(index + 1)
    {
        let quads: Vec<[f64; 8]> = position
            .get("rects")
            .and_then(Value::as_array)
            .map(|rects| {
                rects
                    .iter()
                    .take(MAX_RECTS)
                    .filter_map(|r| {
                        let n: Vec<f64> = r
                            .as_array()?
                            .iter()
                            .take(4)
                            .filter_map(Value::as_f64)
                            .collect();
                        let [x1, y1, x2, y2] = <[f64; 4]>::try_from(n).ok()?;
                        [x1, y1, x2, y2]
                            .iter()
                            .all(|v| v.is_finite())
                            .then_some([x1, y2, x2, y2, x1, y1, x2, y1])
                    })
                    .collect()
            })
            .unwrap_or_default();
        let groups: Vec<&[f64]> = quads.iter().map(|q| &q[..]).collect();
        return (
            Some(i64::from(page)),
            Some(PosKind::PdfRect),
            Some(crate::preview::pdf_place(page, tag, &groups)),
        );
    }
    let cfi = position.get("value").and_then(Value::as_str).filter(|v| {
        v.starts_with("epubcfi(") && v.len() <= MAX_CFI_BYTES && !v.chars().any(char::is_control)
    });
    match cfi {
        Some(cfi) => (None, Some(PosKind::EpubCfi), Some(cfi.to_string())),
        None => (None, None, None),
    }
}

/// Zotero's `2026-05-02T11:15:00Z` as every importer stores a source's stamp.
fn stamp_of(raw: &str) -> Option<String> {
    let t = time::OffsetDateTime::parse(raw.trim(), &time::format_description::well_known::Rfc3339)
        .ok()?
        .to_offset(time::UtcOffset::UTC);
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    ))
}

/// The highlight an annotation is; `None` for a kind no highlight holds.
fn highlight_of(key: &str, data: &Value) -> Option<ImportedHighlight> {
    let (mark, tag) = mark_of(data.get("annotationType")?.as_str()?)?;
    let id = own_id(key);
    let words = matches!(mark, HighlightMark::Highlight | HighlightMark::Underline);
    let passage = text(data, "annotationText", MAX_ANNOTATION_BYTES);
    let mut h = ImportedHighlight::new(
        HighlightOrigin::Zotero,
        id.clone(),
        if words {
            passage.clone().unwrap_or_default()
        } else {
            String::new()
        },
    );
    h.origin_id = Some(id);
    h.text_unavailable = words && passage.is_none();
    h.origin_note = data
        .get("annotationComment")
        .and_then(Value::as_str)
        .and_then(|c| cut(c, MAX_ANNOTATION_BYTES));
    h.color = data
        .get("annotationColor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| {
            c.strip_prefix('#')
                .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .map(str::to_ascii_lowercase);
    h.page_label = text(data, "annotationPageLabel", MAX_PAGE_LABEL_BYTES);
    h.mark = Some(mark);
    if let Some(position) = data
        .get("annotationPosition")
        .and_then(Value::as_str)
        .and_then(|p| serde_json::from_str::<Value>(p).ok())
    {
        (h.page, h.pos_kind, h.pos0) = place_of(&position, tag);
    }
    h.made_at = data
        .get("dateAdded")
        .and_then(Value::as_str)
        .and_then(stamp_of);
    Some(h)
}

impl Engine {
    /// Reads what changed in the reader's own Zotero library since the last whole read, keeps
    /// it as this device's, and places each work read now, and each an earlier read could not
    /// place, on a book with its annotations as highlights. A work lands on the book holding its
    /// `zotero` identifier, else its ISBN, else the book its title and authors surely name;
    /// where books are only near it nothing is made, unless `new`.
    pub async fn read_zotero(&self, options: &ZoteroOptions) -> Result<ZoteroReport> {
        let base = options.base.as_deref().unwrap_or(DEFAULT_BASE);
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(reqwest::Error::without_url)?;
        let since = self.storage.zotero_version(LIBRARY).await?.unwrap_or(0);
        let mut report = ZoteroReport::default();
        let mut works_read: Vec<String> = Vec::new();
        let mut annotations_read: Vec<String> = Vec::new();
        let mut version: Option<i64> = None;
        let mut steady = true;
        let mut start = 0;
        let mut whole = false;
        while start < MAX_ITEMS {
            let p = page(&client, base, since, start).await?;
            match (version, p.version) {
                (None, v) => version = v,
                (Some(first), Some(now)) if now != first => steady = false,
                _ => {}
            }
            let n = p.items.len().min(PAGE);
            for item in p.items.iter().take(PAGE) {
                let Some(row) = row_of(item) else { continue };
                if row.data.len() > MAX_ITEM_BYTES {
                    report.items_too_large += 1;
                    continue;
                }
                self.storage.put_zotero_item(LIBRARY, &row).await?;
                if row.item_type == "annotation" {
                    annotations_read.push(row.key);
                } else if is_work(&row) {
                    works_read.push(row.key);
                }
            }
            report.read += n;
            start += n;
            if n < PAGE || p.total.is_some_and(|t| start >= t) {
                whole = true;
                break;
            }
        }
        // A library that changed while it was read may have moved an item past a page edge;
        // the next read asks again from the same place rather than lose it.
        report.complete = whole && steady;
        if report.complete
            && let Some(v) = version
        {
            self.storage.set_zotero_version(LIBRARY, v).await?;
        }

        let unplaced = self.storage.zotero_unplaced(LIBRARY, MAX_ITEMS).await?;
        let mut works: BTreeSet<String> = BTreeSet::new();
        let mut placed: Vec<String> = Vec::new();
        for key in works_read.into_iter().chain(unplaced) {
            if !works.insert(key.clone()) {
                continue;
            }
            let Some(row) = self.storage.zotero_item(LIBRARY, &key).await? else {
                continue;
            };
            let work = work_of(&serde_json::from_str(&row.data)?);
            let outcome = self.place_work(&key, &work, options.new, None).await?;
            if !matches!(outcome, ZoteroOutcome::Unmatched { .. }) {
                placed.push(key.clone());
            }
            report.works.push(ZoteroWork {
                key,
                title: work.book.title,
                outcome,
            });
        }
        self.bring_annotations(&placed, annotations_read, &mut report)
            .await?;
        Ok(report)
    }

    /// Places a work an earlier read kept on the book the reader says it is, with its
    /// annotations, as a read places it: Zotero's word for what it owns, a value the reader gave
    /// here kept.
    pub async fn link_zotero_work(&self, key: &str, book_id: i64) -> Result<ZoteroReport> {
        let key = key.trim().to_ascii_uppercase();
        let row = self
            .storage
            .zotero_item(LIBRARY, &key)
            .await?
            .filter(is_work)
            .ok_or_else(|| {
                EngineError::NotFound(format!("a Zotero work {key} read from this computer"))
            })?;
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        if self.storage.is_removed(book_id).await? {
            return Err(EngineError::InRecentlyDeleted { book_id });
        }
        let data: Value = serde_json::from_str(&row.data)?;
        let work = work_of(&data);
        let outcome = self.place_work(&key, &work, false, Some(book_id)).await?;
        let mut report = ZoteroReport {
            complete: true,
            works: vec![ZoteroWork {
                key: key.clone(),
                title: work.book.title.clone(),
                outcome,
            }],
            ..Default::default()
        };
        self.bring_annotations(&[key], Vec::new(), &mut report)
            .await?;
        Ok(report)
    }

    /// Writes as highlights `annotations` and those kept under the attachments of the works
    /// `placed`, each on the book of its work.
    async fn bring_annotations(
        &self,
        placed: &[String],
        mut annotations: Vec<String>,
        report: &mut ZoteroReport,
    ) -> Result<()> {
        for key in placed {
            for (attachment, kind) in self
                .storage
                .zotero_children(LIBRARY, key, MAX_CHILDREN)
                .await?
            {
                if kind == "attachment" {
                    annotations.extend(
                        self.storage
                            .zotero_children(LIBRARY, &attachment, MAX_CHILDREN)
                            .await?
                            .into_iter()
                            .filter(|(_, kind)| kind == "annotation")
                            .map(|(key, _)| key),
                    );
                }
            }
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for key in annotations {
            if !seen.insert(key.clone()) {
                continue;
            }
            let Some(a) = self.storage.zotero_item(LIBRARY, &key).await? else {
                continue;
            };
            let data: Value = serde_json::from_str(&a.data)?;
            let Some(h) = highlight_of(&a.key, &data) else {
                report.annotations_left += 1;
                continue;
            };
            let Some(book_id) = self.book_of_annotation(&a).await? else {
                report.annotations_waiting += 1;
                continue;
            };
            match self.storage.upsert_imported_highlight(book_id, &h).await {
                Ok(ImportedOutcome::Inserted(_)) => report.highlights.inserted += 1,
                Ok(ImportedOutcome::Updated(_)) => report.highlights.updated += 1,
                Ok(ImportedOutcome::Unchanged(_)) => report.highlights.unchanged += 1,
                Err(EngineError::InvalidInput(_)) => report.highlights.unparsed += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The book of the work an annotation's attachment hangs under, where one holds it.
    async fn book_of_annotation(&self, annotation: &ZoteroRow) -> Result<Option<i64>> {
        let Some(attachment) = &annotation.parent_key else {
            return Ok(None);
        };
        let Some(attachment) = self.storage.zotero_item(LIBRARY, attachment).await? else {
            return Ok(None);
        };
        let Some(work) = &attachment.parent_key else {
            return Ok(None);
        };
        self.storage.book_holding_zotero(&own_id(work)).await
    }

    /// Writes `work` onto `chosen`, else onto the book it lands on; `Unmatched` where books are
    /// only near it, unless `new`.
    async fn place_work(
        &self,
        key: &str,
        work: &Work,
        new: bool,
        chosen: Option<i64>,
    ) -> Result<ZoteroOutcome> {
        let id = own_id(key);
        let mut onto = match chosen {
            Some(b) => Some((b, ZoteroMatch::Reader)),
            None => self
                .storage
                .book_holding_zotero(&id)
                .await?
                .map(|b| (b, ZoteroMatch::Identifier)),
        };
        if onto.is_none() {
            for isbn in [&work.book.isbn_13, &work.book.isbn_10]
                .into_iter()
                .flatten()
            {
                if let Some(book) = self.storage.find_book_by_isbn(isbn).await?
                    && let Some(b) = book.id
                    && !self.storage.is_removed(b).await?
                {
                    onto = Some((b, ZoteroMatch::Isbn));
                    break;
                }
            }
        }
        if onto.is_none() {
            let scored = crate::koreader::scores_for(
                &self.storage,
                &crate::matching::Query::new(work.book.title.as_deref(), &work.book.authors),
            )
            .await?;
            if let Some(best) = scored.first()
                && best.can_auto
                && let Some(b) = best.book.id
            {
                onto = Some((b, ZoteroMatch::Title));
            } else {
                let candidates = crate::koreader::band(scored);
                if !candidates.is_empty() && !new {
                    return Ok(ZoteroOutcome::Unmatched { candidates });
                }
            }
        }

        let mut book = work.book.clone();
        if crate::kinds::normalise_in(&mut book).is_err() {
            book.kind = None;
        }
        let claims: Vec<(&'static str, Source)> = crate::storage::fields_said(&book)
            .into_iter()
            .map(|f| (f, Source::Zotero))
            .collect();
        let relation = format!("{}{RELATION_SUFFIX}", Source::Zotero.as_str());
        let written = self
            .storage
            .write_item_record(
                RecordWrite {
                    book: &book,
                    claims: &claims,
                    fields: &work.fields,
                    identifiers: &[("zotero".to_string(), id)],
                    related: &work.related,
                    source: Source::Zotero,
                    related_source: &relation,
                },
                onto.map(|(b, _)| b),
                None,
            )
            .await?;
        for &b in &written.joined.remains {
            self.follow_book_in_store(b).await;
        }
        self.remove_cover_files(&written.joined.orphaned_covers)
            .await;
        if !written.skipped.is_empty() {
            tracing::debug!(
                skipped = written.skipped.len(),
                "a Zotero work was written in part"
            );
        }
        Ok(match onto {
            Some((_, by)) => ZoteroOutcome::Matched {
                book_id: written.book_id,
                by,
            },
            None if written.created => ZoteroOutcome::Created {
                book_id: written.book_id,
            },
            None => ZoteroOutcome::Matched {
                book_id: written.book_id,
                by: ZoteroMatch::Isbn,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_journal_article_is_a_paper_with_its_details_and_the_identifiers_it_names() {
        let data = json!({
            "key": "ABCD2345", "itemType": "journalArticle",
            "title": "Provincial life in Middlemarch",
            "creators": [
                {"creatorType": "author", "firstName": "Dorothea", "lastName": "Brooke"},
                {"creatorType": "author", "name": "The Middlemarch Society"},
                {"creatorType": "editor", "firstName": "Tertius", "lastName": "Lydgate"},
                {"creatorType": "translator", "firstName": "Will", "lastName": "Ladislaw"}
            ],
            "publicationTitle": "Journal of Provincial Studies",
            "volume": "12", "issue": "3", "pages": "45-67", "date": "December 1871",
            "language": "en-GB", "DOI": "https://doi.org/10.5555/MIDDLEMARCH.1871",
            "abstractNote": "A study\nof a town.",
            "extra": "Citation Key: brooke1871\narXiv: 2401.00001v2",
            "ISBN": "978-0-14-143954-9"
        });
        let w = work_of(&data);
        assert_eq!(
            w.book.title.as_deref(),
            Some("Provincial life in Middlemarch")
        );
        assert_eq!(
            w.book.authors,
            ["Dorothea Brooke", "The Middlemarch Society"]
        );
        assert_eq!(w.book.translators, ["Will Ladislaw"]);
        assert_eq!(w.book.publish_year, Some(1871));
        assert_eq!(w.book.language.as_deref(), Some("en"));
        assert_eq!(w.book.kind.as_deref(), Some("paper"));
        assert_eq!(w.book.description.as_deref(), Some("A study of a town."));
        assert_eq!(w.book.isbn_13, None, "an article's ISBN is not its own");
        let field = |n: &str| {
            w.fields
                .iter()
                .find(|(k, _)| k == n)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(
            field("container-title"),
            Some("Journal of Provincial Studies")
        );
        assert_eq!(field("volume"), Some("12"));
        assert_eq!(field("issue"), Some("3"));
        assert_eq!(field("page"), Some("45-67"));
        assert_eq!(field("type"), Some("article-journal"));
        assert_eq!(field("ISBN"), Some("9780141439549"));
        assert_eq!(field("citation-key"), Some("brooke1871"));
        assert_eq!(
            field("editor"),
            Some(r#"[{"family":"Lydgate","given":"Tertius"}]"#)
        );
        assert_eq!(
            w.related,
            [
                ("doi".to_string(), "10.5555/middlemarch.1871".to_string()),
                ("arxiv".to_string(), "2401.00001".to_string())
            ]
        );
    }

    #[test]
    fn a_book_holds_its_isbns_and_a_report_names_its_makers() {
        let book = work_of(&json!({
            "itemType": "book", "title": "Middlemarch",
            "creators": [{"creatorType": "author", "firstName": "George", "lastName": "Eliot"}],
            "ISBN": "0141439548 978-0-14-143954-9", "publisher": "Penguin", "numPages": "880",
            "date": "1994", "language": "English"
        }));
        assert_eq!(book.book.isbn_13.as_deref(), Some("9780141439549"));
        assert_eq!(book.book.isbn_10.as_deref(), Some("0141439548"));
        assert_eq!(book.book.page_count, Some(880));
        assert_eq!(book.book.language, None, "a name written out is not a code");
        assert_eq!(book.book.kind.as_deref(), Some("book"));

        let report = work_of(&json!({
            "itemType": "report", "title": "On the Sanitary State of Middlemarch",
            "creators": [{"creatorType": "contributor", "lastName": "Bulstrode"},
                         {"creatorType": "seriesEditor", "lastName": "Vincy"},
                         {"creatorType": "programmer", "lastName": "Farebrother"}],
            "institution": "Middlemarch Infirmary"
        }));
        assert_eq!(report.book.authors, ["Farebrother"]);
        assert_eq!(
            report.book.publisher.as_deref(),
            Some("Middlemarch Infirmary")
        );
    }

    #[test]
    fn a_year_is_four_digits_standing_alone() {
        for (date, year) in [
            ("1871", Some(1871)),
            ("1871-12-01", Some(1871)),
            ("1 December 1871", Some(1871)),
            ("12/1/1871", Some(1871)),
            ("18710", None),
            ("ca. 871", None),
            ("0000", None),
            ("", None),
        ] {
            assert_eq!(year_of(date), year, "{date:?}");
        }
    }

    #[test]
    fn an_annotation_is_a_highlight_at_its_page_and_quads() {
        let data = json!({
            "itemType": "annotation", "parentItem": "ATTACHED",
            "annotationType": "underline", "annotationText": "Miss Brooke had that kind of beauty",
            "annotationComment": "  the opening  ", "annotationColor": "#FFD400",
            "annotationPageLabel": "xi",
            "annotationPosition": "{\"pageIndex\":2,\"rects\":[[72,700,300.5,712],[72,688,150,700],[1,2,3]]}",
            "dateAdded": "2026-05-02T11:15:00Z"
        });
        let h = highlight_of("NOTE2345", &data).unwrap();
        assert_eq!(h.origin, HighlightOrigin::Zotero);
        assert_eq!(h.origin_id.as_deref(), Some("library/items/NOTE2345"));
        assert_eq!(h.text, "Miss Brooke had that kind of beauty");
        assert!(!h.text_unavailable);
        assert_eq!(h.origin_note.as_deref(), Some("the opening"));
        assert_eq!(h.color.as_deref(), Some("#ffd400"));
        assert_eq!(h.page, Some(3));
        assert_eq!(h.page_label.as_deref(), Some("xi"));
        assert_eq!(h.mark, Some(HighlightMark::Underline));
        assert_eq!(h.pos_kind, Some(PosKind::PdfRect));
        assert_eq!(
            h.pos0.as_deref(),
            Some("p3:u:72,712,300.5,712,72,700,300.5,700,72,700,150,700,72,688,150,688")
        );
        assert_eq!(h.made_at.as_deref(), Some("2026-05-02 11:15:00"));
    }

    #[test]
    fn a_note_marks_no_words_an_epub_place_is_its_cfi_and_a_drawing_is_no_highlight() {
        let note = highlight_of(
            "NOTE2345",
            &json!({"annotationType": "note", "annotationComment": "see chapter 2",
                    "annotationPosition": "{\"type\":\"FragmentSelector\",\"value\":\"epubcfi(/6/4!/4/2/1:0)\"}"}),
        )
        .unwrap();
        assert_eq!(note.text, "");
        assert!(!note.text_unavailable);
        assert_eq!(note.mark, Some(HighlightMark::Note));
        assert_eq!(note.pos_kind, Some(PosKind::EpubCfi));
        assert_eq!(note.pos0.as_deref(), Some("epubcfi(/6/4!/4/2/1:0)"));
        assert_eq!(note.page, None);

        let wordless = highlight_of(
            "NOTE2345",
            &json!({"annotationType": "highlight", "annotationPosition": "not json",
                    "annotationColor": "yellow"}),
        )
        .unwrap();
        assert!(wordless.text_unavailable);
        assert_eq!(wordless.color, None);
        assert_eq!((wordless.pos_kind, wordless.pos0), (None, None));

        for kind in ["image", "ink", "somethingNew"] {
            assert!(highlight_of("NOTE2345", &json!({"annotationType": kind})).is_none());
        }
    }

    #[test]
    fn a_position_is_bounded_where_it_is_read() {
        let rects: Vec<[f64; 4]> = (0..10_000).map(|i| [0.0, f64::from(i), 1.0, 2.0]).collect();
        let (page, _, pos0) = place_of(&json!({"pageIndex": 0, "rects": rects}), 'h');
        assert_eq!(page, Some(1));
        assert!(pos0.unwrap().len() <= 24 * 1024);
        for index in [json!(-1), json!(1.5), json!(u64::MAX), json!("3")] {
            assert_eq!(place_of(&json!({"pageIndex": index}), 'h').0, None);
        }
        let long = format!("epubcfi({})", "/4".repeat(1000));
        assert_eq!(place_of(&json!({"value": long}), 'h').2, None);
    }

    #[test]
    fn an_item_without_a_key_version_or_type_is_not_kept() {
        assert!(
            row_of(&json!({"key": "ABCD2345", "version": 3, "data": {"itemType": "book"}}))
                .is_some()
        );
        for bad in [
            json!({"key": "ABC", "version": 3, "data": {"itemType": "book"}}),
            json!({"key": "ABCD234!", "version": 3, "data": {"itemType": "book"}}),
            json!({"key": "ABCD2345", "data": {"itemType": "book"}}),
            json!({"key": "ABCD2345", "version": 3, "data": {}}),
            json!({"key": "ABCD2345", "version": 3}),
            json!("not an item"),
        ] {
            assert!(row_of(&bad).is_none(), "{bad}");
        }
        let child = row_of(&json!({"key": "abcd2345", "version": 3,
            "data": {"itemType": "annotation", "parentItem": "efgh6789"}}))
        .unwrap();
        assert_eq!(
            (child.key.as_str(), child.parent_key.as_deref()),
            ("ABCD2345", Some("EFGH6789"))
        );
    }
}
