use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use mlua::{Lua, LuaOptions, StdLib, Table, Value};

use crate::book::Book;
use crate::copies::{CopyForm, LearnedFrom, NewCopy, NewPlace, PlaceAttach, PlaceKind, Tenure};
use crate::diagnostic::Diagnostic;
use crate::error::{EngineError, Result};
use crate::flashcards::single_word;
use crate::highlight_origin::HighlightMark;
use crate::matching::{Prepared, Query, TitleIndex, Verdict};
use crate::storage::{
    DeviceNews, LinkedBy, NewHighlight, Revision, Source, Storage, is_ko_time, ko_datetime_to_unix,
};

/// Instructions a sidecar chunk may run before it is killed. Kept low so a hostile
/// `while true do end` trips in milliseconds even under sanitizer instrumentation.
const LUA_INSTRUCTION_BUDGET: u32 = 5_000_000;

const MAX_LIBRARY_DEPTH: usize = 32;

#[cfg(test)]
use crate::matching::AUTO_MATCH;
pub(crate) use crate::matching::CANDIDATE_MIN;

#[derive(Debug, Default)]
pub struct KoSidecar {
    pub title: Option<String>,
    pub authors: Option<String>,
    pub language: Option<String>,
    pub partial_md5: Option<String>,
    /// Root `doc_pages`. Kept apart from `stats.pages`, which can differ by one and is
    /// absent on most sidecars.
    pub doc_pages: Option<i64>,
    pub percent_finished: Option<f64>,
    pub summary: Option<KoSummary>,
    pub stats: Option<KoStats>,
    pub highlights: Vec<NewHighlight>,
    /// The kind of mark each highlight was drawn as, by its identity hash, where KOReader said.
    pub marks: HashMap<String, HighlightMark>,
    /// Count of highlights whose `pos0` is a table that is not a page and a point on it as
    /// KOReader writes one (see `page_point`), which cannot be stored. A count so a
    /// 300-highlight PDF yields one diagnostic per file, not 300.
    pub unsupported_anchors: usize,
    /// Count of highlights whose `datetime_updated` is there but not a time as KOReader writes
    /// one ([`is_ko_time`]), read as none: a highlight with no version but its creation time.
    pub unreadable_versions: usize,
}

/// KOReader's per-book reading status. `Other` carries unknown values through so a new
/// status never fails an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KoStatus {
    Reading,
    Abandoned,
    Complete,
    Other(String),
}

impl KoStatus {
    pub fn is_unknown(&self) -> bool {
        matches!(self, KoStatus::Other(_))
    }
}

impl From<&str> for KoStatus {
    fn from(s: &str) -> Self {
        match s {
            "reading" => KoStatus::Reading,
            "abandoned" => KoStatus::Abandoned,
            "complete" => KoStatus::Complete,
            other => KoStatus::Other(other.to_string()),
        }
    }
}

impl std::fmt::Display for KoStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KoStatus::Reading => write!(f, "reading"),
            KoStatus::Abandoned => write!(f, "abandoned"),
            KoStatus::Complete => write!(f, "complete"),
            KoStatus::Other(s) => write!(f, "{s}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KoSummary {
    pub status: Option<KoStatus>,
    /// 1..=5. Absent means unrated, not zero: KOReader deletes the key when cleared.
    pub rating: Option<i64>,
    pub note: Option<String>,
    /// `"%Y-%m-%d"`. Date only, unlike annotation datetimes.
    pub modified: Option<String>,
}

/// The `stats` subtable: legacy residue. `md5` and `total_time_in_sec` are absent in
/// current files and nothing may depend on them; the book id is `partial_md5_checksum`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KoStats {
    pub title: Option<String>,
    pub authors: Option<String>,
    pub language: Option<String>,
    pub series: Option<String>,
    pub pages: Option<i64>,
    /// Counts annotations *without* a note; `notes` counts those *with* one.
    pub highlights: Option<i64>,
    pub notes: Option<i64>,
    pub md5: Option<String>,
    pub total_time_in_sec: Option<i64>,
}

/// A Lua VM with no stdlib and a bounded instruction count: `StdLib::NONE` still allows
/// infinite loops and the files are untrusted. Shared with `plugin.rs` as the one sandbox.
pub(crate) fn sandboxed_lua() -> Result<Lua> {
    let lua = Lua::new_with(StdLib::NONE, LuaOptions::default())
        .map_err(|e| EngineError::Sidecar(format!("lua init: {e}")))?;
    lua.set_hook(
        mlua::HookTriggers::new().every_nth_instruction(LUA_INSTRUCTION_BUDGET),
        |_lua, _debug| {
            Err(mlua::Error::RuntimeError(
                "chunk exceeded its instruction budget (runaway loop?)".to_string(),
            ))
        },
    );
    Ok(lua)
}

pub(crate) fn eval_table(lua: &Lua, src: &str, what: &str) -> Result<mlua::Table> {
    // Name the chunk, or mlua names it after this Rust file and the user cannot tell which
    // of their files is unreadable.
    let value: Value = lua
        .load(src)
        .set_name(what)
        .eval()
        .map_err(|e| EngineError::Sidecar(format!("{what} lua eval: {e}")))?;
    match value {
        Value::Table(t) => Ok(t),
        _ => Err(EngineError::Sidecar(format!(
            "{what} did not return a table"
        ))),
    }
}

/// The version of [`parse_sidecar`], kept with what a device scan caches of a sidecar so a row an
/// earlier reading cached is read again. Raise it whenever what a parse yields from the same file
/// changes.
pub(crate) const READING: i64 = 1;

pub fn parse_sidecar(src: &str) -> Result<KoSidecar> {
    let lua = sandboxed_lua()?;
    let root = eval_table(&lua, src, "sidecar")?;

    let mut sidecar = KoSidecar {
        partial_md5: get_str(&root, "partial_md5_checksum"),
        doc_pages: get_int(&root, "doc_pages"),
        percent_finished: get_f64(&root, "percent_finished"),
        // Root keys, written independently of the annotations layout; read before the layout
        // dispatch so legacy sidecars carry them too.
        summary: get_table(&root, "summary").map(|t| parse_summary(&t)),
        stats: get_table(&root, "stats").map(|t| parse_stats(&t)),
        ..Default::default()
    };
    if let Some(props) = get_table(&root, "doc_props") {
        sidecar.title = get_str(&props, "title");
        sidecar.authors = get_str(&props, "authors");
        sidecar.language = get_str(&props, "language");
    }

    if let Some(annotations) = get_table(&root, "annotations") {
        let parsed = parse_annotations(&annotations)?;
        sidecar.highlights = parsed.highlights;
        sidecar.marks = parsed.marks;
        sidecar.unsupported_anchors = parsed.unsupported_anchors;
        sidecar.unreadable_versions = parsed.unreadable_versions;
    } else if let Some(highlight) = get_table(&root, "highlight") {
        let notes_by_datetime = get_table(&root, "bookmarks")
            .map(|b| bookmark_notes(&b))
            .unwrap_or_default();
        let parsed = parse_legacy(&highlight, &notes_by_datetime)?;
        sidecar.highlights = parsed.highlights;
        sidecar.marks = parsed.marks;
        sidecar.unsupported_anchors = parsed.unsupported_anchors;
        sidecar.unreadable_versions = parsed.unreadable_versions;
    }
    Ok(sidecar)
}

pub(crate) fn get_str(t: &Table, key: &str) -> Option<String> {
    t.get::<Option<String>>(key)
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

pub(crate) fn get_int(t: &Table, key: &str) -> Option<i64> {
    t.get::<Option<i64>>(key).ok().flatten()
}

/// A finished book is the bare integer `1`, not `1.0`; `f64` conversion accepts both.
fn get_f64(t: &Table, key: &str) -> Option<f64> {
    t.get::<Option<f64>>(key).ok().flatten()
}

fn get_table(t: &Table, key: &str) -> Option<Table> {
    t.get::<Option<Table>>(key).ok().flatten()
}

fn parse_summary(t: &Table) -> KoSummary {
    KoSummary {
        status: get_str(t, "status").map(|s| KoStatus::from(s.as_str())),
        rating: get_int(t, "rating"),
        note: get_str(t, "note"),
        modified: get_str(t, "modified"),
    }
}

fn parse_stats(t: &Table) -> KoStats {
    KoStats {
        title: get_str(t, "title"),
        authors: get_str(t, "authors"),
        language: get_str(t, "language"),
        series: get_str(t, "series"),
        pages: get_int(t, "pages"),
        highlights: get_int(t, "highlights"),
        notes: get_int(t, "notes"),
        md5: get_str(t, "md5"),
        total_time_in_sec: get_int(t, "total_time_in_sec"),
    }
}

enum Anchor {
    Xpointer(String),
    /// A paging document's (PDF, DjVu, a comic): a page and a point on it.
    Page(String),
    Absent,
    Unsupported,
}

fn anchor(item: &Table) -> Anchor {
    if let Ok(Value::Table(pos0)) = item.get::<Value>("pos0") {
        return page_point(&pos0).map_or(Anchor::Unsupported, Anchor::Page);
    }
    match get_str(item, "pos0") {
        Some(pos0) => Anchor::Xpointer(pos0),
        None => Anchor::Absent,
    }
}

/// Largest page number in a page point: KOReader's document libraries count pages in a C `int`.
const MAX_PAGE: i64 = i32::MAX as i64;
/// Largest coordinate magnitude in a page point, in the page's units: far beyond any page, so
/// only a broken number is refused.
const MAX_PAGE_COORD: f64 = 1_000_000.0;
/// Longest page point stored. A number in range can still print long (`1e-300` is 300 zeros),
/// and such a point is lost rather than stored.
const MAX_POS0_BYTES: usize = 64;
/// The turns KOReader writes beside a point other than 0: degrees (see [`page_point`]), or the
/// screen's rotation mode, 1 to 3. Any other value is not KOReader's.
const KOREADER_TURNS: [i64; 6] = [1, 2, 3, 90, 180, 270];

/// A place in a paging document as KOReader keeps it, stored as `page:x,y`, or `page:x,y@turn`
/// where KOReader wrote a turn other than 0.
///
/// The page counts from 1. The point is in the page's own units, measured from the top left of
/// the whole page as drawn: a crop (KOReader's `use_bbox`) moves the view over the page, not the
/// origin, and the point is divided by the zoom, which is left out. The turn is kept as KOReader
/// wrote it, never undone, because what it means depends on who wrote it: 90, 180 or 270 are
/// degrees the page was drawn turned by (only older KOReader could turn a page), and the point
/// is in that turned page; 1 to 3 are the screen's rotation mode when KOReader took the PDF's own
/// annotations in as highlights, and the point is in the upright page. The boxes KOReader keeps
/// beside the point (`pboxes`) are not read.
///
/// `None`, and the highlight is counted as lost, for anything KOReader does not write: a page
/// that is not a whole number or is written as text, a coordinate written as text or out of
/// range, a turn not in [`KOREADER_TURNS`], or a point longer than [`MAX_POS0_BYTES`].
fn page_point(t: &Table) -> Option<String> {
    let page = whole_number(t.get::<Value>("page").ok()?).filter(|p| (1..=MAX_PAGE).contains(p))?;
    let x = coordinate(t.get::<Value>("x").ok()?)?;
    let y = coordinate(t.get::<Value>("y").ok()?)?;
    let turn = match t.get::<Value>("rotation").ok()? {
        Value::Nil => 0,
        v => whole_number(v).filter(|r| *r == 0 || KOREADER_TURNS.contains(r))?,
    };
    let point = match turn {
        0 => format!("{page}:{x},{y}"),
        turn => format!("{page}:{x},{y}@{turn}"),
    };
    (point.len() <= MAX_POS0_BYTES).then_some(point)
}

/// A Lua number with no fraction. Text is refused, though Lua would turn `"3"` into 3: KOReader
/// writes numbers as numbers.
fn whole_number(v: Value) -> Option<i64> {
    match v {
        Value::Integer(n) => Some(n),
        Value::Number(n) if n.fract() == 0.0 && n.abs() <= MAX_PAGE as f64 => Some(n as i64),
        _ => None,
    }
}

/// A Lua number within [`MAX_PAGE_COORD`], with `-0` as `0` so one point has one spelling.
fn coordinate(v: Value) -> Option<f64> {
    let n = match v {
        Value::Integer(n) => n as f64,
        Value::Number(n) => n,
        _ => return None,
    };
    (n.abs() <= MAX_PAGE_COORD).then_some(if n == 0.0 { 0.0 } else { n })
}

/// Whether a stored KOReader `pos0` is a page point ([`page_point`]) rather than an XPointer,
/// which always starts with `/`.
pub(crate) fn is_page_point(pos0: &str) -> bool {
    let (point, turn) = match pos0.split_once('@') {
        Some((point, turn)) => (point, Some(turn)),
        None => (pos0, None),
    };
    let Some((page, xy)) = point.split_once(':') else {
        return false;
    };
    let Some((x, y)) = xy.split_once(',') else {
        return false;
    };
    let number = |s: &str| s.parse::<f64>().is_ok_and(f64::is_finite);
    page.parse::<i64>()
        .is_ok_and(|p| (1..=MAX_PAGE).contains(&p))
        && number(x)
        && number(y)
        && turn.is_none_or(|t| t.parse::<i64>().is_ok_and(|t| KOREADER_TURNS.contains(&t)))
}

/// The kind of mark a KOReader drawer draws. `invert` marks words as `lighten` does.
fn mark_of_drawer(drawer: &str) -> Option<HighlightMark> {
    match drawer {
        "lighten" | "invert" => Some(HighlightMark::Highlight),
        "underscore" => Some(HighlightMark::Underline),
        "strikeout" => Some(HighlightMark::Strikeout),
        _ => None,
    }
}

enum Entry {
    Highlight(Box<NewHighlight>, Option<HighlightMark>, Version),
    NotAHighlight,
    UnsupportedAnchor,
}

/// What an entry's `datetime_updated` was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    Absent,
    Read,
    /// There, but not a time as KOReader writes one: "~", a number (which Lua gives as text and
    /// which compares later than every date), a table. Read as none, so it cannot hold a
    /// highlight still against every later change.
    Unreadable,
}

