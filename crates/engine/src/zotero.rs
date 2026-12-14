//! Zotero's local API, read only: the reader's own library as Zotero 7 and later serve it to
//! other applications on this computer once the reader allows it.
//!
//! What a read takes in. It lists every item with its version, and Zotero's trash; from the
//! second read on, it also pages through what Zotero edited since the last read began, newest
//! first. Zotero 7 to 9 give an item the version zotero.org gave it, which an edit on this
//! computer leaves as it was until Zotero syncs, and which a Zotero never signed in keeps at 0:
//! such an edit is seen by its time. Zotero 10 numbers its own edits, but not putting an item in
//! its trash or taking it out: that is seen in the trash's listing. An item new, at another
//! version than the one kept, in or out of the trash unlike before, or edited, is fetched alone,
//! or by paging through the whole library where that asks less; never by naming keys in one
//! request, which Zotero 9 and later answer with the children of the items named too. At most
//! [`MAX_ITEMS`] items are taken in a read, and the next goes on from there.
//!
//! Zotero owns what it holds: each work's details, its Zotero identifier and its annotations'
//! words, note and colour are refreshed toward Zotero on every read, a value the reader gave here
//! stays, and nothing is written back.
//!
//! What a read removes: as with Apple Books, only what Zotero itself marks deleted. An annotation
//! Zotero has in its trash loses its highlight, unless the highlight carries the reader's own
//! work. Nothing is taken as deleted because Zotero no longer lists it, so an annotation deleted
//! in Zotero's reader (which deletes at once, past the trash), or emptied from the trash before
//! any read saw it there, keeps its highlight; and a work in the trash keeps its book.
//!
//! Which Zotero: the versions kept are of one Zotero, named by its `Zotero-Server-ID` (Zotero 10
//! and later) and the zotero.org library it is signed in to. Where either changes, or the
//! library's version goes back, every item is fetched and placed again, and nothing is taken as
//! deleted. Every request after the first names the installation the read began with, and one
//! answered by another stops the read. A highlight is known by its annotation's key in its
//! library: the zotero.org library, else the installation, else the name this device gave the
//! Zotero it reads. One Zotero read runs at a time in a library; another waits for it.
//!
//! Where a work's book is folded into another, by the reader or by sync, the work follows it,
//! and so do its highlights; where a PDF moves to another work, its highlights move with it.
//!
//! What a read that stops part way loses: nothing. An item is kept unfinished from when it is
//! taken until its work is placed and its highlight written, and is fetched again until it is
//! done with; the time edits are looked for from moves on only once a read took in every change.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::TryLockError;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use time::format_description::well_known::Rfc3339;

use crate::Engine;
use crate::book::{Book, isbn10_to_13, normalize_isbn};
use crate::diagnostic::Diagnostic;
use crate::error::{EngineError, Result};
use crate::highlight_origin::{
    HighlightImportSummary, HighlightMark, HighlightOrigin, ImportedHighlight, ImportedOutcome,
    PosKind,
};
use crate::identifiers;
use crate::koreader::MatchCandidate;
use crate::matching::{Prepared, Query, TitleIndex};
use crate::providers::{RELATION_SUFFIX, bounded, normalize_language};
use crate::storage::item_records::RecordWrite;
use crate::storage::zotero::{
    UNFINISHED, WrittenAt, ZoteroKept, ZoteroSource, ZoteroWritten, name_strength, new_here,
};
use crate::storage::{CHILD_TYPES, Chunk, Source, Storage, ZoteroRow};

/// Where Zotero serves its local API.
pub const DEFAULT_BASE: &str = "http://127.0.0.1:23119/api";
/// The reader's own library, as the `zotero` identifier spells it where no number names it.
pub const LIBRARY: &str = "library";
/// Items asked for in one page.
const PAGE: usize = 100;
/// Most items taken in one read. A library that changed more is read over several reads, each
/// going on from what the last kept.
const MAX_ITEMS: usize = 100_000;
/// Most items one listing may name.
const MAX_LISTED: usize = 2_000_000;
/// Largest listing read: an item's key and version are some twenty bytes of it.
const MAX_LISTING_BYTES: usize = 96 * 1024 * 1024;
/// Largest answer read for one request of items.
const MAX_ANSWER_BYTES: usize = 32 * 1024 * 1024;
/// Largest item kept, as JSON of the fields read; a larger one is counted and left.
const MAX_ITEM_BYTES: usize = 1024 * 1024;
/// The fields of an item's `data` this module reads: only they are kept. Not `dateModified`: an
/// item Zotero touched without changing is the same item.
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
/// How long before the newest edit the last read began with the next read looks: an edit Zotero
/// was still saving as that read began bears a time a little before it.
const LOOK_BACK: i64 = 10 * 60;
/// Most books whose titles are near a work's that are looked at more closely.
const MAX_NEAR: usize = 64;
/// Most items a whole-library page scan did not bring that are asked for alone afterwards.
const MAX_ASKED_AFTER: usize = 1_000;
/// Longest `Zotero-Server-ID` read, and `Link` header looked at.
const MAX_SERVER_ID_BYTES: usize = 128;
const MAX_LINK_BYTES: usize = 4096;
/// Most runs of digits looked at in a date.
const MAX_DATE_PARTS: usize = 16;
/// Longest wait for one page.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How often a read waiting for another process's read looks again.
const TURN_POLL: Duration = Duration::from_millis(200);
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
    /// Items Zotero gave this read that were new or changed, or that an earlier read took and
    /// had not done with.
    pub read: usize,
    /// Items Zotero listed, those in its trash too.
    pub listed: usize,
    /// Whether every change was taken in. If not, the next read goes on from what this one kept.
    pub complete: bool,
    /// Items changed in Zotero that this read left to the next.
    pub left: usize,
    /// Items listed that did not come when asked for, deleted since: the next read asks again.
    pub missing: usize,
    /// Items Zotero named in a form not read.
    pub unreadable: usize,
    /// Zotero's items changed while the read paged through its edits, so one may have been
    /// passed over: the next read looks again.
    pub unsteady: bool,
    /// What stopped the read part way, where something did. What it took is kept, and the next
    /// read goes on from there.
    pub stopped: Option<String>,
    /// How the Zotero read differs from the one read before, where it does: every item is then
    /// fetched and placed again, and nothing is taken as deleted.
    pub changed: Option<ZoteroChange>,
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
    /// Highlights removed because Zotero put their annotation in its trash.
    pub removed: usize,
    /// Highlights of such annotations kept because they carry the reader's own work.
    pub kept: usize,
    /// Works whose book the reader removed for good: left without one until Zotero changes them.
    pub passed_over: usize,
    /// Works whose citation key this library cannot hold, as `(Zotero key, citation key)`.
    pub refused_keys: Vec<(String, String)>,
    /// What to say of the books in Recently deleted a read wrote to.
    pub diagnostics: Vec<Diagnostic>,
}

/// How the Zotero read differs from the one read before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoteroChange {
    /// Another installation of Zotero, or one numbering its items anew, as Zotero 10 does once
    /// after an update.
    Installation,
    /// Signed in to another zotero.org library, or signed in or out (`None`).
    Library {
        was: Option<String>,
        now: Option<String>,
    },
    /// The library is at an earlier version than at the last read: a backup put back, or the
    /// library set up again.
    Earlier,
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
    /// The book it was placed on before, or the book holding its zotero.org name.
    Identifier,
    /// The book its PDF was placed on while the PDF stood alone.
    Attachment,
    Isbn,
    Title,
    /// The book holding its DOI or arXiv id, which the book made for it was joined into.
    Joined,
}

/// The `zotero` identifier of the item `key` of the reader's own library that names no number.
fn own_id(key: &str) -> String {
    format!("{LIBRARY}/items/{key}")
}

/// The `zotero` identifier of the item `key` of the zotero.org library `scope` (`users/<id>`).
fn work_id(scope: &str, key: &str) -> String {
    format!("{scope}/items/{key}")
}

/// Whether a Zotero that names an annotation `own` takes as its own the highlight another device
/// renamed `theirs`: not where both name zotero.org libraries, and two of them.
fn follows(own: &str, theirs: &str) -> bool {
    let library = |name: &str| name.split_once("/items/").map(|(l, _)| l.to_string());
    name_strength(own) < 2 || name_strength(theirs) < 2 || library(own) == library(theirs)
}

