//! Zotero's local API, read only: the reader's own library as Zotero 7 serves it to other
//! applications on this computer once the reader allows it. Each read lists every item with its
//! version and fetches those newer than what was kept, a bounded number a read, so a large change
//! is read over several reads, each going on from what the last kept. Zotero owns what it holds:
//! each work's details, its Zotero identifier and its annotations' words, note and colour are
//! refreshed toward Zotero on every read, a value the reader gave here stays, and nothing is
//! written back. An annotation Zotero puts in its trash, or that a whole listing no longer names,
//! loses its highlight here, unless the highlight carries the reader's own work.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use serde_json::Value;

use crate::Engine;
use crate::book::{Book, normalize_isbn};
use crate::diagnostic::Diagnostic;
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
/// The reader's own library, as the `zotero` identifier spells it where no number names it.
pub const LIBRARY: &str = "library";
/// Items asked for by key in one request: Zotero's web API answers at most 50 keys a request,
/// and its local one is asked no more.
const KEYS_PER_REQUEST: usize = 50;
/// Most items fetched in one read. A library that changed more is fetched over several reads,
/// each going on from what the last kept.
const MAX_ITEMS: usize = 100_000;
/// Most items one listing may name.
const MAX_LISTED: usize = 2_000_000;
/// Largest listing read: an item's key and version are some twenty bytes of it.
const MAX_LISTING_BYTES: usize = 96 * 1024 * 1024;
/// Largest answer read for one request of items.
const MAX_ANSWER_BYTES: usize = 32 * 1024 * 1024;
/// Largest item kept, as JSON of the fields read; a larger one is counted and left.
const MAX_ITEM_BYTES: usize = 1024 * 1024;
/// The fields of an item's `data` this module reads: only they are kept.
const USED_FIELDS: &[&str] = &[
    "itemType",
    "parentItem",
    "deleted",
    "title",
    "filename",
    "creators",
    "ISBN",
    "publisher",
    "university",
    "institution",
    "date",
    "language",
    "abstractNote",
    "numPages",
    "publicationTitle",
    "bookTitle",
    "proceedingsTitle",
    "encyclopediaTitle",
    "dictionaryTitle",
    "volume",
    "issue",
    "pages",
    "citationKey",
    "extra",
    "DOI",
    "url",
    "annotationType",
    "annotationText",
    "annotationComment",
    "annotationColor",
    "annotationPageLabel",
    "annotationPosition",
    "dateAdded",
];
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
    /// Whether every change was read. If not, the next read goes on from what this one kept.
    pub complete: bool,
    /// Items changed in Zotero that this read left to the next.
    pub left: usize,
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
    /// Highlights removed because Zotero put their annotation in its trash or no longer has it.
    pub removed: usize,
    /// Highlights of such annotations kept because they carry the reader's own work.
    pub kept: usize,
    /// Works whose citation key this library cannot hold, as `(Zotero key, citation key)`.
    pub refused_keys: Vec<(String, String)>,
    /// What to say of the books in Recently deleted a read wrote to.
    pub diagnostics: Vec<Diagnostic>,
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

/// The `zotero` identifier of the item `key` of the reader's own library that names no number.
/// An annotation's highlight is always known by it, so a library read before and after it is
/// signed in to zotero.org, or on two computers, gives each annotation one highlight.
fn own_id(key: &str) -> String {
    format!("{LIBRARY}/items/{key}")
}

/// The `zotero` identifier of the work `key` of the library `scope` names (`users/<id>`), or of
/// the library that names no number.
fn work_id(scope: Option<&str>, key: &str) -> String {
    match scope {
        Some(scope) => format!("{scope}/items/{key}"),
        None => own_id(key),
    }
}

/// The library an item is of, where zotero.org numbers it: `users/<id>`.
fn scope_of(item: &Value) -> Option<String> {
    let library = item.get("library")?;
    if library.get("type")?.as_str()? != "user" {
        return None;
    }
    let id = library.get("id")?.as_u64()?;
    (id > 0).then(|| format!("users/{id}"))
}

/// Whether Zotero has the item in its trash.
fn trashed(data: &Value) -> bool {
    match data.get("deleted") {
        Some(Value::Bool(b)) => *b,
        Some(v) => v.as_i64() == Some(1),
        None => false,
    }
}

fn zotero_error(message: impl Into<String>) -> EngineError {
    EngineError::Other(format!("Zotero: {}", message.into()))
}