/// An entry's `datetime_updated`, where it is a time as KOReader writes one.
fn version_of(item: &Table) -> (Option<String>, Version) {
    match item.get::<Value>("datetime_updated") {
        Ok(Value::Nil) => (None, Version::Absent),
        Ok(Value::String(s)) => match s.to_str() {
            Ok(t) if is_ko_time(&t) => (Some(t.to_string()), Version::Read),
            _ => (None, Version::Unreadable),
        },
        _ => (None, Version::Unreadable),
    }
}

fn entry_to_highlight(item: &Table, page: Option<i64>) -> Entry {
    // `text` is tested before the anchor: an entry without text would not import anyway,
    // so it must not count as lost to the anchor.
    let Some(text) = get_str(item, "text") else {
        return Entry::NotAHighlight;
    };
    // Modern `annotations` mixes highlights and bookmarks; a table `pos0` is an
    // unanchorable highlight, not a bookmark.
    let (pos0, pos1) = match anchor(item) {
        Anchor::Xpointer(pos0) => (pos0, get_str(item, "pos1")),
        Anchor::Page(pos0) => (pos0, get_table(item, "pos1").as_ref().and_then(page_point)),
        Anchor::Absent => return Entry::NotAHighlight,
        Anchor::Unsupported => return Entry::UnsupportedAnchor,
    };
    let mark = get_str(item, "drawer").and_then(|d| mark_of_drawer(&d));
    let (ko_datetime_updated, version) = version_of(item);
    let highlight = NewHighlight {
        text,
        chapter: get_str(item, "chapter"),
        page: get_int(item, "pageno").or(get_int(item, "page")).or(page),
        pos0: Some(pos0),
        pos1,
        ko_datetime: get_str(item, "datetime"),
        ko_datetime_updated,
        color: get_str(item, "color").or_else(|| get_str(item, "drawer")),
        note: get_str(item, "note"),
        source: "koreader".to_string(),
    };
    Entry::Highlight(Box::new(highlight), mark, version)
}

/// The creation times only one of `highlights` was made at. Of those, a highlight not kept
/// under its identity may be another version of one held, made by moving its boundaries on the
/// device ([`Storage::device_revision`]); a time several share says nothing about which is which.
pub(crate) fn made_alone(highlights: &[NewHighlight]) -> HashSet<&str> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for made in highlights.iter().filter_map(|h| h.ko_datetime.as_deref()) {
        *seen.entry(made).or_default() += 1;
    }
    seen.into_iter()
        .filter_map(|(made, n)| (n == 1).then_some(made))
        .collect()
}

/// How `h`, one of a sidecar's highlights, stands to the book's: `alone` is
/// [`made_alone`] of the sidecar's highlights.
pub(crate) async fn revision_of(
    storage: &Storage,
    book_id: i64,
    h: &NewHighlight,
    alone: &HashSet<&str>,
) -> Result<Revision> {
    if h.ko_datetime.as_deref().is_some_and(|d| alone.contains(d)) {
        storage.device_revision(book_id, h).await
    } else {
        Ok(Revision::Unrelated)
    }
}

#[derive(Default)]
struct Parsed {
    highlights: Vec<NewHighlight>,
    marks: HashMap<String, HighlightMark>,
    unsupported_anchors: usize,
    unreadable_versions: usize,
}

impl Parsed {
    fn take(&mut self, h: &NewHighlight, mark: Option<HighlightMark>, version: Version) {
        if let Some(mark) = mark {
            self.marks.insert(h.identity_hash(), mark);
        }
        if version == Version::Unreadable {
            self.unreadable_versions += 1;
        }
    }
}

fn parse_annotations(annotations: &Table) -> Result<Parsed> {
    // `sequence_values` stops at the first missing index, dropping the rest after a sync
    // conflict (`{[1]=.., [3]=..}`); iterate the pairs and sort instead.
    let mut indexed: Vec<(i64, NewHighlight)> = Vec::new();
    let mut parsed = Parsed::default();
    for pair in annotations.pairs::<i64, Table>() {
        let (idx, item) =
            pair.map_err(|e| EngineError::Sidecar(format!("annotation entry: {e}")))?;
        match entry_to_highlight(&item, None) {
            Entry::Highlight(h, mark, version) => {
                parsed.take(&h, mark, version);
                indexed.push((idx, *h));
            }
            Entry::UnsupportedAnchor => parsed.unsupported_anchors += 1,
            Entry::NotAHighlight => {}
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    parsed.highlights = indexed.into_iter().map(|(_, h)| h).collect();
    Ok(parsed)
}

fn parse_legacy(highlight: &Table, notes_by_datetime: &HashMap<String, String>) -> Result<Parsed> {
    let mut out = Vec::new();
    let mut parsed = Parsed::default();
    for pair in highlight.pairs::<i64, Table>() {
        let (page, items) =
            pair.map_err(|e| EngineError::Sidecar(format!("highlight page: {e}")))?;
        for item in items.pairs::<i64, Table>() {
            let (_, item) =
                item.map_err(|e| EngineError::Sidecar(format!("highlight item: {e}")))?;
            match entry_to_highlight(&item, Some(page)) {
                Entry::Highlight(mut h, mark, version) => {
                    if h.note.is_none()
                        && let Some(dt) = &h.ko_datetime
                    {
                        h.note = notes_by_datetime.get(dt).cloned();
                    }
                    parsed.take(&h, mark, version);
                    out.push(*h);
                }
                Entry::UnsupportedAnchor => parsed.unsupported_anchors += 1,
                Entry::NotAHighlight => {}
            }
        }
    }
    out.sort_by_key(|h| (h.page, h.ko_datetime.clone()));
    parsed.highlights = out;
    Ok(parsed)
}

/// Legacy bookmarks: `text` holds the user's note, `notes` the highlighted passage.
/// Only entries with a real user note are kept.
fn bookmark_notes(bookmarks: &Table) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in bookmarks.pairs::<i64, Table>() {
        let Ok((_, item)) = pair else { continue };
        let (Some(dt), Some(text)) = (get_str(&item, "datetime"), get_str(&item, "text")) else {
            continue;
        };
        let highlighted = get_str(&item, "notes");
        if Some(&text) != highlighted.as_ref() {
            map.insert(dt, text);
        }
    }
    map
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub imported: Vec<BookImportStats>,
    pub unmatched: Vec<UnmatchedSidecar>,
    pub warnings: Vec<Diagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMethod {
    Md5,
    Isbn,
    Title,
    /// Created from the sidecar's own metadata; only `import_book_from_sidecar` produces this.
    New,
}

impl std::fmt::Display for MatchMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MatchMethod::Md5 => write!(f, "md5"),
            MatchMethod::Isbn => write!(f, "isbn"),
            MatchMethod::Title => write!(f, "title"),
            MatchMethod::New => write!(f, "new"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchCandidate {
    pub book_id: i64,
    pub title: String,
    /// Authors as a person says them (`Frank Herbert`). Display order only: name parsing is
    /// the engine's, so a client must not need a raw list to re-derive it.
    pub authors_display: Vec<String>,
    pub publish_year: Option<i64>,
    pub score: f64,
    /// The book is in Recently deleted. Matching sees such books, so that nothing makes a
    /// second book for one; a candidate says so, for the reader to know.
    pub in_recently_deleted: bool,
}

#[derive(Debug)]
pub struct BookImportStats {
    pub book_id: i64,
    pub book_title: String,
    pub inserted: usize,
    /// Existing rows whose device-owned payload (`origin_note`, `color`, `chapter`, `page`)
    /// differed and was refreshed toward the device. Never counts our `annotation`.
    pub updated: usize,
    pub skipped: usize,
    pub flashcards: usize,
    pub matched_by: MatchMethod,
    pub percent_finished: Option<f64>,
    pub status: Option<KoStatus>,
    pub rating: Option<i64>,
}

#[derive(Debug)]
pub struct UnmatchedSidecar {
    pub path: PathBuf,
    pub title: Option<String>,
    pub partial_md5: Option<String>,
    pub candidates: Vec<MatchCandidate>,
}

#[derive(Debug)]
pub struct PullReport {
    pub stats: BookImportStats,
    pub warnings: Vec<Diagnostic>,
}

pub fn find_sidecars(path: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    collect_sidecars(path, &mut found)?;
    found.sort();
    Ok(found)
}

/// The one sidecar `path` names: the file itself, or the only sidecar directly inside the
/// directory, a book's `.sdr`. Books whose files share a name share an `.sdr`, so a directory
/// holding more than one sidecar names none of them.
pub fn one_sidecar(path: &Path) -> Result<PathBuf> {
    if !path.is_dir() {
        return Ok(path.to_path_buf());
    }
    let mut found = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let p = entry?.path();
        if p.is_file() && is_sidecar_file(&p) {
            found.push(p);
        }
    }
    found.sort();
    match <[PathBuf; 1]>::try_from(found) {
        Ok([one]) => Ok(one),
        Err(found) if found.is_empty() => Err(EngineError::InvalidInput(format!(
            "{} holds no KOReader sidecar (a metadata.<ext>.lua file)",
            path.display()
        ))),
        Err(found) => {
            let names: Vec<String> = found
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            Err(EngineError::InvalidInput(format!(
                "{} holds a sidecar for each of {} books ({}); name the one you mean",
                path.display(),
                found.len(),
                names.join(", ")
            )))
        }
    }
}

fn collect_sidecars(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    collect_sidecars_at(path, out, 0)
}

fn collect_sidecars_at(path: &Path, out: &mut Vec<PathBuf>, depth: usize) -> Result<()> {
    if path.is_file() {
        if is_sidecar_file(path) {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }
    // `is_dir()` follows symlinks, so a link to an ancestor recurses forever; cap the depth.
    if depth >= MAX_LIBRARY_DEPTH {
        tracing::warn!(
            path = %path.display(),
            depth,
            "library walk hit its depth cap; not descending further"
        );
        return Ok(());
    }
    if path.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let p = entry?.path();
            // Never follow directory symlinks: it cannot reach sidecars the real tree lacks, and it
            // makes cycles impossible.
            let is_link = std::fs::symlink_metadata(&p)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if p.is_dir() {
                if is_link {
                    tracing::debug!(path = %p.display(), "skipping symlinked directory");
                    continue;
                }
                collect_sidecars_at(&p, out, depth + 1)?;
            } else if is_sidecar_file(&p) {
                out.push(p);
            }
        }
    }
    Ok(())
}

/// Is this one of KOReader's live sidecar files? `metadata.epub.lua.old` (a backup of a
/// previous state) must be excluded or deleted highlights resurrect. Bare `metadata.lua`
/// is excluded too: sidecars are always `metadata.<ext>.lua`, and KOReader ships a
/// `calibre.koplugin/metadata.lua` module that is not one.
pub fn is_sidecar_file(p: &Path) -> bool {
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(ext) = name
        .strip_prefix("metadata.")
        .and_then(|rest| rest.strip_suffix(".lua"))
    else {
        return false;
    };
    !ext.is_empty()
}

/// Match a sidecar to a library book: recorded `device_books` link, sibling ebook ISBN,
/// then the shared title/author matcher. Reads only `partial_md5`, `title` and `authors`
/// off `sc`, so a scan can call it from cached facts.
pub async fn match_book(
    storage: &Storage,
    sidecar_path: &Path,
    sc: &KoSidecar,
) -> Result<Option<(Book, MatchMethod)>> {
    match_book_in(storage, None, Some(sidecar_path), sc).await
}

/// [`match_book`], by `titles` where a pass that makes no book read them once. `sidecar_path` is
/// `None` for a sidecar that is not on this machine's disk.
pub(crate) async fn match_book_in(
    storage: &Storage,
    titles: Option<&TitleIndex>,
    sidecar_path: Option<&Path>,
    sc: &KoSidecar,
) -> Result<Option<(Book, MatchMethod)>> {
    // The recorded link goes first: it is not a guess, and it covers sidecars with no sibling
    // ebook (`hash`/`dir` layouts) and titles edited on either side.
    if let Some(md5) = &sc.partial_md5
        && let Some(book) = storage.find_book_by_partial_md5(md5).await?
    {
        return Ok(Some((book, MatchMethod::Md5)));
    }

    if let Some(sdr_dir) = sidecar_path.and_then(Path::parent)
        && sdr_dir.extension().and_then(|e| e.to_str()) == Some("sdr")
        && let (Some(parent), Some(stem)) = (sdr_dir.parent(), sdr_dir.file_stem())
    {
        let exts = crate::files::EPUB_FORMATS
            .iter()
            .flat_map(|f| [f.to_string(), f.to_uppercase()]);
        for ext in exts {
            let candidate = parent.join(format!("{}.{ext}", stem.to_string_lossy()));
            if candidate.is_file()
                && let Ok(Some(isbn)) = crate::epub::epub_info(&candidate).map(|i| i.isbn)
                && let Some(book) = storage.find_book_by_isbn(&isbn).await?
            {
                return Ok(Some((book, MatchMethod::Isbn)));
            }
        }
    }

    let mut scored = title_scores(storage, titles, sc).await?;
    if scored.first().is_some_and(|s| s.can_auto) {
        return Ok(Some((scored.remove(0).book, MatchMethod::Title)));
    }
    Ok(None)
}

async fn title_scores(
    storage: &Storage,
    titles: Option<&TitleIndex>,
    sc: &KoSidecar,
) -> Result<Vec<Scored>> {
    let authors = split_authors(sc.authors.as_deref());
    let query = Query::new(sc.title.as_deref(), &authors);
    match titles {
        Some(titles) => scored(storage, titles.matches(&query)).await,
        None => scores_for(storage, &query).await,
    }
}

pub(crate) struct Scored {
    pub score: f64,
    pub can_auto: bool,
    pub book: Book,
    pub removed: bool,
}

/// The scan, given whatever the other system knows. The one matcher for every source.
/// Coincidental matches are absent from the result, not present with a low score: only books
/// scoring at least [`CANDIDATE_MIN`], the least a caller links or offers.
pub(crate) async fn scores_for(storage: &Storage, query: &Query<'_>) -> Result<Vec<Scored>> {
    let Some(prepared) = Prepared::new(query) else {
        return Ok(Vec::new());
    };
    // Every book, uncapped, those in Recently deleted too: a book left out would get a
    // duplicate, not a match.
    let mut found = Vec::new();
    for (id, title, authors) in storage.every_title().await? {
        if let Some(theirs) = Prepared::new(&Query::new(title.as_deref(), &authors))
            && let Some(v) = prepared.compare_prepared(&theirs)
            && v.score >= CANDIDATE_MIN
        {
            found.push((id, v));
        }
    }
    // `total_cmp`: a NaN must not panic mid-import. Ties break on book id for a stable order.
    found.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then(a.0.cmp(&b.0)));
    scored(storage, found).await
}