/// The key of the work a kept annotation hangs under: its attachment's work, or the attachment
/// itself where it stands alone.
async fn annotation_work(st: &Storage, annotation: &ZoteroRow) -> Result<Option<String>> {
    let Some(attachment) = &annotation.parent_key else {
        return Ok(None);
    };
    let Some(attachment) = st.zotero_item(LIBRARY, attachment).await? else {
        return Ok(None);
    };
    Ok(Some(attachment.parent_key.unwrap_or(attachment.key)))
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

/// The zotero.org library of the `alternate` link of a `Link` header, which Zotero sends while
/// it is signed in: `users/<id>`.
fn alternate_library(link: &str) -> Option<String> {
    if link.len() > MAX_LINK_BYTES {
        return None;
    }
    let part = link
        .split(',')
        .find(|part| part.contains("rel=\"alternate\""))?;
    let url = part.split_once('<')?.1.split_once('>')?.0;
    let path = url.split(['?', '#']).next()?;
    let segments: Vec<&str> = path.split('/').collect();
    segments.windows(2).find_map(|w| {
        let id = w[1].trim_start_matches('0');
        (w[0] == "users"
            && !w[1].is_empty()
            && w[1].bytes().all(|b| b.is_ascii_digit())
            && (1..=20).contains(&id.len()))
        .then(|| format!("users/{id}"))
    })
}

/// Whether Zotero has the item in its trash.
fn trashed(data: &Value) -> bool {
    match data.get("deleted") {
        Some(Value::Bool(b)) => *b,
        Some(v) => v.as_i64() == Some(1),
        None => false,
    }
}

/// When Zotero last edited an item, by its clock, as unix seconds.
fn edited_at(item: &Value) -> Option<i64> {
    let raw = item.get("data")?.get("dateModified")?.as_str()?;
    time::OffsetDateTime::parse(raw.trim(), &Rfc3339)
        .ok()
        .map(time::OffsetDateTime::unix_timestamp)
}

/// Whether Zotero's trash holds the kept item `k` otherwise than it was kept: it was kept in the
/// trash and is out of it, or is in it while neither it nor an item above it was kept there.
fn trash_moved(
    key: &str,
    k: &ZoteroKept,
    kept: &HashMap<String, ZoteroKept>,
    trash: &BTreeMap<String, i64>,
) -> bool {
    let in_trash = trash.contains_key(key);
    if k.trashed || !in_trash {
        return k.trashed && !in_trash;
    }
    let mut above = k.parent_key.as_deref();
    for _ in 0..2 {
        let Some(item) = above.and_then(|p| kept.get(p)) else {
            break;
        };
        if item.trashed {
            return false;
        }
        above = item.parent_key.as_deref();
    }
    true
}

fn zotero_error(message: impl Into<String>) -> EngineError {
    EngineError::Other(format!("Zotero: {}", message.into()))
}

fn no_api() -> EngineError {
    zotero_error("this Zotero has no local API; Zotero 7 or later has one")
}

/// What one request of the local API answered.
struct Answer {
    /// The body; `None` where it was larger than asked.
    body: Option<Vec<u8>>,
    /// `Last-Modified-Version`: the library's version, or one item's.
    version: Option<i64>,
    /// `Total-Results`: how many items the request names, before `start` and `limit`.
    total: Option<usize>,
    /// `Zotero-Server-ID`, which Zotero 10 and later send.
    server: Option<String>,
    /// The zotero.org library of the `alternate` link.
    scope: Option<String>,
}

/// The local API of the Zotero a read asks.
struct Api {
    client: reqwest::Client,
    base: String,
    /// The `Zotero-Server-ID` the read began with, sent with every request after the first, as
    /// Zotero asks: another installation answering in its place refuses with 412.
    server: Option<String>,
}

/// One request of the reader's own items, `path` below them; `None` where Zotero has nothing
/// there.
async fn get(
    api: &Api,
    path: &[&str],
    query: &[(&str, &str)],
    max: usize,
) -> Result<Option<Answer>> {
    let mut url = url::Url::parse(&api.base).map_err(|e| zotero_error(format!("address: {e}")))?;
    url.path_segments_mut()
        .map_err(|()| zotero_error("the address cannot take a path"))?
        .pop_if_empty()
        .extend(["users", "0", "items"])
        .extend(path);
    {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in query {
            pairs.append_pair(name, value);
        }
    }
    let mut request = api.client.get(url).header("Zotero-API-Version", "3");
    if let Some(server) = &api.server {
        request = request.header("Zotero-Server-ID", server);
    }
    let mut resp = request.send().await.map_err(reqwest::Error::without_url)?;
    match resp.status() {
        reqwest::StatusCode::PRECONDITION_FAILED => {
            return Err(zotero_error(
                "Zotero answers as another installation than the one this read began with; \
                 the next read reads it whole",
            ));
        }
        reqwest::StatusCode::FORBIDDEN => {
            return Err(zotero_error(
                "its local API is off; in Zotero's settings, under Advanced, allow other \
                 applications on this computer to communicate with Zotero",
            ));
        }
        reqwest::StatusCode::NOT_FOUND => return Ok(None),
        s if !s.is_success() => return Err(zotero_error(format!("HTTP {s}"))),
        _ => {}
    }
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .map(str::to_string)
    };
    let version = header("Last-Modified-Version").and_then(|v| v.parse::<i64>().ok());
    let total = header("Total-Results").and_then(|v| v.parse::<usize>().ok());
    let server = header("Zotero-Server-ID").filter(|s| {
        !s.is_empty() && s.len() <= MAX_SERVER_ID_BYTES && s.bytes().all(|b| b.is_ascii_graphic())
    });
    let scope = header("Link").as_deref().and_then(alternate_library);
    let mut body: Vec<u8> = Vec::new();
    let mut whole = true;
    while let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? {
        if body.len() + chunk.len() > max {
            whole = false;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(Answer {
        body: whole.then_some(body),
        version,
        total,
        server,
        scope,
    }))
}

fn items_of(body: &[u8]) -> Result<Vec<Value>> {
    serde_json::from_slice(body)
        .map_err(|e| zotero_error(format!("an answer that is not a list of items: {e}")))
}

/// What Zotero says of itself as a read begins.
struct Probe {
    server: Option<String>,
    /// The zotero.org library it is signed in to.
    scope: Option<String>,
    /// The library's version.
    version: Option<i64>,
    /// When Zotero made its newest edit, by its clock.
    newest: Option<i64>,
}

async fn probe(api: &Api) -> Result<Probe> {
    let answer = get(
        api,
        &[],
        &[
            ("format", "json"),
            ("includeTrashed", "1"),
            ("sort", "dateModified"),
            ("direction", "desc"),
            ("limit", "1"),
        ],
        MAX_ANSWER_BYTES,
    )
    .await?
    .ok_or_else(no_api)?;
    let items = match &answer.body {
        Some(body) => items_of(body)?,
        None => Vec::new(),
    };
    let first = items.first();
    Ok(Probe {
        server: answer.server,
        scope: answer.scope.or_else(|| first.and_then(scope_of)),
        version: answer.version,
        newest: first.and_then(edited_at),
    })
}

/// Items with their versions, from a listing; and how many entries named no item as Zotero
/// names them.
struct Listing {
    items: BTreeMap<String, i64>,
    unreadable: usize,
}

/// Every item of the library, those in Zotero's trash too; or with `trash`, those in the trash
/// and the items under them.
async fn listing(api: &Api, trash: bool) -> Result<Listing> {
    let (path, query): (&[&str], &[(&str, &str)]) = if trash {
        (&["trash"], &[("format", "versions")])
    } else {
        (&[], &[("format", "versions"), ("includeTrashed", "1")])
    };
    let answer = get(api, path, query, MAX_LISTING_BYTES)
        .await?
        .ok_or_else(no_api)?;
    let too_large = || zotero_error("a library larger than one read lists");
    let body = answer.body.ok_or_else(too_large)?;
    let listed: serde_json::Map<String, Value> = serde_json::from_slice(&body)
        .map_err(|e| zotero_error(format!("a listing of items that is not one: {e}")))?;
    if listed.len() > MAX_LISTED {
        return Err(too_large());
    }
    let mut items = BTreeMap::new();
    let mut unreadable = 0;
    for (key, v) in &listed {
        match (valid_key(key), v.as_i64().filter(|v| *v >= 0)) {
            (Some(key), Some(v)) => {
                items.insert(key, v);
            }
            _ => unreadable += 1,
        }
    }
    Ok(Listing { items, unreadable })
}

/// Pages through every item of the library, those in Zotero's trash too, in the order `sort`
/// and `direction` give. Each page starts where the items of the last one end, however many it
/// held, and paging ends at an empty page: Zotero's `Total-Results` only says whether the
/// library changed between pages.
struct Pager {
    sort: &'static str,
    direction: &'static str,
    next: usize,
    total: Option<usize>,
    /// The number of items changed between pages: an item may have moved past the page read.
    unsteady: bool,
    done: bool,
    /// Paging ended at an empty page, past the last item.
    exhausted: bool,
}

impl Pager {
    fn new(sort: &'static str, direction: &'static str) -> Self {
        Pager {
            sort,
            direction,
            next: 0,
            total: None,
            unsteady: false,
            done: false,
            exhausted: false,
        }
    }

    /// The next page's items; `None` once every item was given. An item too large to read is
    /// counted in `too_large` and left out.
    async fn next(&mut self, api: &Api, too_large: &mut usize) -> Result<Option<Vec<Value>>> {
        while !self.done {
            let start = self.next;
            let (items, total, taken) = match self.page(api, start, PAGE).await? {
                Some((items, total)) => {
                    let taken = items.len().min(PAGE);
                    (items, total, taken)
                }
                None => {
                    // One of them is too large to read: each is asked for alone.
                    let mut items = Vec::new();
                    let mut total = None;
                    let mut taken = 0;
                    for at in start..start + PAGE {
                        match self.page(api, at, 1).await? {
                            Some((one, t)) => {
                                total = t.or(total);
                                if one.is_empty() {
                                    break;
                                }
                                items.extend(one.into_iter().take(1));
                            }
                            None => *too_large += 1,
                        }
                        taken += 1;
                    }
                    (items, total, taken)
                }
            };
            match (self.total, total) {
                (Some(was), Some(now)) if was != now => self.unsteady = true,
                (None, now) => self.total = now,
                _ => {}
            }
            self.next = start + taken;
            self.exhausted = taken == 0;
            if self.exhausted || self.next >= MAX_LISTED {
                self.done = true;
            }
            if !items.is_empty() {
                return Ok(Some(items));
            }
        }
        Ok(None)
    }

    async fn page(
        &self,
        api: &Api,
        start: usize,
        limit: usize,
    ) -> Result<Option<(Vec<Value>, Option<usize>)>> {
        let (start, limit) = (start.to_string(), limit.to_string());
        let answer = get(
            api,
            &[],
            &[
                ("format", "json"),
                ("includeTrashed", "1"),
                ("sort", self.sort),
                ("direction", self.direction),
                ("start", &start),
                ("limit", &limit),
            ],
            MAX_ANSWER_BYTES,
        )
        .await?
        .ok_or_else(no_api)?;
        match answer.body {
            Some(body) => Ok(Some((items_of(&body)?, answer.total))),
            None => Ok(None),
        }
    }
}

/// What asking for one item by its key answered.
enum One {
    Item(Value),
    /// Zotero has it no more.
    Gone,
    TooLarge,
}

async fn one(api: &Api, key: &str) -> Result<One> {
    match get(api, &[key], &[("format", "json")], MAX_ANSWER_BYTES).await? {
        None => Ok(One::Gone),
        Some(Answer { body: None, .. }) => Ok(One::TooLarge),
        Some(Answer {
            body: Some(body), ..
        }) => serde_json::from_slice(&body)
            .map(One::Item)
            .map_err(|e| zotero_error(format!("an answer that is not an item: {e}"))),
    }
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
    let version = v.get("version")?.as_i64().filter(|v| *v >= 0)?;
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

/// The highlight an annotation of the library `library` ([`ZoteroSource::highlight_library`])
/// is; `None` for a kind no highlight holds.
fn highlight_of(library: &str, key: &str, data: &Value) -> Option<ImportedHighlight> {
    let (mark, tag) = mark_of(data.get("annotationType")?.as_str()?)?;
    let id = format!("{library}/items/{key}");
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

/// One Zotero read at a time in a library: two at once would each place the same new works.
/// Engines on one database share the turn in this process, and a lock on a file beside the
/// database holds it across processes.
pub(crate) struct Turn {
    here: Arc<tokio::sync::Mutex<()>>,
    beside: Option<PathBuf>,
}

/// A turn held; given up when dropped.
struct TurnHeld {
    _here: tokio::sync::OwnedMutexGuard<()>,
    _across: Option<std::fs::File>,
}

impl Turn {
    pub(crate) fn of(db_url: &str) -> Turn {
        type Turns = std::sync::Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>;
        static TURNS: OnceLock<Turns> = OnceLock::new();
        let file = db_url
            .strip_prefix("sqlite://")
            .or_else(|| db_url.strip_prefix("sqlite:"))
            .map(|p| p.split('?').next().unwrap_or(p))
            .filter(|p| !p.is_empty() && !p.contains(":memory:"))
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p)));
        let here = match &file {
            Some(f) => TURNS
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(f.clone())
                .or_default()
                .clone(),
            None => Arc::default(),
        };
        let beside = file.map(|f| {
            let mut name = f.into_os_string();
            name.push("-zotero");
            PathBuf::from(name)
        });
        Turn { here, beside }
    }

    async fn take(&self) -> Result<TurnHeld> {
        let here = self.here.clone().lock_owned().await;
        let across = match &self.beside {
            None => None,
            Some(path) => match std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)
            {
                Ok(file) => {
                    loop {
                        match file.try_lock() {
                            Ok(()) => break,
                            Err(TryLockError::WouldBlock) => tokio::time::sleep(TURN_POLL).await,
                            Err(TryLockError::Error(e)) => return Err(e.into()),
                        }
                    }
                    Some(file)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Zotero reads take turns in this process only");
                    None
                }
            },
        };
        Ok(TurnHeld {
            _here: here,
            _across: across,
        })
    }
}