/// What one request of the library's items answered: its body, or `None` where that was larger
/// than `max`; and the library's version.
async fn get(
    client: &reqwest::Client,
    base: &str,
    query: &[(&str, &str)],
    max: usize,
) -> Result<(Option<Vec<u8>>, Option<i64>)> {
    let mut url = url::Url::parse(base).map_err(|e| zotero_error(format!("address: {e}")))?;
    url.path_segments_mut()
        .map_err(|()| zotero_error("the address cannot take a path"))?
        .pop_if_empty()
        .extend(["users", "0", "items"]);
    {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in query {
            pairs.append_pair(name, value);
        }
    }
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
    let version = resp
        .headers()
        .get("Last-Modified-Version")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok());
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? {
        if body.len() + chunk.len() > max {
            return Ok((None, version));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((Some(body), version))
}

/// Every item of the library, those in Zotero's trash too, with its version; whether the
/// listing named each well (only then does an item missing from it tell that Zotero has it no
/// more); and the library's version.
struct Listing {
    items: BTreeMap<String, i64>,
    whole: bool,
    version: Option<i64>,
}

async fn listing(client: &reqwest::Client, base: &str) -> Result<Listing> {
    let (body, version) = get(
        client,
        base,
        &[("format", "versions"), ("includeTrashed", "1")],
        MAX_LISTING_BYTES,
    )
    .await?;
    let too_large = || zotero_error("a library larger than one read lists");
    let body = body.ok_or_else(too_large)?;
    let listed: serde_json::Map<String, Value> = serde_json::from_slice(&body)
        .map_err(|e| zotero_error(format!("a listing of items that is not one: {e}")))?;
    if listed.len() > MAX_LISTED {
        return Err(too_large());
    }
    let mut items = BTreeMap::new();
    let mut whole = true;
    for (key, v) in &listed {
        match (valid_key(key), v.as_i64().filter(|v| *v >= 0)) {
            (Some(key), Some(v)) => {
                items.insert(key, v);
            }
            _ => whole = false,
        }
    }
    Ok(Listing {
        items,
        whole,
        version,
    })
}

/// The library the Zotero beside this computer reads as its own, where zotero.org numbers it:
/// `users/<id>` once it is signed in to zotero.org; `None` where it is not, or holds nothing.
async fn scope(client: &reqwest::Client, base: &str) -> Result<Option<String>> {
    let (body, _) = get(
        client,
        base,
        &[("limit", "1"), ("format", "json"), ("includeTrashed", "1")],
        MAX_ANSWER_BYTES,
    )
    .await?;
    let items: Vec<Value> = body
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    Ok(items.first().and_then(scope_of))
}

/// The items `keys` as Zotero has them now, those in its trash too; a key Zotero no longer has
/// is left out. `None` where the answer is larger than one is read.
async fn fetch(
    client: &reqwest::Client,
    base: &str,
    keys: &[String],
) -> Result<Option<Vec<Value>>> {
    let joined = keys.join(",");
    let limit = keys.len().to_string();
    let (body, _) = get(
        client,
        base,
        &[
            ("itemKey", &joined),
            ("includeTrashed", "1"),
            ("format", "json"),
            ("limit", &limit),
        ],
        MAX_ANSWER_BYTES,
    )
    .await?;
    body.map(|b| {
        serde_json::from_slice(&b)
            .map_err(|e| zotero_error(format!("an answer that is not a list of items: {e}")))
    })
    .transpose()
}

/// Whether an item is a work of its own, not a note, attachment or annotation under one.
fn is_work(row: &ZoteroRow) -> bool {
    row.parent_key.is_none() && !CHILD_TYPES.contains(&row.item_type.as_str())
}

/// A key as Zotero makes them, eight letters and digits, upper case.
fn valid_key(key: &str) -> Option<String> {
    (key.len() == 8 && key.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| key.to_ascii_uppercase())
}

/// An item's key.
fn item_key(v: &Value) -> Option<String> {
    valid_key(v.get("key")?.as_str()?)
}

/// The row an item is kept as, of the fields read; `None` for an item with no key, version,
/// type or data.
fn row_of(v: &Value) -> Option<ZoteroRow> {
    let key = item_key(v)?;
    let version = v.get("version")?.as_i64()?;
    let data = v.get("data")?.as_object()?;
    let item_type = bounded(data.get("itemType")?.as_str()?, MAX_NUMBER_BYTES)?;
    let parent_key = data
        .get("parentItem")
        .and_then(Value::as_str)
        .and_then(valid_key);
    let used: serde_json::Map<String, Value> = USED_FIELDS
        .iter()
        .filter_map(|f| Some(((*f).to_string(), data.get(*f)?.clone())))
        .collect();
    Some(ZoteroRow {
        key,
        version,
        item_type,
        parent_key,
        data: Value::Object(used).to_string(),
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

/// What an attachment of its own says of the work it is: its title, else its file's name.
fn attachment_work(data: &Value) -> Work {
    let title = text(data, "title", MAX_TITLE_BYTES).or_else(|| {
        text(data, "filename", MAX_TITLE_BYTES).and_then(|f| {
            std::path::Path::new(&f)
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| bounded(s, MAX_TITLE_BYTES))
        })
    });
    Work {
        book: Book {
            title,
            ..Default::default()
        },
        fields: Vec::new(),
        related: related_of(data),
    }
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

/// The works and annotations one read fetched.
#[derive(Default)]
struct Fetched {
    works: Vec<String>,
    attachments: Vec<String>,
    /// Attachments of no work: each is a work of its own once annotations hang under it.
    alone: Vec<String>,
    annotations: Vec<String>,
}

impl Engine {
    /// Lists the reader's own Zotero library, fetches what changed since what this device kept
    /// (at most [`MAX_ITEMS`] a read; the next read goes on from there), and places each work
    /// fetched now, each an earlier read could not place, and each kept before this Zotero was
    /// signed in to zotero.org, on a book with its annotations as highlights. A work lands on
    /// the book holding its `zotero` identifier, else its ISBN, else the book its title and
    /// authors surely name, a book in Recently deleted too, where it stays; where books are only
    /// near it nothing is made, unless `new`. An annotation in Zotero's trash, or one a whole
    /// listing no longer names, loses its highlight unless that carries the reader's work.
    pub async fn read_zotero(&self, options: &ZoteroOptions) -> Result<ZoteroReport> {
        let base = options.base.as_deref().unwrap_or(DEFAULT_BASE);
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(reqwest::Error::without_url)?;
        let mut report = ZoteroReport::default();
        let scope = scope(&client, base).await?;
        let listed = listing(&client, base).await?;
        let kept = self.storage.zotero_versions(LIBRARY, MAX_LISTED).await?;
        let wanted: Vec<String> = listed
            .items
            .iter()
            .filter(|(key, version)| kept.get(*key).is_none_or(|k| k < *version))
            .map(|(key, _)| key.clone())
            .collect();
        report.left = wanted.len().saturating_sub(MAX_ITEMS);
        let fetched = self
            .fetch_into_kept(
                &client,
                base,
                &wanted[..wanted.len().min(MAX_ITEMS)],
                &mut report,
            )
            .await?;
        report.complete = report.left == 0 && listed.whole;
        if report.complete
            && let Some(v) = listed.version
        {
            self.storage.set_zotero_version(LIBRARY, v).await?;
        }
        if listed.whole {
            self.forget_unlisted(&kept, &listed, &mut report).await?;
        }

        let mut touched: BTreeMap<i64, bool> = BTreeMap::new();
        let placing = self
            .to_place(fetched.works, fetched.alone, scope.as_deref())
            .await?;
        let mut works: BTreeSet<String> = BTreeSet::new();
        let mut placed: Vec<String> = Vec::new();
        for key in placing {
            if !works.insert(key.clone()) {
                continue;
            }
            let Some(row) = self.storage.zotero_item(LIBRARY, &key).await? else {
                continue;
            };
            let data: Value = serde_json::from_str(&row.data)?;
            if trashed(&data) {
                continue;
            }
            let work = if row.item_type == "attachment" {
                attachment_work(&data)
            } else {
                work_of(&data)
            };
            let place = Place {
                key: &key,
                scope: scope.as_deref(),
                new: options.new,
                chosen: None,
            };
            let outcome = self.place_work(&place, &work, &mut report).await?;
            match outcome {
                ZoteroOutcome::Created { book_id } | ZoteroOutcome::Matched { book_id, .. } => {
                    touched.entry(book_id).or_default();
                    placed.push(key.clone());
                }
                ZoteroOutcome::Unmatched { .. } => {}
            }
            report.works.push(ZoteroWork {
                key,
                title: work.book.title,
                outcome,
            });
        }
        let mut annotations = fetched.annotations;
        for attachment in &fetched.attachments {
            annotations.extend(self.annotations_of(attachment).await?);
        }
        self.bring_annotations(
            &placed,
            annotations,
            scope.as_deref(),
            &mut report,
            &mut touched,
        )
        .await?;
        report.annotations_waiting = self
            .storage
            .zotero_waiting(LIBRARY, scope.as_deref())
            .await?;
        for (book_id, added) in touched {
            if let Some(said) = self.pulled_into(book_id, added, false).await? {
                report.diagnostics.push(said);
            }
        }
        Ok(report)
    }

    /// Forgets what this device kept of the items a whole listing no longer names; an
    /// annotation among them loses its highlight as one in Zotero's trash does.
    async fn forget_unlisted(
        &self,
        kept: &HashMap<String, i64>,
        listed: &Listing,
        report: &mut ZoteroReport,
    ) -> Result<()> {
        let gone: Vec<String> = kept
            .keys()
            .filter(|k| !listed.items.contains_key(*k))
            .cloned()
            .collect();
        for key in &gone {
            if self
                .storage
                .zotero_item(LIBRARY, key)
                .await?
                .is_some_and(|row| row.item_type == "annotation")
            {
                self.highlight_gone(key, report).await?;
            }
        }
        self.storage.forget_zotero_items(LIBRARY, &gone).await
    }

    /// The works to place in this read: those fetched, the attachments of no work fetched that
    /// were placed before, those an earlier read could not place, and those kept before this
    /// Zotero was signed in.
    async fn to_place(
        &self,
        works: Vec<String>,
        alone: Vec<String>,
        scope: Option<&str>,
    ) -> Result<Vec<String>> {
        let mut placing = works;
        // An attachment of no work not placed yet is among the unplaced once annotations hang
        // under it.
        for key in alone {
            if self
                .storage
                .book_holding_zotero_key(&key, scope)
                .await?
                .is_some()
            {
                placing.push(key);
            }
        }
        placing.extend(
            self.storage
                .zotero_unplaced(LIBRARY, scope, MAX_ITEMS)
                .await?,
        );
        if let Some(scope) = scope {
            placing.extend(
                self.storage
                    .zotero_unscoped(LIBRARY, scope, MAX_ITEMS)
                    .await?,
            );
        }
        Ok(placing)
    }

    /// Fetches the items `keys`, keeps each at the version Zotero gave with it, and follows
    /// Zotero's trash for the annotations among them. What was fetched is returned.
    async fn fetch_into_kept(
        &self,
        client: &reqwest::Client,
        base: &str,
        keys: &[String],
        report: &mut ZoteroReport,
    ) -> Result<Fetched> {
        let mut fetched = Fetched::default();
        for batch in keys.chunks(KEYS_PER_REQUEST) {
            let items = match fetch(client, base, batch).await? {
                Some(items) => items,
                None => {
                    // One of them is too large to read: each is asked for alone.
                    let mut items = Vec::new();
                    for key in batch {
                        match fetch(client, base, std::slice::from_ref(key)).await? {
                            Some(one) => items.extend(one),
                            None => report.items_too_large += 1,
                        }
                    }
                    items
                }
            };
            let mut rows = Vec::new();
            for item in items.iter().take(batch.len()) {
                let Some(row) = row_of(item) else { continue };
                if row.data.len() > MAX_ITEM_BYTES {
                    report.items_too_large += 1;
                    continue;
                }
                rows.push(row);
            }
            self.storage.put_zotero_items(LIBRARY, &rows).await?;
            report.read += rows.len();
            for row in rows {
                if row.item_type == "annotation" {
                    if row.data.contains("\"deleted\"")
                        && trashed(&serde_json::from_str(&row.data)?)
                    {
                        self.highlight_gone(&row.key, report).await?;
                    } else {
                        fetched.annotations.push(row.key);
                    }
                } else if row.item_type == "attachment" {
                    if row.parent_key.is_none() {
                        fetched.alone.push(row.key.clone());
                    }
                    fetched.attachments.push(row.key);
                } else if is_work(&row) {
                    fetched.works.push(row.key);
                }
            }
        }
        Ok(fetched)
    }

    /// Removes the highlight of the annotation `key`, which Zotero put in its trash or no longer
    /// has, unless it carries the reader's work.
    async fn highlight_gone(&self, key: &str, report: &mut ZoteroReport) -> Result<()> {
        for id in self.storage.zotero_highlights(&own_id(key)).await? {
            if self.storage.imported_highlight_kept(id).await? {
                report.kept += 1;
            } else if self.storage.remove_imported_highlight_row(id).await? {
                report.removed += 1;
            }
        }
        Ok(())
    }

    /// The keys of the annotations kept under the attachment `attachment`.
    async fn annotations_of(&self, attachment: &str) -> Result<Vec<String>> {
        self.storage
            .zotero_children(LIBRARY, attachment, "annotation", MAX_CHILDREN)
            .await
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
            .filter(|row| {
                is_work(row) || (row.item_type == "attachment" && row.parent_key.is_none())
            })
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
        let work = if row.item_type == "attachment" {
            attachment_work(&data)
        } else {
            work_of(&data)
        };
        let mut report = ZoteroReport {
            complete: true,
            ..Default::default()
        };
        let place = Place {
            key: &key,
            scope: None,
            new: false,
            chosen: Some(book_id),
        };
        let outcome = self.place_work(&place, &work, &mut report).await?;
        report.works.push(ZoteroWork {
            key: key.clone(),
            title: work.book.title.clone(),
            outcome,
        });
        let mut touched = BTreeMap::new();
        self.bring_annotations(&[key], Vec::new(), None, &mut report, &mut touched)
            .await?;
        report.annotations_waiting = self.storage.zotero_waiting(LIBRARY, None).await?;
        Ok(report)
    }

    /// Writes as highlights `annotations` and those kept under the attachments of the works
    /// `placed` (the work itself where it is an attachment), each on the book of its work.
    /// `touched` gains each book written to, and whether a highlight was new or changed there.
    async fn bring_annotations(
        &self,
        placed: &[String],
        mut annotations: Vec<String>,
        scope: Option<&str>,
        report: &mut ZoteroReport,
        touched: &mut BTreeMap<i64, bool>,
    ) -> Result<()> {
        for key in placed {
            annotations.extend(self.annotations_of(key).await?);
            for attachment in self
                .storage
                .zotero_children(LIBRARY, key, "attachment", MAX_CHILDREN)
                .await?
            {
                annotations.extend(self.annotations_of(&attachment).await?);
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
            if trashed(&data) {
                continue;
            }
            let Some(h) = highlight_of(&a.key, &data) else {
                report.annotations_left += 1;
                continue;
            };
            let Some(book_id) = self.book_of_annotation(&a, scope).await? else {
                continue;
            };
            let added = match self.storage.upsert_imported_highlight(book_id, &h).await {
                Ok(ImportedOutcome::Inserted(_)) => {
                    report.highlights.inserted += 1;
                    true
                }
                Ok(ImportedOutcome::Updated(_)) => {
                    report.highlights.updated += 1;
                    true
                }
                Ok(ImportedOutcome::Unchanged(_)) => {
                    report.highlights.unchanged += 1;
                    false
                }
                Err(EngineError::InvalidInput(_)) => {
                    report.highlights.unparsed += 1;
                    false
                }
                Err(e) => return Err(e),
            };
            *touched.entry(book_id).or_default() |= added;
        }
        Ok(())
    }

    /// The book of the work an annotation hangs under: its attachment's work, or the attachment
    /// itself where it stands alone; in the library or in Recently deleted.
    async fn book_of_annotation(
        &self,
        annotation: &ZoteroRow,
        scope: Option<&str>,
    ) -> Result<Option<i64>> {
        let Some(attachment) = &annotation.parent_key else {
            return Ok(None);
        };
        let Some(attachment) = self.storage.zotero_item(LIBRARY, attachment).await? else {
            return Ok(None);
        };
        let work = attachment.parent_key.as_deref().unwrap_or(&attachment.key);
        self.storage.book_holding_zotero_key(work, scope).await
    }

    /// Writes `work` onto the book the reader chose, else onto the book it lands on; `Unmatched`
    /// where books are only near it, unless `new`.
    async fn place_work(
        &self,
        place: &Place<'_>,
        work: &Work,
        report: &mut ZoteroReport,
    ) -> Result<ZoteroOutcome> {
        let key = place.key;
        let id = work_id(place.scope, key);
        let mut onto = match place.chosen {
            Some(b) => Some((b, ZoteroMatch::Reader)),
            None => self
                .storage
                .book_holding_zotero_key(key, place.scope)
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
                if !candidates.is_empty() && !place.new {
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
        if written.skipped.iter().any(|f| f == crate::citekey::FIELD)
            && let Some((_, citekey)) = work.fields.iter().find(|(f, _)| f == crate::citekey::FIELD)
        {
            report.refused_keys.push((key.to_string(), citekey.clone()));
        }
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

/// Which work to place, and how.
struct Place<'a> {
    key: &'a str,
    /// The library the work is of, where zotero.org numbers it.
    scope: Option<&'a str>,
    /// Make a book even where books are near it.
    new: bool,
    /// The book the reader said it is.
    chosen: Option<i64>,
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
        let kept = row_of(&json!({"key": "ABCD2345", "version": 3, "data": {
            "itemType": "book", "title": "Middlemarch",
            "relations": {"dc:replaces": "x"}, "tags": [{"tag": "novel"}], "collections": ["C"]}}))
        .unwrap();
        assert_eq!(
            kept.data, r#"{"itemType":"book","title":"Middlemarch"}"#,
            "only the fields read are kept"
        );
    }
}