/// Every book of the library, those in Recently deleted too, in a [`TitleIndex`]: for a pass
/// that matches many titles and makes no book.
pub(crate) async fn title_index(storage: &Storage) -> Result<TitleIndex> {
    let mut index = TitleIndex::default();
    for (id, title, authors) in storage.every_title().await? {
        index.note(id, title.as_deref(), &authors);
    }
    Ok(index)
}

/// The books `found`, as [`scores_for`] gives them.
pub(crate) async fn scored(storage: &Storage, found: Vec<(i64, Verdict)>) -> Result<Vec<Scored>> {
    let mut scored = Vec::with_capacity(found.len());
    for (id, v) in found {
        let Some(book) = storage.get_book(id).await? else {
            continue;
        };
        scored.push(Scored {
            score: v.score,
            can_auto: v.can_auto,
            removed: storage.is_removed(id).await?,
            book,
        });
    }
    Ok(scored)
}

pub(crate) fn band(scored: Vec<Scored>) -> Vec<MatchCandidate> {
    scored
        .into_iter()
        .filter(|s| !s.can_auto && s.score >= CANDIDATE_MIN)
        .filter_map(|s| {
            Some(MatchCandidate {
                book_id: s.book.id?,
                title: s.book.display_title().to_string(),
                authors_display: s.book.authors_in_display_order(),
                publish_year: s.book.publish_year,
                score: s.score,
                in_recently_deleted: s.removed,
            })
        })
        .collect()
}

pub async fn match_candidates(storage: &Storage, sc: &KoSidecar) -> Result<Vec<MatchCandidate>> {
    match_candidates_in(storage, None, sc).await
}

/// [`match_candidates`], by `titles` as [`match_book_in`].
pub(crate) async fn match_candidates_in(
    storage: &Storage,
    titles: Option<&TitleIndex>,
    sc: &KoSidecar,
) -> Result<Vec<MatchCandidate>> {
    Ok(band(title_scores(storage, titles, sc).await?))
}

pub async fn import(storage: &Storage, path: &Path, dry_run: bool) -> Result<ImportReport> {
    import_for_device(storage, path, dry_run, None).await
}

/// [`import`] for a known paired reader: each copy's `reader` place records the device id
/// in `detail` (filled when empty, never overwritten with `None`).
pub async fn import_for_device(
    storage: &Storage,
    path: &Path,
    dry_run: bool,
    device_id: Option<&str>,
) -> Result<ImportReport> {
    let mut report = ImportReport::default();
    let sidecars = find_sidecars(path)?;
    if sidecars.is_empty() {
        tracing::warn!(path = %path.display(), "no KOReader sidecars found");
        report
            .warnings
            .push(Diagnostic::no_sidecars_found(path.to_path_buf()));
        return Ok(report);
    }

    // An import makes no book: the library's titles are read once for every sidecar.
    let titles = title_index(storage).await?;
    for sidecar_path in sidecars {
        let src = match std::fs::read_to_string(&sidecar_path) {
            Ok(src) => src,
            Err(e) => {
                let err = EngineError::from(e);
                tracing::warn!(path = %sidecar_path.display(), error = %err, "sidecar unreadable");
                report
                    .warnings
                    .push(Diagnostic::sidecar_unreadable(sidecar_path, &err));
                continue;
            }
        };
        let sc = match parse_sidecar(&src) {
            Ok(sc) => sc,
            Err(e) => {
                tracing::warn!(path = %sidecar_path.display(), error = %e, "sidecar unparsable");
                report
                    .warnings
                    .push(Diagnostic::sidecar_unparsable(sidecar_path, &e));
                continue;
            }
        };
        let Some((book, matched_by)) =
            match_book_in(storage, Some(&titles), Some(&sidecar_path), &sc).await?
        else {
            let candidates = match_candidates_in(storage, Some(&titles), &sc).await?;
            report.unmatched.push(UnmatchedSidecar {
                path: sidecar_path,
                title: sc.title,
                partial_md5: sc.partial_md5,
                candidates,
            });
            continue;
        };
        let stats = import_matched(
            storage,
            (&book, matched_by),
            &sc,
            &sidecar_path,
            dry_run,
            device_id,
            &mut report.warnings,
        )
        .await?;
        report.imported.push(stats);
    }
    Ok(report)
}

/// Brings one sidecar across from a reader: into the book [`match_book`] finds, else into a book
/// made from it. The one rule for a cable and for the network. `on_disk` says `origin` is a path
/// on this machine, so the ebook beside it may be looked at; a name a reader sent never is.
pub(crate) async fn pull_sidecar(
    storage: &Storage,
    src: &str,
    origin: &Path,
    on_disk: bool,
    device_id: Option<&str>,
) -> Result<PullReport> {
    let sc = parse_sidecar(src)?;
    let Some((book, matched_by)) =
        match_book_in(storage, None, on_disk.then_some(origin), &sc).await?
    else {
        return pull_into_its_own_book(storage, &sc, origin, device_id).await;
    };
    let mut warnings = Vec::new();
    let stats = import_matched(
        storage,
        (&book, matched_by),
        &sc,
        origin,
        false,
        device_id,
        &mut warnings,
    )
    .await?;
    Ok(PullReport { stats, warnings })
}

/// Imports a sidecar into the book it matched.
async fn import_matched(
    storage: &Storage,
    (book, matched_by): (&Book, MatchMethod),
    sc: &KoSidecar,
    sidecar_path: &Path,
    dry_run: bool,
    device_id: Option<&str>,
    warnings: &mut Vec<Diagnostic>,
) -> Result<BookImportStats> {
    let book_id = book
        .id
        .ok_or_else(|| EngineError::Other("matched book has no id".into()))?;
    // Record the link so the next import matches on md5, not an editable title. Not in `dry_run`.
    if !dry_run && let Some(md5) = &sc.partial_md5 {
        storage
            .link_device_book(md5, book_id, LinkedBy::Auto)
            .await?;
    }
    let target = ImportTarget {
        book_id,
        book_title: book.display_title().to_string(),
        matched_by,
    };
    import_into(
        storage,
        target,
        sc,
        sidecar_path,
        dry_run,
        device_id,
        warnings,
    )
    .await
}

struct ImportTarget {
    book_id: i64,
    book_title: String,
    matched_by: MatchMethod,
}

/// Counts into `stats` what importing `h` would do, writing nothing.
async fn count_dry_run(
    storage: &Storage,
    book_id: i64,
    h: &NewHighlight,
    mark: Option<HighlightMark>,
    revision: Revision,
    stats: &mut BookImportStats,
) -> Result<()> {
    if storage.highlight_exists(book_id, h).await? {
        // A dry run must count a device edit as updated, or it disagrees with the import.
        if storage.device_copy_changes(book_id, h, mark).await? {
            stats.updated += 1;
        } else {
            stats.skipped += 1;
        }
        return Ok(());
    }
    match revision {
        Revision::Later(_) => stats.updated += 1,
        Revision::Earlier => stats.skipped += 1,
        Revision::Unrelated => {
            stats.inserted += 1;
            if single_word(&h.text).is_some() {
                stats.flashcards += 1;
            }
        }
    }
    Ok(())
}

/// Writes one of a sidecar's highlights as `revision` stands it to the book's, and counts it.
async fn write_highlight(
    storage: &Storage,
    book_id: i64,
    h: &NewHighlight,
    mark: Option<HighlightMark>,
    revision: Revision,
    copy_id: Option<i64>,
    stats: &mut BookImportStats,
) -> Result<()> {
    let revision = match revision {
        Revision::Later(_) if storage.move_device_highlight(book_id, h).await?.is_some() => {
            if let Some(copy_id) = copy_id {
                storage.stamp_highlight_copy(book_id, h, copy_id).await?;
            }
            storage.refresh_device_fields(book_id, h).await?;
            storage.set_device_mark(book_id, h, mark).await?;
            stats.updated += 1;
            return Ok(());
        }
        // Something wrote the highlight after its revision was asked (a sync, another import):
        // it is judged as it stands now, and never added beside the version that moved it.
        Revision::Later(_) => storage.device_revision(book_id, h).await?,
        other => other,
    };
    // A copy of the highlight from before a later move: what it says is out of date. One still
    // later after its move found nothing to move was written twice meanwhile, and is left to
    // the next import.
    if revision != Revision::Unrelated {
        stats.skipped += 1;
        return Ok(());
    }
    match storage.insert_highlight_in(book_id, h, copy_id).await? {
        None => {
            if let Some(copy_id) = copy_id {
                storage.stamp_highlight_copy(book_id, h, copy_id).await?;
            }
            let refreshed = storage.refresh_device_fields(book_id, h).await?;
            if storage.set_device_mark(book_id, h, mark).await? || refreshed {
                stats.updated += 1;
            } else {
                stats.skipped += 1;
            }
        }
        Some(highlight_id) => {
            storage.set_device_mark(book_id, h, mark).await?;
            stats.inserted += 1;
            if let Some(word) = single_word(&h.text) {
                let context = h.note.as_deref().or(h.chapter.as_deref());
                if storage
                    .insert_flashcard(book_id, Some(highlight_id), &word, context)
                    .await?
                {
                    stats.flashcards += 1;
                }
            }
        }
    }
    Ok(())
}