/// What one read carries from step to step.
struct Reading {
    /// The zotero.org library the Zotero read is signed in to.
    scope: Option<String>,
    /// The library a highlight read now is known by ([`ZoteroSource::highlight_library`]).
    highlights: String,
    new: bool,
    report: ZoteroReport,
    /// What was taken and is not yet done with, by key.
    todo: BTreeMap<String, Todo>,
    /// Books written to, and whether a highlight was new or changed there.
    touched: BTreeMap<i64, bool>,
    /// The look through Zotero's edits stopped at [`MAX_ITEMS`] before it reached the last read.
    cut: bool,
    /// The books a work may be found on by its title, once one was looked for: those holding no
    /// Zotero item.
    titles: Option<TitleIndex>,
    /// What the writes of the chunk now open left for after its commit.
    after: AfterCommit,
}

/// What a read's writes leave for after their commit, when they are files: the books whose stored
/// files follow their titles, and the covers no book holds any longer.
#[derive(Default)]
struct AfterCommit {
    books: BTreeSet<i64>,
    covers: Vec<String>,
}

/// The chunk a read's writes are in ([`Chunk`]), with the units done in it and the items they
/// did.
struct Chunked {
    chunk: Chunk,
    units: usize,
    done: Vec<(String, i64)>,
    /// When the lock was last left free for [`LONG_PAUSE`].
    paused: Instant,
}

impl Chunked {
    fn st(&self) -> &Storage {
        self.chunk.storage()
    }
}

/// An item taken and not yet done with.
struct Todo {
    version: i64,
    item_type: String,
    parent_key: Option<String>,
}

impl Reading {
    fn new(scope: Option<String>, highlights: String, new: bool) -> Self {
        Reading {
            scope,
            highlights,
            new,
            report: ZoteroReport::default(),
            todo: BTreeMap::new(),
            touched: BTreeMap::new(),
            cut: false,
            titles: None,
            after: AfterCommit::default(),
        }
    }
}

/// Where a work lands.
enum Landing {
    On(i64, ZoteroMatch),
    New,
    /// Books are near it, and none is surely it.
    Near(Vec<MatchCandidate>),
    /// Its book is gone, folded into one no trail leads to, and books hold what names it: the
    /// reader says which, or reads with `new`, rather than a read making another.
    Waits(Vec<MatchCandidate>),
    /// The reader removed its book for good.
    PassedOver,
}

/// Items done with, kept so in batches.
const DONE_BATCH: usize = 500;
/// At most this many units of a read are committed in one chunk ([`Engine::done_with`]).
const CHUNK_UNITS: usize = 100;
/// A chunk commits once it has held the write lock this long, so other writers wait no longer.
const CHUNK_TIME: Duration = Duration::from_millis(200);
/// Between two chunks, the write lock is left free this long, which a writer that began to wait
/// for it lately takes: it tries again soon.
const CHUNK_PAUSE: Duration = Duration::from_millis(20);
/// At least once a second the lock is left free longer than a writer that has waited a while
/// sleeps between its tries (100 ms), so it waits no longer.
const LONG_PAUSE: Duration = Duration::from_millis(120);
const LONG_PAUSE_EVERY: Duration = Duration::from_secs(1);

impl Engine {
    /// Reads the reader's own Zotero library (the module's documentation says what a read takes
    /// in and what it removes), and places each work taken in now, and each an earlier read could
    /// not place, on a book with its annotations as highlights. Where books in the library are
    /// only near a work, nothing is made, unless `new`. A read that cannot begin is an error; one
    /// that stops part way says what stopped it in [`ZoteroReport::stopped`].
    pub async fn read_zotero(&self, options: &ZoteroOptions) -> Result<ZoteroReport> {
        let _turn = self.zotero_turn.take().await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(reqwest::Error::without_url)?;
        let mut api = Api {
            client,
            base: options.base.as_deref().unwrap_or(DEFAULT_BASE).to_string(),
            server: None,
        };
        let probe = probe(&api).await?;
        api.server.clone_from(&probe.server);
        let mut r = Reading::new(probe.scope.clone(), String::new(), options.new);
        if let Err(e) = self.read_zotero_from(&api, &probe, &mut r).await {
            r.report.stopped = Some(e.to_string());
        }
        if let Err(e) = self.close_zotero_read(&mut r).await
            && r.report.stopped.is_none()
        {
            r.report.stopped = Some(e.to_string());
        }
        if r.report.stopped.is_some() {
            r.report.complete = false;
        }
        Ok(r.report)
    }

    async fn read_zotero_from(&self, api: &Api, probe: &Probe, r: &mut Reading) -> Result<()> {
        let kept_source = self.storage.zotero_source(LIBRARY).await?;
        let changed = match &kept_source {
            Some(k) if k.server != probe.server => Some(ZoteroChange::Installation),
            Some(k) if k.library != probe.scope => Some(ZoteroChange::Library {
                was: k.library.clone(),
                now: probe.scope.clone(),
            }),
            Some(k) if probe.version.is_some_and(|v| v < k.version) => Some(ZoteroChange::Earlier),
            Some(_) => None,
            None if self.storage.zotero_has_items(LIBRARY).await? => {
                Some(ZoteroChange::Installation)
            }
            None => None,
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let here = match &kept_source {
            Some(k) => {
                self.storage.keep_zotero_here(LIBRARY, &k.here).await?;
                k.here.clone()
            }
            None => new_here(),
        };
        let begun = ZoteroSource {
            server: probe.server.clone(),
            library: probe.scope.clone(),
            version: probe.version.unwrap_or(0),
            // Zotero shares this computer's clock: an edit dated later was made now at the latest.
            since: probe.newest.map_or(now, |t| t.min(now)),
            here,
        };
        r.highlights = begun.highlight_library();
        let since = match (&kept_source, &changed) {
            (Some(k), None) => Some(k.since),
            _ => None,
        };
        if changed.is_some() {
            self.storage.unfinish_zotero_library(LIBRARY).await?;
        }
        if since.is_none() {
            self.storage.set_zotero_source(LIBRARY, &begun).await?;
        }
        r.report.changed = changed;

        let listed = listing(api, false).await?;
        r.report.listed = listed.items.len();
        r.report.unreadable = listed.unreadable;
        let trash = listing(api, true).await?;
        let kept = self.storage.zotero_kept(LIBRARY, MAX_LISTED).await?;
        let mut wanted: BTreeSet<String> = listed
            .items
            .iter()
            .filter(|(key, version)| match kept.get(*key) {
                None => true,
                Some(k) => k.version != Some(**version) || trash_moved(key, k, &kept, &trash.items),
            })
            .map(|(key, _)| key.clone())
            .collect();
        drop(kept);

        let mut budget = MAX_ITEMS;
        if let Some(since) = since {
            self.take_zotero_edits(api, r, since - LOOK_BACK, &mut wanted, &mut budget)
                .await?;
        }
        self.take_zotero_wanted(api, r, &mut wanted, budget, listed.items.len())
            .await?;
        r.report.left = wanted.len();
        self.settle_zotero(r).await?;
        r.report.complete = r.report.unreadable == 0
            && !r.report.unsteady
            && !r.cut
            && r.report.left == 0
            && r.report.missing == 0;
        if r.report.complete {
            self.storage.set_zotero_source(LIBRARY, &begun).await?;
        }
        Ok(())
    }

    /// What every read says, however it ended: the annotations waiting, and the books in
    /// Recently deleted it wrote to.
    async fn close_zotero_read(&self, r: &mut Reading) -> Result<()> {
        // A book placed on early in the read may have been joined into another since.
        for w in &mut r.report.works {
            let (ZoteroOutcome::Created { book_id: was }
            | ZoteroOutcome::Matched { book_id: was, .. }) = w.outcome
            else {
                continue;
            };
            if self.storage.book_present(was).await? {
                continue;
            }
            let Some(now) = self
                .storage
                .zotero_placed(LIBRARY, &w.key)
                .await?
                .map(|p| p.book)
            else {
                continue;
            };
            if now == was || !self.storage.book_present(now).await? {
                continue;
            }
            w.outcome = match w.outcome {
                ZoteroOutcome::Matched { by, .. } => ZoteroOutcome::Matched { book_id: now, by },
                _ => ZoteroOutcome::Matched {
                    book_id: now,
                    by: ZoteroMatch::Joined,
                },
            };
            if let Some(added) = r.touched.remove(&was) {
                *r.touched.entry(now).or_default() |= added;
            }
        }
        r.report.annotations_waiting = self
            .storage
            .zotero_waiting(LIBRARY, r.scope.as_deref())
            .await?;
        for (book_id, added) in std::mem::take(&mut r.touched) {
            if let Some(said) = self.pulled_into(book_id, added, false).await? {
                r.report.diagnostics.push(said);
            }
        }
        Ok(())
    }

    /// Takes what Zotero edited from `from` on, by its clock, newest first, until `budget` items
    /// are to be done with. Only those count: an edit already taken in is passed over, so a read
    /// after one cut short goes on past it. The look is through once it reaches an edit before
    /// `from`, or the end of the list; a page shorter than asked, or a count of items that ends
    /// early, does not end it.
    async fn take_zotero_edits(
        &self,
        api: &Api,
        r: &mut Reading,
        from: i64,
        wanted: &mut BTreeSet<String>,
        budget: &mut usize,
    ) -> Result<()> {
        let mut pager = Pager::new("dateModified", "desc");
        let mut through = false;
        while let Some(items) = pager.next(api, &mut r.report.items_too_large).await? {
            let n = items.len();
            let edited: Vec<Value> = items
                .into_iter()
                .take_while(|item| edited_at(item).is_none_or(|t| t >= from))
                .collect();
            let mut rest = edited.as_slice();
            while !rest.is_empty() {
                if *budget == 0 {
                    r.cut = true;
                    break;
                }
                let (now, after) = rest.split_at(rest.len().min(*budget));
                let before = r.todo.len();
                self.take_zotero(r, now, wanted).await?;
                *budget -= r.todo.len() - before;
                rest = after;
            }
            if r.cut {
                break;
            }
            if edited.len() < n {
                through = true;
                break;
            }
        }
        if !through && !pager.exhausted {
            r.cut = true;
        }
        r.report.unsteady |= pager.unsteady;
        Ok(())
    }

    /// Takes the items `wanted`, at most `budget`: each asked for alone, or, where that would ask
    /// more than paging through the `library` does, by paging, and those the pages did not bring
    /// alone after. What is taken is no longer `wanted`.
    async fn take_zotero_wanted(
        &self,
        api: &Api,
        r: &mut Reading,
        wanted: &mut BTreeSet<String>,
        budget: usize,
        library: usize,
    ) -> Result<()> {
        let asked = wanted.len().min(budget);
        if asked == 0 {
            return Ok(());
        }
        let mut left = asked;
        if asked > library.div_ceil(PAGE) {
            let mut pager = Pager::new("dateAdded", "asc");
            while left > 0 {
                let Some(items) = pager.next(api, &mut r.report.items_too_large).await? else {
                    break;
                };
                let asked_for: Vec<Value> = items
                    .into_iter()
                    .filter(|item| item_key(item).is_some_and(|k| wanted.contains(&k)))
                    .take(left)
                    .collect();
                left -= asked_for.len();
                self.take_zotero(r, &asked_for, wanted).await?;
            }
            // What the pages did not bring was deleted since the listing, or moved past the page
            // read as Zotero changed between pages.
            left = left.min(MAX_ASKED_AFTER);
        }
        let keys: Vec<String> = wanted.iter().take(left).cloned().collect();
        for key in keys {
            match one(api, &key).await? {
                One::Item(item) => {
                    self.take_zotero(r, std::slice::from_ref(&item), wanted)
                        .await?;
                    if wanted.remove(&key) {
                        r.report.unreadable += 1;
                    }
                }
                One::Gone => {
                    wanted.remove(&key);
                    r.report.missing += 1;
                }
                One::TooLarge => {
                    wanted.remove(&key);
                    r.report.items_too_large += 1;
                }
            }
        }
        Ok(())
    }

    /// Keeps `items` as Zotero gave them; each new or changed, or not yet done with, is to be
    /// done with by [`Engine::settle_zotero`]. None of them is `wanted` any longer.
    async fn take_zotero(
        &self,
        r: &mut Reading,
        items: &[Value],
        wanted: &mut BTreeSet<String>,
    ) -> Result<()> {
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let Some(key) = item_key(item) else {
                r.report.unreadable += 1;
                continue;
            };
            wanted.remove(&key);
            match row_of(item) {
                None => r.report.unreadable += 1,
                Some(row) if row.data.len() > MAX_ITEM_BYTES => r.report.items_too_large += 1,
                Some(row) => rows.push(row),
            }
        }
        if rows.is_empty() {
            return Ok(());
        }
        let taken = self.storage.take_zotero_items(LIBRARY, &rows).await?;
        for (row, t) in rows.into_iter().zip(taken) {
            if !t.to_do() {
                continue;
            }
            let todo = Todo {
                version: row.version,
                item_type: row.item_type,
                parent_key: row.parent_key,
            };
            if r.todo.insert(row.key, todo).is_none() {
                r.report.read += 1;
            }
        }
        Ok(())
    }