/// Write one parsed sidecar's highlights into a chosen book, each through [`write_highlight`],
/// the single place the insert/refresh/skip decision is made, so both import paths count
/// identically.
async fn import_into(
    storage: &Storage,
    target: ImportTarget,
    sc: &KoSidecar,
    sidecar_path: &Path,
    dry_run: bool,
    device_id: Option<&str>,
    warnings: &mut Vec<Diagnostic>,
) -> Result<BookImportStats> {
    let ImportTarget {
        book_id,
        book_title,
        matched_by,
    } = target;

    let summary = sc.summary.as_ref();
    let status = summary.and_then(|s| s.status.clone());
    if let Some(KoStatus::Other(value)) = &status {
        tracing::warn!(
            path = %sidecar_path.display(),
            status = %value,
            "unknown KOReader status; imported as-is"
        );
        warnings.push(Diagnostic::unknown_device_status(
            sidecar_path.to_path_buf(),
            value,
        ));
    }

    if sc.unsupported_anchors > 0 {
        // A count and a path, never the text: highlights are private reading, `trace!` at most.
        tracing::warn!(
            path = %sidecar_path.display(),
            entries = sc.unsupported_anchors,
            "sidecar highlights are anchored to a table that is not a page and a point on it"
        );
        warnings.push(Diagnostic::sidecar_anchors_unsupported(
            sidecar_path.to_path_buf(),
            sc.unsupported_anchors,
        ));
    }
    if sc.unreadable_versions > 0 {
        tracing::warn!(
            path = %sidecar_path.display(),
            entries = sc.unreadable_versions,
            "sidecar highlights whose datetime_updated is not a time; read as unchanged since made"
        );
    }

    let mut stats = BookImportStats {
        book_id,
        book_title,
        inserted: 0,
        updated: 0,
        skipped: 0,
        flashcards: 0,
        matched_by,
        percent_finished: sc.percent_finished,
        status,
        rating: summary.and_then(|s| s.rating),
    };
    let copy_id = match (&sc.partial_md5, dry_run) {
        (Some(md5), false) => reader_copy(storage, book_id, md5, device_id).await?,
        _ => None,
    };
    let alone = made_alone(&sc.highlights);
    for h in &sc.highlights {
        let mark = sc.marks.get(&h.identity_hash()).copied();
        let revision = revision_of(storage, book_id, h, &alone).await?;
        if dry_run {
            count_dry_run(storage, book_id, h, mark, revision, &mut stats).await?;
            continue;
        }
        write_highlight(storage, book_id, h, mark, revision, copy_id, &mut stats).await?;
    }
    if !dry_run {
        persist_device_state(storage, book_id, sc, &stats).await?;
    }

    // `summary.note` is the user's private review: never log it above `trace!`. Status,
    // rating and progress are device state and fine to log.
    tracing::info!(
        book_id,
        inserted = stats.inserted,
        updated = stats.updated,
        skipped = stats.skipped,
        flashcards = stats.flashcards,
        matched_by = %stats.matched_by,
        status = stats.status.as_ref().map(|s| s.to_string()),
        rating = stats.rating,
        percent_finished = stats.percent_finished,
        dry_run,
        "imported sidecar"
    );
    let added = stats.inserted + stats.updated + stats.flashcards > 0;
    if let Some(said) = storage
        .pulled_into(book_id, added, dry_run, storage.removal_now())
        .await?
    {
        warnings.push(said);
    }
    Ok(stats)
}

/// Find or create the copy a KOReader file is, through its `reader` place. `None` when
/// the place belongs to a copy of a different book.
/// One file is one copy: an existing own `file` copy takes the `reader` place, and only a
/// book with none gets a new copy. Idempotent; never touches `have_now`.
async fn reader_copy(
    storage: &Storage,
    book_id: i64,
    partial_md5: &str,
    device_id: Option<&str>,
) -> Result<Option<i64>> {
    if let Some(copy) = storage
        .copy_for_place(PlaceKind::Reader, partial_md5)
        .await?
    {
        if copy.book_id != book_id {
            return Ok(None);
        }
        if let Some(device_id) = device_id
            && copy.places.iter().any(|p| {
                p.kind == PlaceKind::Reader && p.reference == partial_md5 && p.detail.is_none()
            })
        {
            storage
                .set_place_detail(PlaceKind::Reader, partial_md5, Some(device_id))
                .await?;
        }
        storage
            .refresh_place(PlaceKind::Reader, partial_md5, None, None)
            .await?;
        return Ok(Some(copy.id));
    }
    let copy_id = match storage
        .copies_for_book(book_id)
        .await?
        .into_iter()
        .find(|c| c.form == Some(CopyForm::File) && c.tenure == Tenure::Own)
    {
        Some(c) => c.id,
        None => {
            storage
                .create_copy(&NewCopy::new(
                    book_id,
                    Some(CopyForm::File),
                    Tenure::Own,
                    LearnedFrom::Koreader,
                ))
                .await?
                .id
        }
    };
    let mut place = NewPlace::new(PlaceKind::Reader, partial_md5);
    place.detail = device_id.map(str::to_string);
    Ok(match storage.attach_place(copy_id, &place).await? {
        PlaceAttach::OtherBook { .. } => None,
        _ => Some(copy_id),
    })
}

/// Mirror what is new in the sidecar's reading state onto a reading and attribute the imported
/// highlights. Opens a reading (at the earliest `datetime`) only when the sidecar carries device
/// state and the book has none, so re-import stays idempotent. Never called under `dry_run`.
async fn persist_device_state(
    storage: &Storage,
    book_id: i64,
    sc: &KoSidecar,
    stats: &BookImportStats,
) -> Result<()> {
    let report = DeviceReport {
        status: stats.status.clone(),
        percent: stats.percent_finished,
        rating: Some(stats.rating),
    };
    if report.is_silent() {
        return Ok(());
    }

    if let Some((last, news)) = device_news(storage, book_id, &report).await? {
        let started = sc
            .highlights
            .iter()
            .filter_map(|h| h.ko_datetime.as_deref())
            .filter_map(ko_datetime_to_unix)
            .min();
        storage.ensure_reading(book_id, started, "koreader").await?;
        storage.set_device_news(book_id, &news).await?;
        match device_effect(&last, &report) {
            DeviceEffect::Finish => {
                storage.finish_reading(book_id).await?;
            }
            DeviceEffect::PutDown => {
                storage.abandon_reading(book_id).await?;
            }
            DeviceEffect::PickUp => {
                storage.pick_up_reading(book_id).await?;
            }
            DeviceEffect::Nothing => {}
        }
    }

    storage.attribute_highlights(book_id).await?;
    Ok(())
}

/// What a sidecar says about a book. An absent status or percent says nothing, so it keeps the last
/// one; an absent rating is one the reader cleared. `rating: None` is a rating not known at all
/// (a device scan's cached facts carry none), which is never news.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DeviceReport {
    pub(crate) status: Option<KoStatus>,
    pub(crate) percent: Option<f64>,
    pub(crate) rating: Option<Option<i64>>,
}

impl DeviceReport {
    fn is_silent(&self) -> bool {
        self.status.is_none() && self.percent.is_none() && self.rating.flatten().is_none()
    }
}

/// The device's last report on the book; see `Storage::last_device_report`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct LastReport {
    status: Option<KoStatus>,
    percent: Option<f64>,
    rating: Option<i64>,
}

/// What a sync of `report` would write, with the last report the write is judged against; `None`
/// when it would change nothing. The sync acts on it and a device scan asks it, so a scan calls a
/// row's reading state changed exactly when a sync of that row would write.
pub(crate) async fn device_news(
    storage: &Storage,
    book_id: i64,
    report: &DeviceReport,
) -> Result<Option<(LastReport, DeviceNews)>> {
    if report.is_silent() {
        return Ok(None);
    }
    let last = storage
        .last_device_report(book_id)
        .await?
        .map(|r| LastReport {
            status: r.status.as_deref().map(KoStatus::from),
            percent: r.percent,
            rating: r.rating,
        })
        .unwrap_or_default();
    let news = DeviceNews {
        status: report
            .status
            .clone()
            .filter(|s| last.status.as_ref() != Some(s)),
        percent: report.percent.filter(|p| last.percent != Some(*p)),
        rating: report.rating.filter(|r| *r != last.rating),
    };
    if news.is_empty() {
        return Ok(None);
    }
    // `None`: no reading yet, and the sync opens one for the news to land on.
    let lands = storage.device_news_differs(book_id, &news).await?;
    Ok((lands != Some(false)).then_some((last, news)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceEffect {
    Finish,
    PutDown,
    PickUp,
    Nothing,
}

/// A sync changes the reading's state only for what is new on the device since its last report, so a
/// pause, pick-up or reread made in the app stands until the device says something different.
/// Compared with the device's own last report, never the app's page, which the reader may edit.
fn device_effect(last: &LastReport, now: &DeviceReport) -> DeviceEffect {
    let was = |s: KoStatus| last.status.as_ref() == Some(&s);
    match &now.status {
        Some(KoStatus::Complete) if was(KoStatus::Complete) => DeviceEffect::Nothing,
        Some(KoStatus::Complete) => DeviceEffect::Finish,
        Some(KoStatus::Abandoned) if was(KoStatus::Abandoned) => DeviceEffect::Nothing,
        Some(KoStatus::Abandoned) => DeviceEffect::PutDown,
        Some(KoStatus::Reading) if was(KoStatus::Abandoned) => DeviceEffect::PickUp,
        Some(KoStatus::Reading) | Some(KoStatus::Other(_)) | None => {
            match (last.percent, now.percent) {
                (Some(was), Some(is)) if was != is => DeviceEffect::PickUp,
                _ => DeviceEffect::Nothing,
            }
        }
    }
}

/// Create a book from a sidecar's own metadata and import its highlights. Fully offline:
/// no ISBN, cover or description.
/// Idempotency comes from `device_books` keyed on `partial_md5`: `upsert_book` would insert
/// a second book each time for an ISBN-less one.
pub async fn import_book_from_sidecar(storage: &Storage, sidecar: &Path) -> Result<PullReport> {
    import_book_from_sidecar_for_device(storage, sidecar, None).await
}

pub async fn import_book_from_sidecar_for_device(
    storage: &Storage,
    sidecar: &Path,
    device_id: Option<&str>,
) -> Result<PullReport> {
    // One file the user chose: an unreadable or unparsable sidecar is an error, not a warning.
    let src = std::fs::read_to_string(sidecar)?;
    import_book_from_sidecar_src_for_device(storage, &src, sidecar, device_id).await
}

/// [`import_book_from_sidecar`] with the bytes supplied. `origin` names the source for
/// diagnostics only.
pub async fn import_book_from_sidecar_src(
    storage: &Storage,
    src: &str,
    origin: &Path,
) -> Result<PullReport> {
    import_book_from_sidecar_src_for_device(storage, src, origin, None).await
}

pub async fn import_book_from_sidecar_src_for_device(
    storage: &Storage,
    src: &str,
    origin: &Path,
    device_id: Option<&str>,
) -> Result<PullReport> {
    pull_into_its_own_book(storage, &parse_sidecar(src)?, origin, device_id).await
}

/// Imports a sidecar into the book its checksum is linked to, else into a new one.
async fn pull_into_its_own_book(
    storage: &Storage,
    sc: &KoSidecar,
    sidecar: &Path,
    device_id: Option<&str>,
) -> Result<PullReport> {
    let mut warnings = Vec::new();
    let (book_id, matched_by) = match sc.partial_md5.as_deref() {
        Some(md5) => match storage.find_book_by_partial_md5(md5).await? {
            Some(book) => {
                let id = book
                    .id
                    .ok_or_else(|| EngineError::Other("linked book has no id".into()))?;
                (id, MatchMethod::Md5)
            }
            None => {
                let id = storage
                    .upsert_book(&book_from_sidecar(sc), Some(Source::KOReader))
                    .await?;
                storage.link_device_book(md5, id, LinkedBy::Auto).await?;
                (id, MatchMethod::New)
            }
        },
        None => {
            tracing::warn!(
                path = %sidecar.display(),
                "sidecar has no partial_md5_checksum; the pulled book cannot be de-duplicated"
            );
            warnings.push(Diagnostic::sidecar_not_identified(sidecar.to_path_buf()));
            (
                storage
                    .upsert_book(&book_from_sidecar(sc), Some(Source::KOReader))
                    .await?,
                MatchMethod::New,
            )
        }
    };

    let book_title = storage
        .get_book(book_id)
        .await?
        .map(|b| b.display_title().to_string())
        .unwrap_or_default();
    let target = ImportTarget {
        book_id,
        book_title,
        matched_by,
    };
    let stats = import_into(
        storage,
        target,
        sc,
        sidecar,
        false,
        device_id,
        &mut warnings,
    )
    .await?;
    Ok(PullReport { stats, warnings })
}

/// The book a sidecar describes: `stats` first, then `doc_props`; only `stats` has `pages`.
fn book_from_sidecar(sc: &KoSidecar) -> Book {
    let stats = sc.stats.as_ref();
    let pick = |from_stats: Option<&String>, from_props: Option<&String>| {
        from_stats
            .or(from_props)
            .map(|s| s.as_str())
            .and_then(meaningful)
            .map(str::to_string)
    };
    Book {
        title: pick(stats.and_then(|s| s.title.as_ref()), sc.title.as_ref()),
        authors: split_authors(
            stats
                .and_then(|s| s.authors.as_deref())
                .or(sc.authors.as_deref()),
        ),
        language: pick(
            stats.and_then(|s| s.language.as_ref()),
            sc.language.as_ref(),
        ),
        page_count: stats.and_then(|s| s.pages).or(sc.doc_pages),
        ..Default::default()
    }
}

/// KOReader writes the literal `N/A` where it has no value; treat it as absent.
fn meaningful(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty() && !s.eq_ignore_ascii_case("n/a")).then_some(s)
}

fn split_authors(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| {
        s.lines()
            .filter_map(meaningful)
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// Record a sidecar-book decision as `Manual`, repointing any existing link; a library
/// scan must never do either.
pub async fn link_sidecar(storage: &Storage, partial_md5: &str, book_id: i64) -> Result<()> {
    if storage.get_book(book_id).await?.is_none() {
        return Err(EngineError::NotFound(format!("book id {book_id}")));
    }
    storage
        .set_device_link(partial_md5, book_id, LinkedBy::Manual)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODERN: &str = r#"
return {
    ["annotations"] = {
        [1] = {
            ["chapter"] = "Chapter One",
            ["datetime"] = "2026-01-05 21:14:08",
            ["drawer"] = "lighten",
            ["color"] = "yellow",
            ["page"] = "/body/DocFragment[8]/body/p[12]/text().0",
            ["pageno"] = 42,
            ["pos0"] = "/body/DocFragment[8]/body/p[12]/text().0",
            ["pos1"] = "/body/DocFragment[8]/body/p[12]/text().57",
            ["text"] = "We are all of us born in moral stupidity.",
            ["note"] = "Opening line - sets the whole register.",
        },
        [2] = {
            ["chapter"] = "Chapter Two",
            ["datetime"] = "2026-01-06 08:02:11",
            ["drawer"] = "lighten",
            ["pageno"] = 55,
            ["pos0"] = "/body/DocFragment[9]/body/p[4]/text().10",
            ["pos1"] = "/body/DocFragment[9]/body/p[4]/text().19",
            ["text"] = "middlemarch",
        },
        [3] = {
            -- plain bookmark, no pos0: must be skipped
            ["datetime"] = "2026-01-06 09:00:00",
            ["pageno"] = 60,
            ["text"] = "dogear",
        },
    },
    ["doc_props"] = {
        ["authors"] = "George Eliot",
        ["title"] = "Middlemarch",
        ["language"] = "en",
    },
    ["partial_md5_checksum"] = "0d6ba6c47caf63b8b3d1a2b3c4d5e6f7",
}
"#;

    const LEGACY: &str = r#"
return {
    ["highlight"] = {
        [42] = {
            [1] = {
                ["datetime"] = "2024-03-01 10:00:00",
                ["chapter"] = "I",
                ["text"] = "Someone must have been telling lies about Josef K.",
                ["pos0"] = "/body/DocFragment[3]/body/p[1]/text().0",
                ["pos1"] = "/body/DocFragment[3]/body/p[1]/text().49",
                ["drawer"] = "lighten",
            },
        },
        [77] = {
            [1] = {
                ["datetime"] = "2024-03-02 22:30:00",
                ["chapter"] = "III",
                ["text"] = "verdict",
                ["pos0"] = "/body/DocFragment[5]/body/p[9]/text().4",
                ["pos1"] = "/body/DocFragment[5]/body/p[9]/text().11",
            },
        },
    },
    ["bookmarks"] = {
        [1] = {
            ["datetime"] = "2024-03-01 10:00:00",
            ["notes"] = "Someone must have been telling lies about Josef K.",
            ["text"] = "Famous opening, guilt before act.",
        },
    },
    ["doc_props"] = {
        ["authors"] = "Franz Kafka",
        ["title"] = "The Trial",
    },
}
"#;

    #[test]
    fn parses_modern_annotations() {
        let sc = parse_sidecar(MODERN).unwrap();
        assert_eq!(sc.title.as_deref(), Some("Middlemarch"));
        assert_eq!(sc.authors.as_deref(), Some("George Eliot"));
        assert_eq!(
            sc.partial_md5.as_deref(),
            Some("0d6ba6c47caf63b8b3d1a2b3c4d5e6f7")
        );
        assert_eq!(sc.highlights.len(), 2);
        let h = &sc.highlights[0];
        assert_eq!(h.text, "We are all of us born in moral stupidity.");
        assert_eq!(h.page, Some(42));
        assert_eq!(
            h.note.as_deref(),
            Some("Opening line - sets the whole register.")
        );
        assert_eq!(sc.highlights[1].text, "middlemarch");
        assert_eq!(sc.unsupported_anchors, 0);
    }

    #[test]
    fn a_page_and_a_point_are_read_and_a_table_without_them_is_counted() {
        const PDF: &str = r#"
return {
    ["annotations"] = {
        [1] = {
            ["datetime"] = "2026-05-02 11:15:00",
            ["drawer"] = "underscore",
            ["pageno"] = 3,
            ["pos0"] = { ["page"] = 3, ["rotation"] = 0, ["x"] = 96.5, ["y"] = 220.0, ["zoom"] = 1.4 },
            ["pos1"] = { ["page"] = 3, ["rotation"] = 0, ["x"] = 402.0, ["y"] = 236.5, ["zoom"] = 1.4 },
            ["text"] = "a passage on a scanned page",
        },
        [2] = {
            ["datetime"] = "2026-05-02 11:22:41",
            ["note"] = "a note goes with it",
            ["pageno"] = 4,
            ["pos0"] = { ["page"] = 4, ["x"] = 72.0, ["y"] = 118.25 },
            ["text"] = "a second passage",
        },
        [3] = {
            -- a plain bookmark: no pos0 at all, and not a lost highlight
            ["datetime"] = "2026-05-03 09:40:00",
            ["pageno"] = 10,
            ["text"] = "in III",
        },
        [4] = {
            -- no text: it would not have imported whatever its anchor was, so
            -- counting it would overstate what the anchor cost
            ["datetime"] = "2026-05-03 09:41:00",
            ["pos0"] = { ["page"] = 11, ["x"] = 1.0, ["y"] = 2.0 },
        },
        [5] = {
            ["datetime"] = "2026-05-03 09:42:00",
            ["pos0"] = { ["page"] = 12, ["y"] = 2.0 },
            ["text"] = "no point on the page",
        },
        [6] = {
            ["datetime"] = "2026-05-03 09:43:00",
            ["pos0"] = { ["page"] = 0, ["x"] = 1.0, ["y"] = 2.0 },
            ["text"] = "no page",
        },
    },
    ["doc_props"] = { ["title"] = "A Scanned Monograph" },
}
"#;
        let sc = parse_sidecar(PDF).unwrap();
        let places: Vec<_> = sc
            .highlights
            .iter()
            .map(|h| (h.page, h.pos0.as_deref(), h.pos1.as_deref()))
            .collect();
        assert_eq!(
            places,
            [
                (Some(3), Some("3:96.5,220"), Some("3:402,236.5")),
                (Some(4), Some("4:72,118.25"), None),
            ]
        );
        assert!(
            sc.highlights
                .iter()
                .all(|h| is_page_point(h.pos0.as_deref().unwrap()))
        );
        assert_eq!(
            sc.highlights[1].note.as_deref(),
            Some("a note goes with it")
        );
        assert_eq!(
            sc.unsupported_anchors, 2,
            "the bookmark and the text-less entry are not lost highlights"
        );
        assert_eq!(
            sc.marks.get(&sc.highlights[0].identity_hash()),
            Some(&HighlightMark::Underline)
        );
        assert_eq!(sc.marks.get(&sc.highlights[1].identity_hash()), None);
    }

    #[test]
    fn a_drawer_says_what_kind_of_mark_it_is() {
        const DRAWN: &str = r#"
return {
    ["annotations"] = {
        [1] = { ["text"] = "a", ["pos0"] = "/body/p[1]/text().0", ["drawer"] = "lighten" },
        [2] = { ["text"] = "b", ["pos0"] = "/body/p[2]/text().0", ["drawer"] = "invert" },
        [3] = { ["text"] = "c", ["pos0"] = "/body/p[3]/text().0", ["drawer"] = "underscore" },
        [4] = { ["text"] = "d", ["pos0"] = "/body/p[4]/text().0", ["drawer"] = "strikeout" },
        [5] = { ["text"] = "e", ["pos0"] = "/body/p[5]/text().0", ["drawer"] = "sparkle" },
        [6] = { ["text"] = "f", ["pos0"] = "/body/p[6]/text().0" },
    },
}
"#;
        let sc = parse_sidecar(DRAWN).unwrap();
        let marks: Vec<_> = sc
            .highlights
            .iter()
            .map(|h| sc.marks.get(&h.identity_hash()).copied())
            .collect();
        use HighlightMark::*;
        assert_eq!(
            marks,
            [
                Some(Highlight),
                Some(Highlight),
                Some(Underline),
                Some(Strikeout),
                None,
                None
            ]
        );
        assert!(
            sc.highlights
                .iter()
                .all(|h| !is_page_point(h.pos0.as_deref().unwrap()))
        );
    }

    #[test]
    fn only_a_page_a_colon_and_two_numbers_are_a_page_point() {
        for point in [
            "3:96.5,220",
            "12:0,0",
            "1:-4.5,1e3",
            "3:96.5,220@90",
            "3:96.5,220@1",
        ] {
            assert!(is_page_point(point), "{point}");
        }
        for not in [
            "/body/DocFragment[8]/body/p[12]/text().0",
            "7",
            "",
            "0:1,2",
            "3:96.5",
            "x:1,2",
            "3:a,b",
            "3:1,2,3",
            "3:inf,2",
            "3:NaN,2",
            "3:1,2@",
            "3:1,2@0",
            "3:1,2@45",
            "3:1,2@90@90",
            "4294967296:1,2",
        ] {
            assert!(!is_page_point(not), "{not}");
        }
    }

    /// One highlight whose `pos0` and `pos1` are the given Lua tables.
    fn paged(pos0: &str, pos1: &str) -> KoSidecar {
        parse_sidecar(&format!(
            r#"return {{
    ["annotations"] = {{
        [1] = {{
            ["datetime"] = "2026-05-02 11:15:00",
            ["pageno"] = 3,
            ["pos0"] = {pos0},
            ["pos1"] = {pos1},
            ["text"] = "a passage on a scanned page",
        }},
    }},
}}"#
        ))
        .unwrap()
    }

    #[test]
    fn a_turn_koreader_wrote_is_kept_beside_the_point() {
        let end = r#"{ ["page"] = 3, ["x"] = 402, ["y"] = 236.5 }"#;
        for (turn, stored) in [
            ("", "3:96.5,220"),
            (r#"["rotation"] = 0,"#, "3:96.5,220"),
            (r#"["rotation"] = 90,"#, "3:96.5,220@90"),
            (r#"["rotation"] = 180,"#, "3:96.5,220@180"),
            (r#"["rotation"] = 270,"#, "3:96.5,220@270"),
            (r#"["rotation"] = 1,"#, "3:96.5,220@1"),
        ] {
            let pos0 =
                format!(r#"{{ ["page"] = 3, {turn} ["x"] = 96.5, ["y"] = 220, ["zoom"] = 2.3 }}"#);
            let sc = paged(&pos0, end);
            assert_eq!(sc.unsupported_anchors, 0, "{turn}");
            assert_eq!(sc.highlights[0].pos0.as_deref(), Some(stored), "{turn}");
            assert!(is_page_point(stored));
        }
        let turned = paged(
            r#"{ ["page"] = 3, ["rotation"] = 90, ["x"] = 96.5, ["y"] = 220 }"#,
            r#"{ ["page"] = 3, ["rotation"] = 90, ["x"] = 402, ["y"] = 236.5 }"#,
        );
        assert_eq!(turned.highlights[0].pos1.as_deref(), Some("3:402,236.5@90"));
        // The same point read upright and turned is two places, so two highlights.
        assert_ne!(
            turned.highlights[0].identity_hash(),
            paged(r#"{ ["page"] = 3, ["x"] = 96.5, ["y"] = 220 }"#, end).highlights[0]
                .identity_hash()
        );
    }

    #[test]
    fn what_koreader_never_writes_is_lost_rather_than_guessed() {
        let end = r#"{ ["page"] = 3, ["x"] = 402, ["y"] = 236.5 }"#;
        for pos0 in [
            r#"{ ["page"] = 3.5, ["x"] = 1.5, ["y"] = 2.5 }"#,
            r#"{ ["page"] = "3", ["x"] = 1.5, ["y"] = 2.5 }"#,
            r#"{ ["page"] = 4294967296, ["x"] = 1.5, ["y"] = 2.5 }"#,
            r#"{ ["page"] = 1e300, ["x"] = 1.5, ["y"] = 2.5 }"#,
            r#"{ ["page"] = -2, ["x"] = 1.5, ["y"] = 2.5 }"#,
            r#"{ ["page"] = 3, ["x"] = "96.5", ["y"] = 220 }"#,
            r#"{ ["page"] = 3, ["x"] = 1e300, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["x"] = -1e7, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["x"] = 1e-300, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["x"] = 0/0, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["x"] = 1/0, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["x"] = { 1 }, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["rotation"] = 45, ["x"] = 1, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["rotation"] = "90", ["x"] = 1, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["rotation"] = 90.5, ["x"] = 1, ["y"] = 2 }"#,
        ] {
            let sc = paged(pos0, end);
            assert!(sc.highlights.is_empty(), "{pos0} gave {:?}", sc.highlights);
            assert_eq!(sc.unsupported_anchors, 1, "{pos0}");
        }
        // What only looks unlike KOReader's numbers is still a number it could write.
        for (pos0, stored) in [
            (
                r#"{ ["page"] = 3.0, ["x"] = 1.5, ["y"] = 2.5 }"#,
                "3:1.5,2.5",
            ),
            (r#"{ ["page"] = 3, ["x"] = -0.0, ["y"] = 2 }"#, "3:0,2"),
            (
                r#"{ ["page"] = 3, ["x"] = 0.1 + 0.2, ["y"] = -999999.5 }"#,
                "3:0.30000000000000004,-999999.5",
            ),
        ] {
            let sc = paged(pos0, end);
            assert_eq!(sc.highlights[0].pos0.as_deref(), Some(stored), "{pos0}");
        }
        // A bad end loses the end only, as before.
        let sc = paged(
            r#"{ ["page"] = 3, ["x"] = 1, ["y"] = 2 }"#,
            r#"{ ["page"] = 3, ["x"] = 1e300, ["y"] = 2 }"#,
        );
        assert_eq!(sc.highlights[0].pos0.as_deref(), Some("3:1,2"));
        assert_eq!(sc.highlights[0].pos1, None);
    }

    #[test]
    fn a_legacy_paging_sidecar_reads_the_same_way() {
        const LEGACY_PDF: &str = r#"
return {
    ["highlight"] = {
        [7] = {
            [1] = {
                ["datetime"] = "2021-05-02 22:30:00",
                ["text"] = "an older passage on a scanned page",
                ["pos0"] = { ["page"] = 7, ["x"] = 10.0, ["y"] = 20.0 },
            },
            [2] = {
                ["datetime"] = "2021-05-02 22:31:00",
                ["text"] = "a passage with no point",
                ["pos0"] = { ["page"] = 7 },
            },
        },
    },
    ["doc_props"] = { ["title"] = "An Old Scan" },
}
"#;
        let sc = parse_sidecar(LEGACY_PDF).unwrap();
        assert_eq!(sc.highlights.len(), 1);
        assert_eq!(sc.highlights[0].pos0.as_deref(), Some("7:10,20"));
        assert_eq!(sc.highlights[0].page, Some(7));
        assert_eq!(sc.unsupported_anchors, 1);
    }

    #[test]
    fn only_a_table_anchor_changed_behaviour() {
        const ODD: &str = r#"
return {
    ["annotations"] = {
        [1] = { ["text"] = "numeric pos0", ["pos0"] = 7, ["pageno"] = 7 },
        [2] = { ["text"] = "empty pos0",   ["pos0"] = "", ["pageno"] = 8 },
    },
    ["doc_props"] = { ["title"] = "An Odd Book" },
}
"#;
        let sc = parse_sidecar(ODD).unwrap();
        assert_eq!(sc.unsupported_anchors, 0, "neither of these is a table");
        assert_eq!(sc.highlights.len(), 1, "the empty pos0 is still no anchor");
        assert_eq!(sc.highlights[0].pos0.as_deref(), Some("7"));
    }

    #[test]
    fn parses_legacy_highlight_map_with_bookmark_notes() {
        let sc = parse_sidecar(LEGACY).unwrap();
        assert_eq!(sc.title.as_deref(), Some("The Trial"));
        assert_eq!(sc.highlights.len(), 2);
        let first = &sc.highlights[0];
        assert_eq!(first.page, Some(42));
        assert_eq!(
            first.note.as_deref(),
            Some("Famous opening, guilt before act.")
        );
        assert_eq!(sc.highlights[1].text, "verdict");
        assert_eq!(sc.highlights[1].page, Some(77));
        assert_eq!(sc.highlights[1].note, None);
    }

    const DEVICE_STATE: &str = r#"
return {
    ["annotations"] = {
        [1] = {
            ["chapter"] = "Chapter 2",
            ["color"] = "gray",
            ["datetime"] = "2026-01-10 10:00:00",
            ["datetime_updated"] = "2026-01-10 10:00:11",
            ["drawer"] = "lighten",
            ["note"] = "typed 11 seconds after the highlight was made",
            ["page"] = "/body/DocFragment[12]/body/p[40]/text().120",
            ["pageno"] = 52,
            ["pos0"] = "/body/DocFragment[12]/body/p[40]/text().120",
            ["pos1"] = "/body/DocFragment[12]/body/p[40]/text().310",
            ["text"] = "a passage",
        },
    },
    ["doc_pages"] = 880,
    ["doc_props"] = { ["title"] = "Middlemarch", ["authors"] = "George Eliot" },
    ["partial_md5_checksum"] = "7d2a9e4c1b6f3058c2e4a6b8d0f1a3c5",
    ["percent_finished"] = 0.99772727272727,
    ["stats"] = {
        ["authors"] = "George Eliot",
        ["highlights"] = 12,
        ["language"] = "en",
        ["notes"] = 9,
        ["pages"] = 880,
        ["performance_in_pages"] = {},
        ["series"] = "N/A",
        ["title"] = "Middlemarch",
    },
    ["summary"] = {
        ["modified"] = "2026-01-20",
        ["rating"] = 5,
        ["status"] = "complete",
    },
}
"#;

    #[test]
    fn parses_the_devices_own_reading_state() {
        let sc = parse_sidecar(DEVICE_STATE).unwrap();

        assert_eq!(sc.percent_finished, Some(0.99772727272727));

        let summary = sc.summary.expect("summary");
        assert_eq!(summary.status, Some(KoStatus::Complete));
        assert_eq!(summary.rating, Some(5));
        assert_eq!(summary.modified.as_deref(), Some("2026-01-20"));
        assert_eq!(summary.note, None);

        let stats = sc.stats.expect("stats");
        assert_eq!(stats.title.as_deref(), Some("Middlemarch"));
        assert_eq!(stats.pages, Some(880));
        assert_eq!(stats.highlights, Some(12));
        assert_eq!(stats.notes, Some(9));
        assert_eq!(stats.md5, None);
        assert_eq!(stats.total_time_in_sec, None);
        assert_eq!(
            sc.partial_md5.as_deref(),
            Some("7d2a9e4c1b6f3058c2e4a6b8d0f1a3c5")
        );
    }

    /// KOReader never rewrites `datetime` (creation) and records edits in `datetime_updated`,
    /// which must stay out of the identity hash.
    #[test]
    fn parses_the_edit_timestamp_separately_from_the_creation_one() {
        let sc = parse_sidecar(DEVICE_STATE).unwrap();
        let h = &sc.highlights[0];
        assert_eq!(h.ko_datetime.as_deref(), Some("2026-01-10 10:00:00"));
        assert_eq!(
            h.ko_datetime_updated.as_deref(),
            Some("2026-01-10 10:00:11")
        );
    }

    #[test]
    fn a_completed_book_writes_percent_finished_as_an_integer() {
        let sc = parse_sidecar(r#"return { ["percent_finished"] = 1 }"#).unwrap();
        assert_eq!(sc.percent_finished, Some(1.0));
    }

    #[test]
    fn an_unknown_status_degrades_rather_than_failing() {
        let sc = parse_sidecar(r#"return { ["summary"] = { ["status"] = "tbr" } }"#)
            .expect("an unknown status must not fail the parse");
        let status = sc.summary.unwrap().status.unwrap();
        assert_eq!(status, KoStatus::Other("tbr".into()));
        assert!(status.is_unknown());
        assert_eq!(status.to_string(), "tbr");
        assert_eq!(KoStatus::from(status.to_string().as_str()), status);
    }

    #[test]
    fn every_known_status_round_trips() {
        for s in ["reading", "abandoned", "complete"] {
            let parsed = KoStatus::from(s);
            assert!(!parsed.is_unknown(), "{s} should be a known status");
            assert_eq!(parsed.to_string(), s);
        }
    }

    #[test]
    fn legacy_sidecars_still_carry_device_state() {
        let src = r#"
return {
    ["highlight"] = {
        [7] = { [1] = { ["datetime"] = "2021-05-02 22:30:00", ["text"] = "old",
                        ["pos0"] = "/body/p[7]/text().0" } },
    },
    ["doc_props"] = { ["title"] = "An Old Book" },
    ["percent_finished"] = 0.5,
    ["summary"] = { ["status"] = "abandoned", ["rating"] = 3 },
    ["stats"] = { ["md5"] = "deadbeef", ["total_time_in_sec"] = 7200 },
}
"#;
        let sc = parse_sidecar(src).unwrap();
        assert_eq!(sc.highlights.len(), 1, "legacy branch must still have run");
        assert_eq!(sc.percent_finished, Some(0.5));
        let summary = sc.summary.expect("summary");
        assert_eq!(summary.status, Some(KoStatus::Abandoned));
        assert_eq!(summary.rating, Some(3));
        let stats = sc.stats.expect("stats");
        assert_eq!(stats.md5.as_deref(), Some("deadbeef"));
        assert_eq!(stats.total_time_in_sec, Some(7200));
    }

    #[tokio::test]
    async fn a_recorded_md5_link_wins_over_a_fuzzy_title_match() {
        use crate::book::Book;

        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), DEVICE_STATE).unwrap();

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let book_id = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    authors: vec!["George Eliot".into()],
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();

        let first = import(&s, tmp.path(), false).await.unwrap();
        assert_eq!(first.imported[0].matched_by, MatchMethod::Title);

        sqlx::query("UPDATE books SET title = ? WHERE id = ?")
            .bind("Something Else Entirely")
            .bind(book_id)
            .execute(s.pool())
            .await
            .unwrap();

        let second = import(&s, tmp.path(), false).await.unwrap();
        assert_eq!(second.imported.len(), 1, "the link must survive a rename");
        assert_eq!(second.imported[0].matched_by, MatchMethod::Md5);
        assert_eq!(second.imported[0].book_id, book_id);
        assert_eq!(second.imported[0].inserted, 0, "still idempotent");
    }

    #[tokio::test]
    async fn a_dry_run_records_no_device_link() {
        use crate::book::Book;

        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), DEVICE_STATE).unwrap();

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        s.upsert_book(
            &Book {
                title: Some("Middlemarch".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

        import(&s, tmp.path(), true).await.unwrap();

        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM device_books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    async fn import_one(src: &str, title: &str, dry_run: bool) -> (Storage, i64) {
        use crate::book::Book;

        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join(format!("{title}.sdr"));
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), src).unwrap();

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s
            .upsert_book(
                &Book {
                    title: Some(title.into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        import(&s, tmp.path(), dry_run).await.unwrap();
        (s, id)
    }

    fn sidecar_with_status(status: &str, when: &str) -> String {
        format!(
            r#"
return {{
    ["annotations"] = {{
        [1] = {{
            ["datetime"] = "{when}",
            ["pos0"] = "/body/DocFragment[1]/body/p[1]/text().0",
            ["pos1"] = "/body/DocFragment[1]/body/p[1]/text().9",
            ["text"] = "a passage",
        }},
    }},
    ["doc_props"] = {{ ["title"] = "Middlemarch" }},
    ["percent_finished"] = 0.5,
    ["summary"] = {{ ["status"] = "{status}", ["rating"] = 4 }},
}}
"#
        )
    }

    #[tokio::test]
    async fn an_import_opens_a_reading_and_mirrors_the_device() {
        let (s, id) = import_one(DEVICE_STATE, "Middlemarch", false).await;

        let readings = s.list_readings(id).await.unwrap();
        assert_eq!(readings.len(), 1);
        let r = &readings[0];
        assert_eq!(r.source, "koreader");
        assert_eq!(r.ko_status.as_deref(), Some("complete"));
        assert_eq!(r.ko_percent, Some(0.99772727272727));
        assert_eq!(r.ko_rating, Some(5));
        // The earliest annotation starts the reading: KOReader does not record when a book was opened.
        assert_eq!(
            r.started_at,
            crate::storage::ko_datetime_to_unix("2026-01-10 10:00:00")
        );
        assert!(r.finished_at.is_some());
        assert_eq!(r.status, crate::storage::STATUS_FINISHED);

        let attributed: Option<i64> =
            sqlx::query_scalar("SELECT reading_id FROM highlights WHERE book_id = ?")
                .bind(id)
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(attributed, Some(r.id));

        let b = s.get_book(id).await.unwrap().unwrap();
        assert!(b.finished);
    }

    #[tokio::test]
    async fn every_device_status_maps_as_specified() {
        for (device, ours, closed) in [
            ("reading", crate::storage::STATUS_READING, false),
            ("abandoned", crate::storage::STATUS_ABANDONED, false),
            ("complete", crate::storage::STATUS_FINISHED, true),
            ("tbr", crate::storage::STATUS_READING, false),
        ] {
            let src = sidecar_with_status(device, "2026-01-05 21:14:08");
            let (s, id) = import_one(&src, "Middlemarch", false).await;
            let r = &s.list_readings(id).await.unwrap()[0];
            assert_eq!(r.status, ours, "device status {device}");
            assert_eq!(
                r.finished_at.is_some(),
                closed,
                "device status {device} closed the reading wrongly"
            );
            assert_eq!(r.ko_status.as_deref(), Some(device));
            assert_eq!(r.ko_rating, Some(4));
        }
    }

    #[tokio::test]
    async fn abandoned_marks_the_reading_without_closing_it() {
        let src = sidecar_with_status("abandoned", "2026-01-05 21:14:08");
        let (s, id) = import_one(&src, "Middlemarch", false).await;
        assert!(s.active_reading(id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_sidecar_with_no_device_state_opens_no_reading() {
        let (s, id) = import_one(MODERN, "Middlemarch", false).await;
        assert!(s.list_readings(id).await.unwrap().is_empty());
        let unattributed: Option<i64> =
            sqlx::query_scalar("SELECT reading_id FROM highlights WHERE book_id = ? LIMIT 1")
                .bind(id)
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(unattributed, None, "unattributed is correct, not a gap");
    }

    #[tokio::test]
    async fn a_dry_run_persists_no_reading_state() {
        let (s, id) = import_one(DEVICE_STATE, "Middlemarch", true).await;
        assert!(s.list_readings(id).await.unwrap().is_empty());
    }

    /// Re-importing must not add a reading: `complete` closes the reading it opened, so an
    /// "open one when none is open" rule would grow the history on every import.
    #[tokio::test]
    async fn re_importing_never_adds_a_reading() {
        use crate::book::Book;

        for status in ["reading", "abandoned", "complete"] {
            let tmp = tempfile::tempdir().unwrap();
            let sdr = tmp.path().join("Middlemarch.sdr");
            std::fs::create_dir_all(&sdr).unwrap();
            let src = sidecar_with_status(status, "2026-01-05 21:14:08");
            std::fs::write(sdr.join("metadata.epub.lua"), &src).unwrap();

            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = s
                .upsert_book(
                    &Book {
                        title: Some("Middlemarch".into()),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();

            import(&s, tmp.path(), false).await.unwrap();
            let first = s.list_readings(id).await.unwrap();
            assert_eq!(first.len(), 1, "device status {status}");
            import(&s, tmp.path(), false).await.unwrap();
            import(&s, tmp.path(), false).await.unwrap();
            assert_eq!(
                s.list_readings(id).await.unwrap(),
                first,
                "device status {status} grew the reading history"
            );
        }
    }

    #[tokio::test]
    async fn an_import_after_a_reread_writes_to_the_open_reading() {
        use crate::book::Book;

        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(
            sdr.join("metadata.epub.lua"),
            sidecar_with_status("complete", "2026-01-05 21:14:08"),
        )
        .unwrap();

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        import(&s, tmp.path(), false).await.unwrap();
        let first = s.list_readings(id).await.unwrap().remove(0);

        let second = s.reread(id).await.unwrap();
        import(&s, tmp.path(), false).await.unwrap();
        let reread = |readings: &[crate::storage::Reading]| {
            readings
                .iter()
                .find(|r| r.id == second)
                .expect("reread")
                .clone()
        };
        let readings = s.list_readings(id).await.unwrap();
        assert_eq!(readings.len(), 2, "the reread is the user's, not ours");
        let untouched = reread(&readings);
        assert_eq!(
            (untouched.ko_status, untouched.finished_at),
            (None, None),
            "the device said nothing new, so the reread stays as the reader opened it"
        );

        for status in ["reading", "complete"] {
            std::fs::write(
                sdr.join("metadata.epub.lua"),
                sidecar_with_status(status, "2026-01-05 21:14:08"),
            )
            .unwrap();
            import(&s, tmp.path(), false).await.unwrap();
        }
        let readings = s.list_readings(id).await.unwrap();
        assert_eq!(readings.len(), 2);
        let touched = reread(&readings);
        assert_eq!(touched.ko_status.as_deref(), Some("complete"));
        assert!(touched.finished_at.is_some(), "a new complete closes it");
        assert_eq!(
            readings.iter().find(|r| r.id == first.id),
            Some(&first),
            "the device writes to the open reading, never the closed one"
        );
    }

    /// The walker must not see `metadata.*.lua.old` backups: importing them would resurrect
    /// deleted highlights.
    #[test]
    fn the_walker_ignores_the_old_backup_koreader_leaves_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), DEVICE_STATE).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua.old"), DEVICE_STATE).unwrap();

        let found = find_sidecars(tmp.path()).unwrap();
        assert_eq!(found.len(), 1, "the .old backup must not be imported");
        assert!(found[0].ends_with("metadata.epub.lua"));
    }

    /// `plugins/calibre.koplugin/metadata.lua` is a Lua module, not a sidecar: sidecars are
    /// always `metadata.<ext>.lua` with a non-empty extension.
    #[test]
    fn the_walker_ignores_koreaders_own_metadata_module() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin = tmp.path().join("plugins/calibre.koplugin");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("metadata.lua"), "return require(\"x\")").unwrap();
        let sdr = tmp.path().join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), DEVICE_STATE).unwrap();

        let found = find_sidecars(tmp.path()).unwrap();
        assert_eq!(found.len(), 1, "metadata.lua is not a sidecar");
        assert!(found[0].ends_with("metadata.epub.lua"));

        assert!(!is_sidecar_file(Path::new("metadata.lua")));
        assert!(is_sidecar_file(Path::new("metadata.epub.lua")));
        assert!(is_sidecar_file(Path::new("metadata.pdf.lua")));
        assert!(!is_sidecar_file(Path::new("metadata.epub.lua.old")));
    }

    #[test]
    fn rejects_non_table_sidecars() {
        assert!(parse_sidecar("return 42").is_err());
        assert!(parse_sidecar("this is not lua").is_err());
    }

    #[test]
    fn sandbox_has_no_stdlib() {
        assert!(parse_sidecar("return { x = os.time() }").is_err());
    }

    #[tokio::test]
    async fn import_is_idempotent_and_extracts_flashcards() {
        use crate::book::Book;

        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let sdr = dir.join("Middlemarch.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), MODERN).unwrap();

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        s.upsert_book(
            &Book {
                title: Some("Middlemarch".into()),
                authors: vec!["George Eliot".into()],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

        let report = import(&s, dir, false).await.unwrap();
        assert_eq!(report.imported.len(), 1);
        let stats = &report.imported[0];
        assert_eq!(stats.inserted, 2);
        assert_eq!(stats.skipped, 0);
        assert_eq!(stats.flashcards, 1);

        let report2 = import(&s, dir, false).await.unwrap();
        assert_eq!(report2.imported[0].inserted, 0);
        assert_eq!(report2.imported[0].skipped, 2);
    }

    #[tokio::test]
    async fn unmatched_sidecar_reported_not_fatal() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let sdr = dir.join("Nothing.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), LEGACY).unwrap();

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let report = import(&s, dir, false).await.unwrap();
        assert!(report.imported.is_empty());
        assert_eq!(report.unmatched.len(), 1);
        assert_eq!(report.unmatched[0].title.as_deref(), Some("The Trial"));
    }

    fn sdr(dir: &Path, name: &str, src: &str) -> PathBuf {
        let d = dir.join(format!("{name}.sdr"));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("metadata.epub.lua");
        std::fs::write(&f, src).unwrap();
        f
    }

    #[tokio::test]
    async fn pulling_an_unmatched_sidecar_creates_the_book_from_its_own_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let path = sdr(tmp.path(), "Middlemarch", DEVICE_STATE);
        let s = Storage::connect("sqlite::memory:").await.unwrap();

        let report = import_book_from_sidecar(&s, &path).await.unwrap();
        assert!(report.warnings.is_empty());
        assert_eq!(report.stats.matched_by, MatchMethod::New);
        assert_eq!(report.stats.inserted, 1);

        let book = s.get_book(report.stats.book_id).await.unwrap().unwrap();
        assert_eq!(book.title.as_deref(), Some("Middlemarch"));
        assert_eq!(book.authors, ["George Eliot"]);
        assert_eq!(book.language.as_deref(), Some("en"));
        assert_eq!(book.page_count, Some(880));
        assert_eq!(book.isbn_13, None);
        assert_eq!(book.cover_path, None);

        assert_eq!(s.list_highlights(book.id.unwrap()).await.unwrap().len(), 1);
        assert_eq!(
            s.device_links_for_book(book.id.unwrap()).await.unwrap(),
            ["7d2a9e4c1b6f3058c2e4a6b8d0f1a3c5"],
            "the mapping is what makes a second pull a no-op"
        );
    }

    #[tokio::test]
    async fn pulling_the_same_sidecar_twice_makes_one_book_not_two() {
        let tmp = tempfile::tempdir().unwrap();
        let path = sdr(tmp.path(), "Middlemarch", DEVICE_STATE);
        let s = Storage::connect("sqlite::memory:").await.unwrap();

        let first = import_book_from_sidecar(&s, &path).await.unwrap();
        let second = import_book_from_sidecar(&s, &path).await.unwrap();

        assert_eq!(second.stats.book_id, first.stats.book_id);
        assert_eq!(second.stats.matched_by, MatchMethod::Md5);
        assert_eq!(second.stats.inserted, 0);
        let books: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(books, 1);
    }

    #[tokio::test]
    async fn a_sidecar_with_no_md5_still_imports_and_says_it_cannot_be_deduped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = sdr(tmp.path(), "Middlemarch", MODERN_WITHOUT_MD5);
        let s = Storage::connect("sqlite::memory:").await.unwrap();

        let report = import_book_from_sidecar(&s, &path).await.unwrap();
        assert_eq!(report.stats.inserted, 2, "the highlights still land");
        assert!(
            report.warnings.iter().any(|d| matches!(
                d.kind,
                crate::diagnostic::DiagnosticKind::SidecarNotIdentified { .. }
            )),
            "expected the not-identified diagnostic, got {:?}",
            report.warnings
        );

        import_book_from_sidecar(&s, &path).await.unwrap();
        let books: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(books, 2);
    }

    #[tokio::test]
    async fn match_candidates_returns_the_near_miss_and_nothing_else() {
        use crate::book::Book;

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        for title in [
            "Middlemarch",
            "Middlemarch: A Study of Provincial Life",
            "The Brothers Karamazov",
        ] {
            s.upsert_book(
                &Book {
                    title: Some(title.into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        }

        let sc = parse_sidecar(MODERN).unwrap();
        let got = match_candidates(&s, &sc).await.unwrap();
        let titles: Vec<&str> = got.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Middlemarch: A Study of Provincial Life"]);
        assert!(got[0].score >= CANDIDATE_MIN && got[0].score < AUTO_MATCH);
    }

    #[tokio::test]
    async fn a_candidate_carries_who_wrote_it_and_when() {
        use crate::book::Book;

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        s.upsert_book(
            &Book {
                title: Some("Middlemarch: A Study of Provincial Life".into()),
                authors: vec!["Eliot, George".into()],
                publish_year: Some(2017),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

        let sc = parse_sidecar(MODERN).unwrap();
        let got = match_candidates(&s, &sc).await.unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].authors_display, ["George Eliot"]);
        assert_eq!(got[0].publish_year, Some(2017));

        let bare = Storage::connect("sqlite::memory:").await.unwrap();
        bare.upsert_book(
            &Book {
                title: Some("Middlemarch: A Study of Provincial Life".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        let got = match_candidates(&bare, &sc).await.unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].authors_display.is_empty());
        assert_eq!(got[0].publish_year, None);
    }

    #[tokio::test]
    async fn linking_a_sidecar_makes_the_next_pull_find_the_book_we_chose() {
        use crate::book::Book;

        let tmp = tempfile::tempdir().unwrap();
        let path = sdr(tmp.path(), "Middlemarch", DEVICE_STATE);
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let book_id = s
            .upsert_book(
                &Book {
                    title: Some("Nineteen Eighty-Four Times Two".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();

        link_sidecar(&s, "7d2a9e4c1b6f3058c2e4a6b8d0f1a3c5", book_id)
            .await
            .unwrap();

        let report = import_book_from_sidecar(&s, &path).await.unwrap();
        assert_eq!(report.stats.book_id, book_id);
        assert_eq!(report.stats.matched_by, MatchMethod::Md5);
        let books: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(books, 1, "the link must prevent the duplicate");

        let bulk = import(&s, tmp.path(), false).await.unwrap();
        assert_eq!(bulk.imported[0].matched_by, MatchMethod::Md5);
        assert!(bulk.unmatched.is_empty());
    }

    #[tokio::test]
    async fn linking_to_a_book_that_does_not_exist_is_not_found_not_a_constraint_error() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        assert!(matches!(
            link_sidecar(&s, "abc", 9999).await,
            Err(EngineError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn an_unmatched_sidecar_reports_its_candidates_and_its_device_key() {
        use crate::book::Book;

        let tmp = tempfile::tempdir().unwrap();
        sdr(tmp.path(), "Middlemarch", MODERN);
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        s.upsert_book(
            &Book {
                title: Some("Middlemarch: A Study of Provincial Life".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

        let report = import(&s, tmp.path(), false).await.unwrap();
        assert_eq!(report.unmatched.len(), 1);
        let u = &report.unmatched[0];
        assert_eq!(
            u.partial_md5.as_deref(),
            Some("0d6ba6c47caf63b8b3d1a2b3c4d5e6f7")
        );
        assert_eq!(u.candidates.len(), 1);
        assert_eq!(
            u.candidates[0].title,
            "Middlemarch: A Study of Provincial Life"
        );
    }

    #[tokio::test]
    async fn a_pull_of_an_unparsable_sidecar_errors_rather_than_degrading() {
        let tmp = tempfile::tempdir().unwrap();
        let path = sdr(tmp.path(), "Bad", "return 42");
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        assert!(matches!(
            import_book_from_sidecar(&s, &path).await,
            Err(EngineError::Sidecar(_))
        ));
    }

    #[test]
    fn sidecar_metadata_is_cleaned_before_it_becomes_a_book() {
        let sc = parse_sidecar(
            "return { [\"doc_props\"] = { [\"title\"] = \"Two Authors\",
                       [\"authors\"] = \"Ann Writer\\nBo Writer\", [\"language\"] = \"N/A\" },
                       [\"doc_pages\"] = 311 }",
        )
        .unwrap();
        let book = book_from_sidecar(&sc);
        assert_eq!(book.authors, ["Ann Writer", "Bo Writer"]);
        assert_eq!(book.language, None, "\"N/A\" is not a language");
        assert_eq!(
            book.page_count,
            Some(311),
            "doc_pages is the only page count a stats-less sidecar has"
        );
    }

    const MODERN_WITHOUT_MD5: &str = r#"
return {
    ["annotations"] = {
        [1] = {
            ["datetime"] = "2026-01-05 21:14:08",
            ["pageno"] = 42,
            ["pos0"] = "/body/DocFragment[8]/body/p[12]/text().0",
            ["text"] = "We are all of us born in moral stupidity.",
        },
        [2] = {
            ["datetime"] = "2026-01-06 08:02:11",
            ["pageno"] = 55,
            ["pos0"] = "/body/DocFragment[9]/body/p[4]/text().10",
            ["text"] = "middlemarch",
        },
    },
    ["doc_props"] = { ["title"] = "Middlemarch", ["authors"] = "George Eliot" },
}
"#;

    #[test]
    fn a_runaway_loop_is_killed_rather_than_hanging_the_import() {
        let started = std::time::Instant::now();
        let err = parse_sidecar("return (function() while true do end end)()")
            .expect_err("a non-terminating chunk must not be allowed to return");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "budget did not bite: took {:?}",
            started.elapsed()
        );
        assert!(
            err.to_string().contains("instruction budget"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn a_hole_in_the_annotations_table_does_not_truncate_the_import() {
        let holey = r#"
return {
    ["annotations"] = {
        [1] = { ["text"] = "first",  ["pos0"] = "/a.0", ["datetime"] = "2026-01-01 00:00:00" },
        [3] = { ["text"] = "third",  ["pos0"] = "/c.0", ["datetime"] = "2026-01-03 00:00:00" },
        [4] = { ["text"] = "fourth", ["pos0"] = "/d.0", ["datetime"] = "2026-01-04 00:00:00" },
    },
    ["doc_props"] = { ["title"] = "Holey" },
}
"#;
        let sc = parse_sidecar(holey).unwrap();
        let texts: Vec<&str> = sc.highlights.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["first", "third", "fourth"],
            "entries after the gap were dropped"
        );
    }

    #[tokio::test]
    async fn one_unreadable_sidecar_does_not_abort_the_whole_import() {
        let tmp = tempfile::tempdir().unwrap();

        let bad = tmp.path().join("Bad.sdr");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("metadata.epub.lua"), [0xff, 0xfe, 0x00, 0x01]).unwrap();

        let good = tmp.path().join("The Trial.sdr");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("metadata.epub.lua"), LEGACY).unwrap();

        let s = Storage::connect("sqlite::memory:").await.unwrap();
        s.upsert_book(
            &Book {
                title: Some("The Trial".into()),
                authors: vec!["Franz Kafka".into()],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

        let report = import(&s, tmp.path(), false)
            .await
            .expect("an unreadable file must degrade, not abort");

        assert_eq!(
            report.imported.len(),
            1,
            "the readable sidecar should still have imported"
        );
        assert!(report.imported[0].inserted > 0);
        assert!(
            report.warnings.iter().any(|d| matches!(
                d.kind,
                crate::diagnostic::DiagnosticKind::SidecarUnreadable { .. }
            )),
            "expected an unreadable-sidecar diagnostic, got {:?}",
            report.warnings
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_cycle_does_not_hang_the_library_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let sdr = tmp.path().join("Book.sdr");
        std::fs::create_dir_all(&sdr).unwrap();
        std::fs::write(sdr.join("metadata.epub.lua"), LEGACY).unwrap();

        let nested = tmp.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::os::unix::fs::symlink(tmp.path(), nested.join("loop")).unwrap();

        let found = find_sidecars(tmp.path()).expect("walk must terminate");
        assert_eq!(
            found.len(),
            1,
            "expected exactly the one real sidecar, got {found:?}"
        );
    }

    /// A later version of a highlight lands (a sync, another import) between the import asking
    /// how its sidecar's copy stands and writing it: the copy, now earlier, is skipped, not added
    /// beside the version that replaced it.
    #[tokio::test]
    async fn a_later_version_landing_mid_import_is_not_added_beside_it() {
        let s = Storage::open("sqlite::memory:").await.unwrap();
        let book = s
            .upsert_book(
                &crate::Book {
                    title: Some("Middlemarch".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let version = |text: &str, pos0: &str, changed: Option<&str>| NewHighlight {
            text: text.into(),
            chapter: None,
            page: None,
            pos0: Some(pos0.into()),
            pos1: None,
            ko_datetime: Some("2026-03-01 10:00:00".into()),
            ko_datetime_updated: changed.map(Into::into),
            color: None,
            note: None,
            source: "koreader".into(),
        };
        let first = version("We are all of us born", "/body/p[3]/text().0", None);
        s.insert_highlight(book, &first).await.unwrap().unwrap();
        let moved = version(
            "all of us born",
            "/body/p[3]/text().7",
            Some("2026-03-05 10:00:00"),
        );
        let alone = made_alone(std::slice::from_ref(&moved));
        let revision = revision_of(&s, book, &moved, &alone).await.unwrap();
        assert!(matches!(revision, Revision::Later(_)));

        let meanwhile = version(
            "of us born",
            "/body/p[3]/text().11",
            Some("2026-03-09 10:00:00"),
        );
        assert!(
            s.move_device_highlight(book, &meanwhile)
                .await
                .unwrap()
                .is_some()
        );
        let mut stats = BookImportStats {
            book_id: book,
            book_title: String::new(),
            inserted: 0,
            updated: 0,
            skipped: 0,
            flashcards: 0,
            matched_by: MatchMethod::Md5,
            percent_finished: None,
            status: None,
            rating: None,
        };
        write_highlight(&s, book, &moved, None, revision, None, &mut stats)
            .await
            .unwrap();
        assert_eq!((stats.inserted, stats.updated, stats.skipped), (0, 0, 1));
        let held: Vec<String> = sqlx::query_scalar("SELECT text FROM highlights")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(held, ["of us born"]);
    }

    /// Only a time as KOReader writes one is a highlight's version; anything else in its place is
    /// read as none and counted, and the highlight is read all the same.
    #[test]
    fn a_version_that_is_not_a_time_is_read_as_none_and_counted() {
        let entry = |n: usize, changed: &str| {
            format!(
                r#"[{n}] = {{ ["datetime"] = "2026-01-05 21:14:{n:02}", {changed}
                    ["pos0"] = "/body/p[{n}]/text().0", ["pos1"] = "/body/p[{n}]/text().9",
                    ["text"] = "passage {n}" }},"#
            )
        };
        let changed = [
            r#"["datetime_updated"] = "2026-03-09 08:00:00","#,
            "",
            r#"["datetime_updated"] = "~","#,
            r#"["datetime_updated"] = 20270101,"#,
            r#"["datetime_updated"] = { 1 },"#,
            r#"["datetime_updated"] = "2026-3-9 8:00:00","#,
            r#"["datetime_updated"] = "2026-03-09 08:00:00 ","#,
            r#"["datetime_updated"] = "","#,
            r#"["datetime_updated"] = "9999-99-99 99:99:99","#,
            r#"["datetime_updated"] = "2026-13-09 08:00:00","#,
            r#"["datetime_updated"] = "2026-03-00 08:00:00","#,
            r#"["datetime_updated"] = "2026-03-09 24:00:00","#,
            r#"["datetime_updated"] = "2026-03-09 08:60:00","#,
            r#"["datetime_updated"] = "2026-12-31 23:59:59","#,
        ];
        let entries: String = changed
            .iter()
            .enumerate()
            .map(|(i, c)| entry(i + 1, c))
            .collect();
        let sc = parse_sidecar(&format!(
            r#"return {{ ["annotations"] = {{ {entries} }} }}"#
        ))
        .unwrap();
        let versions: Vec<Option<&str>> = sc
            .highlights
            .iter()
            .map(|h| h.ko_datetime_updated.as_deref())
            .collect();
        assert_eq!(
            versions,
            [
                Some("2026-03-09 08:00:00"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("2026-12-31 23:59:59")
            ]
        );
        assert_eq!(sc.unreadable_versions, 11);
    }
}