    /// Does with what this read took: an annotation Zotero put in its trash loses its highlight;
    /// each work is placed with its annotations, then each an earlier read could not place; then
    /// the annotations of works placed before are written. What is done is committed a chunk at a
    /// time, each item kept done with in the chunk that did it.
    async fn settle_zotero(&self, r: &mut Reading) -> Result<()> {
        // Before the chunk takes the write lock: one look per annotation held it for seconds.
        let annotations: Vec<&String> = r
            .todo
            .iter()
            .filter(|(_, t)| t.item_type == "annotation")
            .map(|(k, _)| k)
            .collect();
        let in_trash = self.storage.zotero_trashed(LIBRARY, &annotations).await?;
        let mut c = Chunked {
            chunk: self.storage.chunk().await?,
            units: 0,
            done: Vec::new(),
            paused: Instant::now(),
        };
        let settled = self.settle_in(&mut c, r, &in_trash).await;
        let kept = async {
            // What was done before a failure is kept, as a read cut short keeps it, but not the
            // unit it stopped in.
            if settled.is_err() {
                c.chunk.undo_unit().await?;
            }
            self.end_chunk(&mut c, r).await
        }
        .await;
        c.chunk.close().await;
        settled.and(kept)
    }

    async fn settle_in(
        &self,
        c: &mut Chunked,
        r: &mut Reading,
        trashed: &BTreeSet<String>,
    ) -> Result<()> {
        let todo = std::mem::take(&mut r.todo);
        let mut brought: BTreeSet<String> = BTreeSet::new();
        let (mut annotations, mut works, mut others) = (Vec::new(), Vec::new(), Vec::new());
        for (key, t) in todo {
            if t.item_type == "annotation" {
                annotations.push((key, t.version));
            } else if t.parent_key.is_none()
                && (t.item_type == "attachment" || !CHILD_TYPES.contains(&t.item_type.as_str()))
            {
                works.push((key, t.version));
            } else {
                others.push((key, t.item_type, t.version));
            }
        }

        let mut kept_annotations = Vec::new();
        let mut in_trash = Vec::new();
        for (key, version) in annotations {
            if trashed.contains(&key) {
                in_trash.push((key, version));
            } else {
                kept_annotations.push((key, version));
            }
        }
        for batch in in_trash.chunks(DONE_BATCH) {
            self.highlights_gone(c.st(), r, batch).await?;
            self.done_with(c, r, batch.iter().cloned()).await?;
        }

        let mut tried: BTreeSet<String> = BTreeSet::new();
        for (key, version) in works {
            tried.insert(key.clone());
            let st = c.st();
            if self.place_zotero_kept(st, r, &key, None).await?.is_some() {
                self.bring_zotero_work(st, r, &key, &mut brought).await?;
            }
            self.done_with(c, r, [(key, version)]).await?;
        }
        let unplaced = c
            .st()
            .zotero_unplaced(LIBRARY, r.scope.as_deref(), MAX_ITEMS)
            .await?;
        for key in unplaced {
            if !tried.insert(key.clone()) {
                continue;
            }
            let st = c.st();
            let Some(row) = st.zotero_item(LIBRARY, &key).await? else {
                continue;
            };
            // Placed, the work is kept unfinished until its annotations are written.
            let mut finished = Vec::new();
            if self.place_zotero_kept(st, r, &key, None).await?.is_some() {
                self.bring_zotero_work(st, r, &key, &mut brought).await?;
                finished.push((key, row.version));
            }
            self.done_with(c, r, finished).await?;
        }

        for (key, item_type, version) in others {
            if item_type == "attachment" {
                let st = c.st();
                let under = self.annotations_of(st, &key).await?;
                self.bring_annotations(st, r, under, &mut brought).await?;
            }
            self.done_with(c, r, [(key, version)]).await?;
        }
        for batch in kept_annotations.chunks(DONE_BATCH) {
            let keys = batch.iter().map(|(k, _)| k.clone()).collect();
            self.bring_annotations(c.st(), r, keys, &mut brought)
                .await?;
            self.done_with(c, r, batch.iter().cloned()).await?;
        }
        Ok(())
    }

    /// Counts a unit of the read done, its `items` to be kept as done with in its chunk, and
    /// commits the chunk after [`CHUNK_UNITS`] units or [`CHUNK_TIME`], whichever is first. A
    /// unit is a work with its annotations, or a batch of annotations: never split.
    async fn done_with(
        &self,
        c: &mut Chunked,
        r: &mut Reading,
        items: impl IntoIterator<Item = (String, i64)>,
    ) -> Result<()> {
        c.done.extend(items);
        c.units += 1;
        if c.units < CHUNK_UNITS && c.chunk.age() < CHUNK_TIME {
            return c.chunk.unit_done().await;
        }
        self.end_chunk(c, r).await?;
        if c.chunk.holds_lock() {
            let pause = if c.paused.elapsed() >= LONG_PAUSE_EVERY {
                c.paused = Instant::now();
                LONG_PAUSE
            } else {
                CHUNK_PAUSE
            };
            tokio::time::sleep(pause).await;
            c.chunk.lock_next().await?;
        }
        Ok(())
    }

    /// Commits the chunk with its items kept as done with, then does what its writes left for
    /// after the commit.
    async fn end_chunk(&self, c: &mut Chunked, r: &mut Reading) -> Result<()> {
        if !c.done.is_empty() {
            c.chunk
                .storage()
                .finish_zotero_items(LIBRARY, &c.done)
                .await?;
            c.done.clear();
        }
        c.chunk.commit().await?;
        c.units = 0;
        self.after_commit(&mut r.after).await;
        Ok(())
    }

    /// Does what writes left for after their commit: the stored files of books written to follow
    /// their titles, and covers no book holds any longer are removed.
    async fn after_commit(&self, after: &mut AfterCommit) {
        for b in std::mem::take(&mut after.books) {
            self.follow_book_in_store(b).await;
        }
        self.remove_cover_files(&std::mem::take(&mut after.covers))
            .await;
    }

    /// Removes the highlights of the `annotations`, which Zotero put in its trash, unless they
    /// carry the reader's work: each known by its name in this library, or by the name this
    /// device wrote it under. A highlight of another library is never one of them.
    async fn highlights_gone(
        &self,
        st: &Storage,
        r: &mut Reading,
        annotations: &[(String, i64)],
    ) -> Result<()> {
        let mut names = Vec::with_capacity(annotations.len());
        let mut written = Vec::new();
        for (key, _) in annotations {
            let name = format!("{}/items/{key}", r.highlights);
            if let Some(w) = st.zotero_written(LIBRARY, key).await?
                && let Some(at) = st.zotero_highlight_written(key, &w).await?
                && (at.name == w.highlight || follows(&name, &at.name))
            {
                written.push(at.id);
            }
            names.push(name);
        }
        let mut ids = st.zotero_highlights(&names).await?;
        ids.extend(written);
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            if st.imported_highlight_kept(id).await? {
                r.report.kept += 1;
            } else if st.remove_imported_highlight_row_now(id).await? {
                r.report.removed += 1;
            }
        }
        Ok(())
    }

    /// The keys of the annotations kept under the attachment `attachment`.
    async fn annotations_of(&self, st: &Storage, attachment: &str) -> Result<Vec<String>> {
        st.zotero_children(LIBRARY, attachment, "annotation", MAX_CHILDREN)
            .await
    }

    /// Places a work an earlier read kept on the book the reader says it is, with its
    /// annotations, as a read places it: Zotero's word for what it owns, a value the reader gave
    /// here kept. A book holding an item of another zotero.org library than the one this Zotero
    /// is signed in to is refused.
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
        let source = self.storage.zotero_source(LIBRARY).await?;
        let highlights = source
            .as_ref()
            .map(ZoteroSource::highlight_library)
            .unwrap_or_default();
        let scope = source.and_then(|s| s.library);
        if let Some(scope) = &scope
            && self
                .storage
                .holds_other_zotero_library(book_id, scope)
                .await?
        {
            return Err(EngineError::InvalidInput(format!(
                "book id {book_id} holds an item of another Zotero library"
            )));
        }
        let _turn = self.zotero_turn.take().await?;
        let st = &self.storage;
        let mut r = Reading::new(scope, highlights, false);
        r.report.complete = true;
        if self
            .place_zotero_kept(st, &mut r, &key, Some(book_id))
            .await?
            .is_some()
        {
            self.bring_zotero_work(st, &mut r, &key, &mut BTreeSet::new())
                .await?;
            if row.version != UNFINISHED {
                self.storage
                    .finish_zotero_items(LIBRARY, &[(key.clone(), row.version)])
                    .await?;
            }
        }
        self.after_commit(&mut r.after).await;
        r.report.annotations_waiting = self
            .storage
            .zotero_waiting(LIBRARY, r.scope.as_deref())
            .await?;
        Ok(r.report)
    }

    /// Places the kept work `key`, on `chosen` where the reader chose, and says the book it is
    /// on; `None` where it is no work, is in Zotero's trash, is left without a book, or its
    /// book was removed for good.
    async fn place_zotero_kept(
        &self,
        st: &Storage,
        r: &mut Reading,
        key: &str,
        chosen: Option<i64>,
    ) -> Result<Option<i64>> {
        let Some(row) = st.zotero_item(LIBRARY, key).await? else {
            return Ok(None);
        };
        let lone = row.item_type == "attachment" && row.parent_key.is_none();
        if !is_work(&row) && !lone {
            return Ok(None);
        }
        let data: Value = serde_json::from_str(&row.data)?;
        if chosen.is_none()
            && (trashed(&data) || (lone && self.annotations_of(st, key).await?.is_empty()))
        {
            return Ok(None);
        }
        let work = if lone {
            attachment_work(&data)
        } else {
            work_of(&data)
        };
        let place = Place {
            key,
            scope: r.scope.as_deref(),
            new: r.new,
            chosen,
        };
        let Some(outcome) = self
            .place_work(
                st,
                &place,
                &work,
                &mut r.titles,
                &mut r.report,
                &mut r.after,
            )
            .await?
        else {
            return Ok(None);
        };
        let book = match &outcome {
            ZoteroOutcome::Created { book_id } | ZoteroOutcome::Matched { book_id, .. } => {
                r.touched.entry(*book_id).or_default();
                Some(*book_id)
            }
            ZoteroOutcome::Unmatched { .. } => None,
        };
        r.report.works.push(ZoteroWork {
            key: key.to_string(),
            title: work.book.title,
            outcome,
        });
        Ok(book)
    }

    /// Writes as highlights the annotations of the work `key`: those under its attachments, or
    /// under itself where it is an attachment.
    async fn bring_zotero_work(
        &self,
        st: &Storage,
        r: &mut Reading,
        key: &str,
        brought: &mut BTreeSet<String>,
    ) -> Result<()> {
        let mut annotations = self.annotations_of(st, key).await?;
        for attachment in st
            .zotero_children(LIBRARY, key, "attachment", MAX_CHILDREN)
            .await?
        {
            annotations.extend(self.annotations_of(st, &attachment).await?);
        }
        self.bring_annotations(st, r, annotations, brought).await
    }

    /// Writes as highlights the kept `annotations` not yet `brought`, each on the book of its
    /// work; one whose work has no book waits for it.
    async fn bring_annotations(
        &self,
        st: &Storage,
        r: &mut Reading,
        annotations: Vec<String>,
        brought: &mut BTreeSet<String>,
    ) -> Result<()> {
        let mut writing = Vec::new();
        for key in annotations {
            if !brought.insert(key.clone()) {
                continue;
            }
            let Some(a) = st.zotero_item(LIBRARY, &key).await? else {
                continue;
            };
            let data: Value = serde_json::from_str(&a.data)?;
            if trashed(&data) {
                continue;
            }
            let Some(h) = highlight_of(&r.highlights, &a.key, &data) else {
                r.report.annotations_left += 1;
                continue;
            };
            let Some(book_id) = self.book_of_annotation(st, &a, r.scope.as_deref()).await? else {
                continue;
            };
            let was: Option<ZoteroWritten> = data
                .get("bookmole")
                .and_then(|w| serde_json::from_value(w.clone()).ok());
            let (h, book_id, from) = match &was {
                Some(was) => self.follow_written(st, &a, was, h, book_id).await?,
                None => (h, book_id, None),
            };
            writing.push((key, h, book_id, from));
        }
        let mut carried = Vec::with_capacity(writing.len());
        let mut batch = Vec::with_capacity(writing.len());
        for (key, h, book_id, from) in writing {
            let name = h.origin_id.as_deref().unwrap_or_default();
            carried.push(match from {
                Some(from) if from.book != book_id || from.name != name => st
                    .carry_zotero_highlight(LIBRARY, &key, &from, book_id, &h)
                    .await?
                    .is_some(),
                _ => false,
            });
            batch.push((key, book_id, h));
        }
        let outcomes = st.write_zotero_highlights(LIBRARY, &batch).await?;
        for (((_, book_id, _), outcome), moved) in batch.iter().zip(outcomes).zip(carried) {
            let added = match outcome {
                Ok(ImportedOutcome::Inserted(_)) => {
                    r.report.highlights.inserted += 1;
                    true
                }
                Ok(ImportedOutcome::Updated(_)) => {
                    r.report.highlights.updated += 1;
                    true
                }
                Ok(ImportedOutcome::Unchanged(_)) if moved => {
                    r.report.highlights.updated += 1;
                    true
                }
                Ok(ImportedOutcome::Unchanged(_)) => {
                    r.report.highlights.unchanged += 1;
                    false
                }
                Err(EngineError::InvalidInput(_)) => {
                    r.report.highlights.unparsed += 1;
                    false
                }
                Err(e) => return Err(e),
            };
            *r.touched.entry(*book_id).or_default() |= added;
        }
        Ok(())
    }

    /// The name and book an annotation this device wrote before is written under now, where the
    /// read names it `h` and finds its work on `book`; and the highlight it wrote, where that is
    /// still this annotation's, to carry there:
    /// - A highlight once named in a zotero.org library keeps that name where this Zotero now
    ///   gives a weaker one, as when it signs out: other devices know it by that name.
    /// - The highlight is the row this device wrote, followed wherever another device took it,
    ///   and through a fold by its id in sync; never one found by the annotation's key.
    /// - Where another device took it elsewhere, it is written there: under the name and on the
    ///   book it has now, its work with it where that library's book of the work holds it. A
    ///   Zotero naming its own zotero.org library never follows a highlight into another: two
    ///   libraries keep two highlights.
    async fn follow_written(
        &self,
        st: &Storage,
        annotation: &ZoteroRow,
        was: &ZoteroWritten,
        mut h: ImportedHighlight,
        book: i64,
    ) -> Result<(ImportedHighlight, i64, Option<WrittenAt>)> {
        let own = h.origin_id.clone().unwrap_or_default();
        let renamed = name_strength(&was.highlight) > name_strength(&own);
        if renamed {
            h.identity.clone_from(&was.highlight);
            h.origin_id = Some(was.highlight.clone());
        }
        let Some(at) = st.zotero_highlight_written(&annotation.key, was).await? else {
            return Ok((h, book, None));
        };
        let name = h.origin_id.clone().unwrap_or_default();
        let left = at.book == was.book && at.name == was.highlight;
        if left || (at.book == book && at.name == name) {
            return Ok((h, book, Some(at)));
        }
        if !follows(&own, &at.name) {
            return Ok((h, book, None));
        }
        if at.name != was.highlight
            && let Some((library, _)) = at.name.split_once("/items/")
            && let Some(work) = annotation_work(st, annotation).await?
            && st
                .books_holding_zotero(&work_id(library, &work), MAX_NEAR)
                .await?
                .contains(&at.book)
        {
            st.move_zotero_placed(LIBRARY, &work, at.book).await?;
        }
        if name_strength(&at.name) >= name_strength(&name) {
            h.identity.clone_from(&at.name);
            h.origin_id = Some(at.name.clone());
        }
        let to = at.book;
        Ok((h, to, Some(at)))
    }

    /// The book of the work an annotation hangs under: its attachment's work, or the attachment
    /// itself where it stands alone.
    async fn book_of_annotation(
        &self,
        st: &Storage,
        annotation: &ZoteroRow,
        scope: Option<&str>,
    ) -> Result<Option<i64>> {
        let Some(work) = annotation_work(st, annotation).await? else {
            return Ok(None);
        };
        self.zotero_book_of(st, &work, scope).await
    }

    /// The book of the kept work `key`: the one this device placed it on, else one holding its
    /// name in the zotero.org library `scope`; in the library or in Recently deleted. A name of a
    /// library no number names is never looked up: another device's Zotero gives the same.
    async fn zotero_book_of(
        &self,
        st: &Storage,
        key: &str,
        scope: Option<&str>,
    ) -> Result<Option<i64>> {
        if let Some(placed) = st.zotero_placed(LIBRARY, key).await?
            && st.book_present(placed.book).await?
        {
            return Ok(Some(placed.book));
        }
        match scope {
            Some(scope) => Ok(st
                .books_holding_zotero(&work_id(scope, key), 1)
                .await?
                .first()
                .copied()),
            None => Ok(None),
        }
    }

    /// Whether the book `id` may take a work of the zotero.org library `scope`: it holds no item
    /// of another.
    async fn fits_zotero_library(
        &self,
        st: &Storage,
        id: i64,
        scope: Option<&str>,
    ) -> Result<bool> {
        match scope {
            Some(scope) => Ok(!st.holds_other_zotero_library(id, scope).await?),
            None => Ok(true),
        }
    }

    /// Where a work lands: the book this device placed it on; for a work given a parent over a
    /// PDF that stood alone, the one book its PDFs were placed on; the book holding its name in
    /// the zotero.org library; the book holding its ISBN; else the book its title and authors
    /// surely name, among those that name no other Zotero item and no other DOI, arXiv id or
    /// ISBN. A book holding an item of another zotero.org library is never one; where such a
    /// book holds the work's ISBN, the ISBN is kept as a detail, as the book's it would land
    /// there.
    #[allow(clippy::too_many_arguments)]
    async fn zotero_landing(
        &self,
        st: &Storage,
        place: &Place<'_>,
        work: &Work,
        names: &[String],
        book: &mut Book,
        fields: &mut Vec<(String, String)>,
        titles: &mut Option<TitleIndex>,
        report: &mut ZoteroReport,
    ) -> Result<Landing> {
        let (key, scope) = (place.key, place.scope);
        // Its book is gone, and nothing says where it went.
        let mut lost = false;
        if let Some(placed) = st.zotero_placed(LIBRARY, key).await? {
            if st.book_present(placed.book).await? {
                if self.fits_zotero_library(st, placed.book, scope).await? {
                    return Ok(Landing::On(placed.book, ZoteroMatch::Identifier));
                }
            } else if !placed.changed && st.zotero_gone_for_good(&placed, names).await? {
                report.passed_over += 1;
                return Ok(Landing::PassedOver);
            } else if let Some(sync) = &placed.sync
                && let Some(b) = st.zotero_folded_into(sync).await?
                && self.fits_zotero_library(st, b, scope).await?
            {
                return Ok(Landing::On(b, ZoteroMatch::Identifier));
            } else {
                lost = true;
            }
        }
        let mut held: BTreeSet<i64> = BTreeSet::new();
        for attachment in st
            .zotero_children(LIBRARY, key, "attachment", MAX_CHILDREN)
            .await?
        {
            if let Some(b) = self.zotero_book_of(st, &attachment, scope).await? {
                held.insert(b);
            }
        }
        if held.len() == 1
            && let Some(&b) = held.first()
            && self.fits_zotero_library(st, b, scope).await?
        {
            return Ok(Landing::On(b, ZoteroMatch::Attachment));
        }
        if let Some(scope) = scope {
            for b in st
                .books_holding_zotero(&work_id(scope, key), MAX_NEAR)
                .await?
            {
                if self.fits_zotero_library(st, b, Some(scope)).await? {
                    return Ok(Landing::On(b, ZoteroMatch::Identifier));
                }
            }
        }
        for isbn in [book.isbn_13.clone(), book.isbn_10.clone()]
            .into_iter()
            .flatten()
        {
            if let Some(found) = st.find_book_by_isbn(&isbn).await?
                && let Some(b) = found.id
            {
                if self.fits_zotero_library(st, b, scope).await? {
                    return Ok(Landing::On(b, ZoteroMatch::Isbn));
                }
                let (thirteen, ten) = (book.isbn_13.take(), book.isbn_10.take());
                if let Some(isbn) = thirteen.or(ten)
                    && !fields.iter().any(|(f, _)| f == "ISBN")
                {
                    fields.push(("ISBN".into(), isbn));
                }
                break;
            }
        }
        let scored = self.zotero_title_scores(st, work, names, titles).await?;
        let mut fitting = Vec::new();
        for s in scored.into_iter().take(MAX_NEAR) {
            if let Some(b) = s.book.id
                && self.may_be_zotero_work(st, b, &s.book, work, names).await?
            {
                fitting.push(s);
            }
        }
        if let Some(best) = fitting.first()
            && best.can_auto
            && let Some(b) = best.book.id
        {
            return Ok(Landing::On(b, ZoteroMatch::Title));
        }
        let candidates = crate::koreader::band(fitting);
        if !candidates.is_empty() && !place.new {
            return Ok(Landing::Near(candidates));
        }
        if lost && !place.new {
            let holders = self.books_naming(st, work, names).await?;
            if !holders.is_empty() {
                return Ok(Landing::Waits(holders));
            }
        }
        Ok(Landing::New)
    }

    /// The books `work`'s title and authors may name, as [`crate::koreader::scores_for`] gives
    /// them, among those holding no Zotero item but the work's own `names`.
    async fn zotero_title_scores(
        &self,
        st: &Storage,
        work: &Work,
        names: &[String],
        titles: &mut Option<TitleIndex>,
    ) -> Result<Vec<crate::koreader::Scored>> {
        let titles = match titles {
            Some(t) => t,
            None => {
                let holding = st.books_holding_any_zotero().await?;
                let mut index = TitleIndex::default();
                for (id, title, authors) in st.every_title().await? {
                    if !holding.contains(&id) {
                        index.note(id, title.as_deref(), &authors);
                    }
                }
                titles.insert(index)
            }
        };
        let query = Query::new(work.book.title.as_deref(), &work.book.authors);
        let mut found = titles.matches(&query);
        if let Some(prepared) = Prepared::new(&query) {
            let mut own = BTreeSet::new();
            for name in names {
                own.extend(st.books_holding_zotero(name, MAX_NEAR).await?);
            }
            for id in own {
                if !found.iter().any(|(b, _)| *b == id)
                    && let Some(book) = st.get_book(id).await?
                    && let Some(v) = prepared.compare(&book)
                    && v.score >= crate::matching::CANDIDATE_MIN
                {
                    found.push((id, v));
                }
            }
            found.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then(a.0.cmp(&b.0)));
        }
        crate::koreader::scored(st, found).await
    }

    /// The books in the library or in Recently deleted that hold one of `names`, the work's DOI,
    /// arXiv id or ISBN, as candidates.
    async fn books_naming(
        &self,
        st: &Storage,
        work: &Work,
        names: &[String],
    ) -> Result<Vec<MatchCandidate>> {
        let mut ids: Vec<(String, String)> = names
            .iter()
            .map(|n| ("zotero".to_string(), n.clone()))
            .chain(
                work.related
                    .iter()
                    .filter(|(s, _)| s == "doi" || s == "arxiv")
                    .cloned(),
            )
            .collect();
        for isbn in [&work.book.isbn_13, &work.book.isbn_10]
            .into_iter()
            .flatten()
        {
            ids.push(("isbn".to_string(), isbn.clone()));
        }
        let mut found = BTreeSet::new();
        for (scheme, value) in &ids {
            let held = if scheme == "isbn" {
                st.find_book_by_isbn(value)
                    .await?
                    .and_then(|b| b.id)
                    .into_iter()
                    .collect()
            } else {
                st.books_holding_identifier(scheme, value, MAX_NEAR).await?
            };
            found.extend(held);
        }
        let mut candidates = Vec::new();
        for id in found {
            if let Some(book) = st.get_book(id).await? {
                candidates.push(MatchCandidate {
                    book_id: id,
                    title: book.display_title().to_string(),
                    authors_display: book.authors_in_display_order(),
                    publish_year: book.publish_year,
                    score: 1.0,
                    in_recently_deleted: st.is_removed(id).await?,
                });
            }
        }
        Ok(candidates)
    }

    /// Whether the book `id`, `held`, may be the work by its title: it names no Zotero item but
    /// the work's own `names`, and of DOIs, arXiv ids and ISBNs, none unlike the work's where the
    /// work names one of that kind and they share none.
    async fn may_be_zotero_work(
        &self,
        st: &Storage,
        id: i64,
        held: &Book,
        work: &Work,
        names: &[String],
    ) -> Result<bool> {
        let ids = st.identifiers_of(id, &["zotero", "doi", "arxiv"]).await?;
        if ids.iter().any(|(s, v)| s == "zotero" && !names.contains(v)) {
            return Ok(false);
        }
        let apart = |ours: &[&str], theirs: &[&str]| {
            !ours.is_empty() && !theirs.is_empty() && !ours.iter().any(|o| theirs.contains(o))
        };
        for scheme in ["doi", "arxiv"] {
            let of = |list: &[(String, String)]| -> Vec<String> {
                list.iter()
                    .filter(|(s, _)| s == scheme)
                    .map(|(_, v)| v.clone())
                    .collect()
            };
            let (ours, theirs) = (of(&work.related), of(&ids));
            let ours: Vec<&str> = ours.iter().map(String::as_str).collect();
            let theirs: Vec<&str> = theirs.iter().map(String::as_str).collect();
            if apart(&ours, &theirs) {
                return Ok(false);
            }
        }
        let thirteen = |b: &Book| -> Vec<String> {
            [
                b.isbn_13.clone(),
                b.isbn_10.as_deref().and_then(isbn10_to_13),
            ]
            .into_iter()
            .flatten()
            .collect()
        };
        let (ours, theirs) = (thirteen(&work.book), thirteen(held));
        let ours: Vec<&str> = ours.iter().map(String::as_str).collect();
        let theirs: Vec<&str> = theirs.iter().map(String::as_str).collect();
        Ok(!apart(&ours, &theirs))
    }

    /// Writes `work` onto the book the reader chose, else onto the book it lands on, and records
    /// that this device placed it there; `Unmatched` where books are only near it, unless `new`;
    /// `None` where its book was removed for good.
    async fn place_work(
        &self,
        st: &Storage,
        place: &Place<'_>,
        work: &Work,
        titles: &mut Option<TitleIndex>,
        report: &mut ZoteroReport,
        after: &mut AfterCommit,
    ) -> Result<Option<ZoteroOutcome>> {
        let key = place.key;
        let scoped = place.scope.map(|s| work_id(s, key));
        let names: Vec<String> = scoped.iter().cloned().chain([own_id(key)]).collect();
        let mut book = work.book.clone();
        let mut fields = work.fields.clone();
        let onto = match place.chosen {
            Some(b) => Some((b, ZoteroMatch::Reader)),
            None => match self
                .zotero_landing(
                    st,
                    place,
                    work,
                    &names,
                    &mut book,
                    &mut fields,
                    titles,
                    report,
                )
                .await?
            {
                Landing::On(b, by) => Some((b, by)),
                Landing::New => None,
                Landing::Near(candidates) => {
                    st.unset_zotero_placed(LIBRARY, key).await?;
                    return Ok(Some(ZoteroOutcome::Unmatched { candidates }));
                }
                Landing::Waits(candidates) => {
                    return Ok(Some(ZoteroOutcome::Unmatched { candidates }));
                }
                Landing::PassedOver => return Ok(None),
            },
        };

        if crate::kinds::normalise_in(&mut book).is_err() {
            book.kind = None;
        }
        let claims: Vec<(&'static str, Source)> = crate::storage::fields_said(&book)
            .into_iter()
            .map(|f| (f, Source::Zotero))
            .collect();
        let relation = format!("{}{RELATION_SUFFIX}", Source::Zotero.as_str());
        let identifiers: Vec<(String, String)> = scoped
            .into_iter()
            .map(|s| ("zotero".to_string(), s))
            .collect();
        let own = [("zotero".to_string(), own_id(key))];
        let written = st
            .write_item_record(
                RecordWrite {
                    book: &book,
                    claims: &claims,
                    fields: &fields,
                    identifiers: &identifiers,
                    related: &work.related,
                    own: &own,
                    source: Source::Zotero,
                    related_source: &relation,
                    zotero: Some((LIBRARY, key)),
                },
                onto.map(|(b, _)| b),
                None,
            )
            .await?;
        if let Some(titles) = titles {
            // Each now holds a Zotero item.
            titles.forget(written.book_id);
            for &(goes, stays) in &written.joined.folds {
                titles.forget(goes);
                titles.forget(stays);
            }
            if let Some((b, _)) = onto {
                titles.forget(b);
            }
        }
        after.books.extend(&written.joined.remains);
        after
            .covers
            .extend(written.joined.orphaned_covers.iter().cloned());
        if written.skipped.iter().any(|f| f == crate::citekey::FIELD)
            && let Some((_, citekey)) = fields.iter().find(|(f, _)| f == crate::citekey::FIELD)
        {
            report.refused_keys.push((key.to_string(), citekey.clone()));
        }
        if !written.skipped.is_empty() {
            tracing::debug!(
                skipped = written.skipped.len(),
                "a Zotero work was written in part"
            );
        }
        Ok(Some(match onto {
            Some((_, by)) => ZoteroOutcome::Matched {
                book_id: written.book_id,
                by,
            },
            None if written.created => ZoteroOutcome::Created {
                book_id: written.book_id,
            },
            None if !written.joined.folds.is_empty() => ZoteroOutcome::Matched {
                book_id: written.book_id,
                by: ZoteroMatch::Joined,
            },
            None => ZoteroOutcome::Matched {
                book_id: written.book_id,
                by: ZoteroMatch::Isbn,
            },
        }))
    }
}

/// Which work to place, and how.
struct Place<'a> {
    key: &'a str,
    /// The zotero.org library the Zotero read is signed in to.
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
        let h = highlight_of("users/42", "NOTE2345", &data).unwrap();
        assert_eq!(h.origin, HighlightOrigin::Zotero);
        assert_eq!(h.origin_id.as_deref(), Some("users/42/items/NOTE2345"));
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
            "users/42",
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
            "users/42",
            "NOTE2345",
            &json!({"annotationType": "highlight", "annotationPosition": "not json",
                    "annotationColor": "yellow"}),
        )
        .unwrap();
        assert!(wordless.text_unavailable);
        assert_eq!(wordless.color, None);
        assert_eq!((wordless.pos_kind, wordless.pos0), (None, None));

        for kind in ["image", "ink", "somethingNew"] {
            assert!(
                highlight_of("users/42", "NOTE2345", &json!({"annotationType": kind})).is_none()
            );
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

    #[test]
    fn the_library_a_signed_in_zotero_names_is_read_from_its_alternate_link() {
        for (link, want) in [
            (
                "<https://www.zotero.org/users/475425/items?limit=1>; rel=\"alternate\"",
                Some("users/475425"),
            ),
            (
                "<http://127.0.0.1:23119/api/users/0/items?start=1>; rel=\"next\", \
                 <https://www.zotero.org/users/0475425/items>; rel=\"alternate\"",
                Some("users/475425"),
            ),
            (
                "<https://www.zotero.org/users/0/items>; rel=\"alternate\"",
                None,
            ),
            (
                "<https://www.zotero.org/users/x/items>; rel=\"alternate\"",
                None,
            ),
            (
                "<http://127.0.0.1:23119/api/users/0/items>; rel=\"first\"",
                None,
            ),
            ("", None),
        ] {
            assert_eq!(alternate_library(link).as_deref(), want, "{link}");
        }
    }

    #[test]
    fn an_item_moved_in_or_out_of_zotero_s_trash_is_told_from_one_under_a_trashed_item() {
        let kept = |trashed: bool, parent: Option<&str>| ZoteroKept {
            version: Some(1),
            trashed,
            parent_key: parent.map(str::to_string),
        };
        let all: HashMap<String, ZoteroKept> = [
            ("WORKKEY1".to_string(), kept(true, None)),
            ("ATTACHM1".to_string(), kept(false, Some("WORKKEY1"))),
            ("ANNOTAT1".to_string(), kept(false, Some("ATTACHM1"))),
            ("ANNOTAT2".to_string(), kept(false, Some("ATTACHM2"))),
        ]
        .into();
        let trash: BTreeMap<String, i64> = [
            ("WORKKEY1", 1),
            ("ATTACHM1", 1),
            ("ANNOTAT1", 1),
            ("ANNOTAT2", 1),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .into();
        for (key, moved) in [
            ("WORKKEY1", false),
            ("ATTACHM1", false),
            ("ANNOTAT1", false),
            ("ANNOTAT2", true),
        ] {
            assert_eq!(trash_moved(key, &all[key], &all, &trash), moved, "{key}");
        }
        let emptied = BTreeMap::new();
        assert!(trash_moved("WORKKEY1", &all["WORKKEY1"], &all, &emptied));
        assert!(!trash_moved("ATTACHM1", &all["ATTACHM1"], &all, &emptied));
    }
}
