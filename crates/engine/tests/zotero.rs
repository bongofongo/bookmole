//! The reader's Zotero, read through its local API: every item listed with its version, the
//! trash listed, edits looked for by their time, and what changed fetched; each work placed on a
//! book, its annotations kept as highlights. Zotero here is a scripted library served on this
//! machine, answering as Zotero 7, 9 or 10 does; nothing leaves it.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bookmole::zotero::{ZoteroChange, ZoteroMatch, ZoteroOptions, ZoteroOutcome, ZoteroReport};
use bookmole::{Book, Engine, EngineConfig, HighlightMark, HighlightOrigin, PosKind};
use common::engine;
use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ARTICLE: &str = "ARTICLE2";
const PDF: &str = "PDFATTA3";
const BOOK: &str = "BOOKKEY4";
const TITLE: &str = "Provincial Life in Middlemarch";
/// How long before now the scripted Zotero's first edit is made: its edits come an hour apart,
/// and stay in the past, as edits Zotero has made do.
const BEFORE_NOW: i64 = 90 * 24 * 3600;

/// Which Zotero answers: how it numbers versions and what an edit touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Release {
    /// Versions are zotero.org's, which an edit here leaves until Zotero syncs; putting an item
    /// in the trash touches no date an API shows; a request by key brings no children.
    Seven,
    /// As 7, but putting an item in the trash is an edit by its date, and a request by key
    /// brings the children of the items named.
    Nine,
    /// Versions are Zotero's own count of its edits, except putting an item in the trash or
    /// taking it out; each installation names itself.
    #[default]
    Ten,
}

/// The library of a Zotero beside this computer, served as its local API serves it.
#[derive(Clone, Default)]
struct Zotero(Arc<Mutex<Library>>);

#[derive(Default)]
struct Library {
    release: Release,
    /// The zotero.org user it is signed in as; 0 where it is not.
    user: u64,
    /// Zotero 10's name for its installation.
    server: String,
    /// The library's version: zotero.org's (7 to 9) or Zotero's own count of its edits (10).
    version: i64,
    /// Zotero's clock, unix seconds.
    clock: i64,
    items: BTreeMap<String, Value>,
    /// Keys in the order the items were added.
    added: Vec<String>,
    /// Keys by the time of their last edit, newest first; `None` once an edit came after.
    by_edit: Option<Vec<String>>,
    /// Edited here since the last sync with zotero.org (7 to 9).
    unsynced: BTreeSet<String>,
    /// Each request served, as its path and query.
    requests: Vec<String>,
    /// Requests answered before each answers an error instead.
    fail_after: Option<usize>,
    /// How long each answer takes once `fail_after` requests were answered, instead of failing.
    slow: Option<Duration>,
    /// Items as they are once the next listing has been served: an edit made meanwhile.
    after_listing: Vec<Value>,
    /// Whether the next listing names an item badly.
    garble_listing: bool,
    /// At most this many items a page, however many were asked for.
    short_page: Option<usize>,
    /// Added to every `Total-Results`.
    total_off_by: i64,
    /// Requests answered before another installation answers in this one's place.
    replaced_after: Option<usize>,
    /// When each request was served, and how long answering it took here.
    served_at: Vec<(Instant, Duration)>,
}

impl Zotero {
    async fn start() -> (MockServer, Zotero) {
        Zotero::as_release(Release::Ten).await
    }

    async fn as_release(release: Release) -> (MockServer, Zotero) {
        let server = MockServer::start().await;
        let zotero = Zotero::default();
        {
            let mut lib = zotero.lib();
            lib.release = release;
            lib.clock = time::OffsetDateTime::now_utc().unix_timestamp() - BEFORE_NOW;
            lib.server = "install-1".into();
        }
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/users/0/items(/[^/]+)?$"))
            .respond_with(zotero.clone())
            .mount(&server)
            .await;
        (server, zotero)
    }

    fn lib(&self) -> std::sync::MutexGuard<'_, Library> {
        self.0.lock().unwrap()
    }

    /// Edits `items` into the library, as one does in Zotero, an hour after the last edit.
    fn put(&self, items: impl IntoIterator<Item = Value>) {
        let mut lib = self.lib();
        lib.clock += 3600;
        for item in items {
            lib.edit(item);
        }
    }

    /// Puts the item `key` in Zotero's trash, or takes it out.
    fn trash(&self, key: &str, trashed: bool) {
        let mut lib = self.lib();
        lib.clock += 3600;
        let mut item = lib.items[key].clone();
        match trashed {
            true => item["data"]["deleted"] = json!(1),
            false => {
                item["data"].as_object_mut().unwrap().remove("deleted");
            }
        }
        if lib.release != Release::Seven {
            item["data"]["dateModified"] = json!(stamp(lib.clock));
            lib.by_edit = None;
        }
        lib.items.insert(key.to_string(), item);
        if lib.release != Release::Ten {
            lib.unsynced.insert(key.to_string());
        }
    }

    /// Deletes `key` for good, as emptying Zotero's trash does.
    fn forget(&self, key: &str) {
        let mut lib = self.lib();
        lib.items.remove(key);
        lib.added.retain(|k| k != key);
        lib.by_edit = None;
        if lib.release == Release::Ten {
            lib.version += 1;
        }
    }

    /// Zotero 7 to 9 send what was edited here to zotero.org, which numbers it.
    fn sync(&self) {
        let mut lib = self.lib();
        lib.version += 1;
        let version = lib.version;
        for key in std::mem::take(&mut lib.unsynced) {
            if let Some(item) = lib.items.get_mut(&key) {
                item["version"] = json!(version);
                item["data"]["version"] = json!(version);
            }
        }
    }

    /// Zotero 10 set up again on the same items (a new computer, or a profile synced down anew):
    /// another installation, numbering every item from the start.
    fn set_up_again(&self) {
        let mut lib = self.lib();
        lib.server = "install-2".into();
        lib.version = 0;
        for key in lib.added.clone() {
            lib.version += 1;
            let version = lib.version;
            let item = lib.items.get_mut(&key).unwrap();
            item["version"] = json!(version);
            item["data"]["version"] = json!(version);
        }
    }

    fn sign_in(&self, user: u64) {
        self.lib().user = user;
    }

    fn edit_after_listing(&self, item: Value) {
        self.lib().after_listing.push(item);
    }

    fn requests(&self) -> Vec<String> {
        self.lib().requests.clone()
    }
}

impl Library {
    fn edit(&mut self, mut item: Value) {
        let key = item["key"].as_str().unwrap().to_string();
        self.clock += 1;
        let added = match self.items.get(&key) {
            Some(was) => was["data"]["dateAdded"].clone(),
            None => {
                self.added.push(key.clone());
                json!(stamp(self.clock))
            }
        };
        if item["data"].get("dateAdded").is_none() {
            item["data"]["dateAdded"] = added;
        }
        item["data"]["dateModified"] = json!(stamp(self.clock));
        let version = match self.release {
            Release::Ten => {
                self.version += 1;
                self.version
            }
            Release::Seven | Release::Nine => {
                self.unsynced.insert(key.clone());
                self.items
                    .get(&key)
                    .and_then(|was| was["version"].as_i64())
                    .unwrap_or(0)
            }
        };
        item["version"] = json!(version);
        item["data"]["version"] = json!(version);
        self.items.insert(key, item);
        self.by_edit = None;
    }

    fn shown(&self, item: &Value) -> Value {
        let mut item = item.clone();
        item["library"] = json!({"type": "user", "id": self.user, "name": "My Library"});
        item
    }

    /// The keys a request for items names, in the order it asks for, from `start`, at most
    /// `limit`; and how many it names in all.
    fn named(
        &mut self,
        query: &BTreeMap<String, String>,
        trash: bool,
        start: usize,
        limit: usize,
    ) -> (Vec<String>, usize) {
        let sort = query.get("sort").map_or("dateModified", String::as_str);
        if sort != "dateAdded" && self.by_edit.is_none() {
            let mut keys: Vec<(String, String)> = self
                .added
                .iter()
                .map(|k| {
                    let at = self.items[k]["data"]["dateModified"].as_str().unwrap();
                    (at.to_string(), k.clone())
                })
                .collect();
            keys.sort_by(|a, b| b.0.cmp(&a.0));
            self.by_edit = Some(keys.into_iter().map(|(_, k)| k).collect());
        }
        let base: &[String] = match sort {
            "dateAdded" => &self.added,
            _ => self.by_edit.as_deref().unwrap(),
        };
        let ascending = query.get("direction").map(String::as_str) == Some("asc");
        let reversed = (sort == "dateAdded") != ascending;
        let at = |i: usize| &base[if reversed { base.len() - 1 - i } else { i }];
        let trashed_too = trash || query.get("includeTrashed").map(String::as_str) == Some("1");
        let named: Option<BTreeSet<&str>> = query.get("itemKey").map(|k| k.split(',').collect());
        if trashed_too && !trash && named.is_none() {
            let end = base.len().min(start.saturating_add(limit));
            let page = (start.min(end)..end).map(|i| at(i).clone()).collect();
            return (page, base.len());
        }
        let deleted = |k: &str| {
            self.items
                .get(k)
                .is_some_and(|i| i["data"].get("deleted").is_some())
        };
        let children = self.release != Release::Seven;
        let keys: Vec<String> = (0..base.len())
            .map(at)
            .filter(|k| {
                let data = &self.items[k.as_str()]["data"];
                let parent = data["parentItem"].as_str();
                (trashed_too || !deleted(k))
                    && (!trash || deleted(k) || parent.is_some_and(deleted))
                    && named.as_ref().is_none_or(|named| {
                        named.contains(k.as_str())
                            || (children && parent.is_some_and(|p| named.contains(p)))
                    })
            })
            .cloned()
            .collect();
        let total = keys.len();
        (keys.into_iter().skip(start).take(limit).collect(), total)
    }
}

/// Zotero's `2026-01-01T00:00:00Z` for unix seconds.
fn stamp(at: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(at)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

impl Respond for Zotero {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let begun = Instant::now();
        let answer = self.answer(request);
        self.lib().served_at.push((begun, begun.elapsed()));
        answer
    }
}

impl Zotero {
    fn answer(&self, request: &Request) -> ResponseTemplate {
        let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
        let mut lib = self.lib();
        let served = lib.requests.len();
        lib.requests.push(format!(
            "{}?{}",
            request.url.path(),
            request.url.query().unwrap_or("")
        ));
        if lib.replaced_after.is_some_and(|n| served >= n) {
            lib.replaced_after = None;
            lib.server = "install-3".into();
        }
        if lib.release == Release::Ten
            && let Some(sent) = request.headers.get("Zotero-Server-ID")
            && sent.to_str().ok() != Some(lib.server.as_str())
        {
            return ResponseTemplate::new(412)
                .set_body_string("Zotero-Server-ID does not match this server");
        }
        let mut answer = ResponseTemplate::new(200);
        if lib.fail_after.is_some_and(|n| served >= n) {
            match lib.slow {
                Some(slow) => answer = answer.set_delay(slow),
                None => {
                    return ResponseTemplate::new(503).set_body_string("database is locked");
                }
            }
        }
        answer = answer.insert_header("Last-Modified-Version", lib.version.to_string());
        if lib.release == Release::Ten {
            answer = answer.insert_header("Zotero-Server-ID", lib.server.clone());
        }
        if lib.user != 0 {
            answer = answer.insert_header(
                "Link",
                format!(
                    "<https://www.zotero.org/users/{}/items>; rel=\"alternate\"",
                    lib.user
                ),
            );
        }
        let rest = request
            .url
            .path()
            .trim_start_matches("/api/users/0/items")
            .trim_start_matches('/');
        let trash = rest == "trash";
        if !rest.is_empty() && !trash {
            return match lib.items.get(rest) {
                Some(item) => answer.set_body_json(lib.shown(item)),
                None => ResponseTemplate::new(404).set_body_string("Not found"),
            };
        }
        let versions = query.get("format").map(String::as_str) == Some("versions");
        let start: usize = query.get("start").and_then(|s| s.parse().ok()).unwrap_or(0);
        let limit: usize = query
            .get("limit")
            .and_then(|l| l.parse().ok())
            .filter(|_| !versions)
            .unwrap_or(usize::MAX);
        let (mut keys, total) = lib.named(&query, trash, start, limit);
        let total = (total as i64 + lib.total_off_by).max(0);
        answer = answer.insert_header("Total-Results", total.to_string());
        if let Some(n) = lib.short_page
            && !versions
            && limit > 1
        {
            keys.truncate(n);
        }
        if versions {
            let mut listed: serde_json::Map<String, Value> = keys
                .iter()
                .map(|k| (k.clone(), lib.items[k]["version"].clone()))
                .collect();
            if !trash {
                if std::mem::take(&mut lib.garble_listing) {
                    listed.insert("NOT A KEY".into(), json!(1));
                }
                for edit in std::mem::take(&mut lib.after_listing) {
                    lib.clock += 1;
                    lib.edit(edit);
                }
            }
            return answer.set_body_json(Value::Object(listed));
        }
        let shown: Vec<Value> = keys.iter().map(|k| lib.shown(&lib.items[k])).collect();
        answer.set_body_json(shown)
    }
}

/// A file database, so a test can reach the rows through a second connection.
async fn engine_on_disk() -> (tempfile::TempDir, Engine) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("database")).unwrap();
    let mut config = EngineConfig::in_memory(tmp.path());
    config.db_url = format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("database/app.db").display()
    );
    let engine = Engine::open(config).await.unwrap();
    (tmp, engine)
}

async fn sql(engine: &Engine, statement: &str) {
    let pool = sqlx::SqlitePool::connect(engine.db_url()).await.unwrap();
    sqlx::query(statement).execute(&pool).await.unwrap();
    pool.close().await;
}

fn item(key: &str, data: Value) -> Value {
    let mut data = data;
    data["key"] = json!(key);
    json!({"key": key, "version": 0, "data": data})
}

fn keyed(mut item: Value, key: &str) -> Value {
    item["key"] = json!(key);
    item["data"]["key"] = json!(key);
    item
}

fn article(title: &str) -> Value {
    item(
        ARTICLE,
        json!({
            "itemType": "journalArticle", "title": title,
            "creators": [{"creatorType": "author", "firstName": "Dorothea", "lastName": "Brooke"}],
            "publicationTitle": "Journal of Provincial Studies", "volume": "12", "pages": "45-67",
            "date": "1871-12", "DOI": "10.5555/own.1", "extra": "Citation Key: brooke1871"
        }),
    )
}

fn attachment(key: &str, parent: &str) -> Value {
    item(
        key,
        json!({"itemType": "attachment", "parentItem": parent, "linkMode": "imported_file",
               "contentType": "application/pdf", "filename": "paper.pdf"}),
    )
}

fn annotation_on(key: &str, on: &str, kind: &str, text: &str, comment: &str) -> Value {
    item(
        key,
        json!({
            "itemType": "annotation", "parentItem": on, "annotationType": kind,
            "annotationText": text, "annotationComment": comment, "annotationColor": "#ffd400",
            "annotationPageLabel": "46",
            "annotationPosition": "{\"pageIndex\":1,\"rects\":[[72,700,300,712]]}",
            "dateAdded": "2026-05-02T11:15:00Z"
        }),
    )
}

fn annotation(key: &str, kind: &str, text: &str, comment: &str) -> Value {
    annotation_on(key, PDF, kind, text, comment)
}

fn middlemarch() -> Value {
    item(
        BOOK,
        json!({
            "itemType": "book", "title": "Middlemarch",
            "creators": [{"creatorType": "author", "firstName": "George", "lastName": "Eliot"}],
            "ISBN": "978-0-14-143954-9", "publisher": "Penguin", "date": "1994"
        }),
    )
}

fn options(server: &MockServer) -> ZoteroOptions {
    ZoteroOptions {
        base: Some(format!("{}/api", server.uri())),
        new: false,
    }
}

async fn read(engine: &Engine, server: &MockServer) -> ZoteroReport {
    let report = engine.read_zotero(&options(server)).await.expect("read");
    assert_eq!(report.stopped, None, "{report:?}");
    report
}

fn book_of(report: &ZoteroReport, key: &str) -> i64 {
    match report
        .works
        .iter()
        .find(|w| w.key == key)
        .map(|w| &w.outcome)
    {
        Some(ZoteroOutcome::Created { book_id } | ZoteroOutcome::Matched { book_id, .. }) => {
            *book_id
        }
        other => panic!("{key} not placed: {other:?}"),
    }
}

async fn claim_of(engine: &Engine, book: i64, field: &str) -> Option<String> {
    engine
        .storage()
        .field_provenance(book)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.field == field)
        .map(|p| p.source)
}

async fn zotero_ids(engine: &Engine, book: i64) -> Vec<String> {
    engine
        .item_identifiers(book)
        .await
        .unwrap()
        .into_iter()
        .filter(|i| i.scheme == "zotero")
        .map(|i| i.value)
        .collect()
}

async fn live_books(engine: &Engine) -> i64 {
    engine.count_books(&Default::default()).await.unwrap()
}

/// Each highlight's words and the reader's note from Zotero, on the book `book`, in order.
async fn marks(engine: &Engine, book: i64) -> Vec<String> {
    let mut marks: Vec<String> = engine
        .list_highlights(book)
        .await
        .unwrap()
        .into_iter()
        .map(|h| match h.origin_note {
            Some(note) => format!("{} | {note}", h.text),
            None => h.text,
        })
        .collect();
    marks.sort();
    marks
}

/// Every highlight of every book, as `(book, words)`.
async fn every_highlight(engine: &Engine) -> Vec<(i64, String)> {
    let pool = sqlx::SqlitePool::connect(engine.db_url()).await.unwrap();
    let all = sqlx::query_as("SELECT book_id, text FROM highlights ORDER BY book_id, text")
        .fetch_all(&pool)
        .await
        .unwrap();
    pool.close().await;
    all
}

#[tokio::test]
async fn a_first_read_makes_each_work_a_book_and_its_annotations_highlights() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation(
            "ANNOTAT1",
            "highlight",
            "Miss Brooke had that kind of beauty",
            "",
        ),
        annotation("ANNOTAT2", "note", "", "see the prelude"),
        annotation("ANNOTAT3", "image", "", ""),
        middlemarch(),
    ]);
    let report = read(&engine, &server).await;
    assert!(report.complete);
    assert_eq!((report.read, report.listed), (6, 6));
    assert_eq!(report.works.len(), 2);
    assert!(
        report
            .works
            .iter()
            .all(|w| matches!(w.outcome, ZoteroOutcome::Created { .. })),
        "{:?}",
        report.works
    );
    assert_eq!(
        (report.highlights.inserted, report.annotations_left),
        (2, 1)
    );
    assert_eq!(report.annotations_waiting, 0);

    let paper = book_of(&report, ARTICLE);
    let b = engine.get_book(paper).await.unwrap().unwrap();
    assert_eq!(b.title.as_deref(), Some(TITLE));
    assert_eq!(b.authors, ["Dorothea Brooke"]);
    assert_eq!(b.kind.as_deref(), Some("paper"));
    assert_eq!(b.publish_year, Some(1871));
    assert_eq!(
        claim_of(&engine, paper, "title").await.as_deref(),
        Some("zotero")
    );
    let ids: Vec<(String, String, String)> = engine
        .item_identifiers(paper)
        .await
        .unwrap()
        .into_iter()
        .map(|i| (i.scheme, i.value, i.source))
        .collect();
    assert_eq!(
        ids,
        [
            (
                "doi".into(),
                "10.5555/own.1".into(),
                "zotero-relation".into()
            ),
            (
                "zotero".into(),
                "library/items/ARTICLE2".into(),
                "zotero".into()
            ),
        ]
    );
    let fields: Vec<(String, String)> = engine
        .item_fields(paper)
        .await
        .unwrap()
        .into_iter()
        .filter(|f| f.source == "zotero")
        .map(|f| (f.field, f.value))
        .collect();
    for want in [
        ("citation-key", "brooke1871"),
        ("container-title", "Journal of Provincial Studies"),
        ("page", "45-67"),
        ("type", "article-journal"),
        ("volume", "12"),
    ] {
        assert!(
            fields.contains(&(want.0.to_string(), want.1.to_string())),
            "{want:?} in {fields:?}"
        );
    }

    let mut marks = engine.list_highlights(paper).await.unwrap();
    marks.sort_by_key(|h| h.mark.map(|m| m.as_str()));
    assert_eq!(marks.len(), 2);
    let (highlight, note) = (&marks[0], &marks[1]);
    assert_eq!(highlight.origin, HighlightOrigin::Zotero);
    assert_eq!(highlight.mark, Some(HighlightMark::Highlight));
    assert_eq!(highlight.text, "Miss Brooke had that kind of beauty");
    assert_eq!(highlight.page, Some(2));
    assert_eq!(highlight.page_label.as_deref(), Some("46"));
    assert_eq!(highlight.pos_kind, Some(PosKind::PdfRect));
    assert_eq!(note.mark, Some(HighlightMark::Note));
    assert_eq!(note.origin_note.as_deref(), Some("see the prelude"));
    assert_eq!(note.text, "");

    let novel = book_of(&report, BOOK);
    let b = engine.get_book(novel).await.unwrap().unwrap();
    assert_eq!(b.isbn_13.as_deref(), Some("9780141439549"));
    assert_eq!(b.kind.as_deref(), Some("book"));
}

/// A later read fetches only what changed since what was kept. Zotero's word replaces its own,
/// and a value the reader gave here stays; an annotation edited in Zotero is refreshed in place.
#[tokio::test]
async fn a_later_read_fetches_what_changed_and_refreshes_it_in_place() {
    for release in [Release::Seven, Release::Nine, Release::Ten] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::as_release(release).await;
        zotero.put([
            article(TITLE),
            attachment(PDF, ARTICLE),
            annotation("ANNOTAT1", "highlight", "Miss Brooke", "first thought"),
        ]);
        let first = read(&engine, &server).await;
        let paper = book_of(&first, ARTICLE);
        let before = engine.list_highlights(paper).await.unwrap();
        engine
            .set_book_fields(
                paper,
                &Book {
                    publisher: Some("The reader's own press".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let mut renamed = article("Provincial Life in Middlemarch, Revised");
        renamed["data"]["publisher"] = json!("Zotero's press");
        zotero.put([
            renamed,
            annotation("ANNOTAT1", "highlight", "Miss Brooke", "second thought"),
        ]);
        let second = read(&engine, &server).await;
        assert_eq!(second.read, 2, "{release:?}");
        assert_eq!(
            second.works[0].outcome,
            ZoteroOutcome::Matched {
                book_id: paper,
                by: ZoteroMatch::Identifier
            }
        );
        assert_eq!(
            (second.highlights.inserted, second.highlights.updated),
            (0, 1)
        );
        let b = engine.get_book(paper).await.unwrap().unwrap();
        assert_eq!(
            b.title.as_deref(),
            Some("Provincial Life in Middlemarch, Revised")
        );
        assert_eq!(b.publisher.as_deref(), Some("The reader's own press"));
        let after = engine.list_highlights(paper).await.unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, before[0].id);
        assert_eq!(after[0].origin_note.as_deref(), Some("second thought"));

        let third = read(&engine, &server).await;
        assert_eq!((third.read, third.works.len()), (0, 0), "{release:?}");
        assert!(third.complete);
    }
}

/// Zotero 7 to 9 give an item the version zotero.org gave it, which a Zotero never signed in
/// keeps at 0, and an edit here leaves as it was until Zotero syncs: the edit is seen by its
/// time. Zotero 7 dates no move into its trash, which its listing of the trash shows instead.
#[tokio::test]
async fn zotero_7_to_9_edits_are_seen_though_their_versions_stay() {
    for release in [Release::Seven, Release::Nine] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::as_release(release).await;
        zotero.put([
            article(TITLE),
            attachment(PDF, ARTICLE),
            annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
            annotation("ANNOTAT2", "highlight", "had that kind of beauty", ""),
        ]);
        let first = read(&engine, &server).await;
        let paper = book_of(&first, ARTICLE);
        assert!(zotero.lib().items.values().all(|i| i["version"] == 0));

        let mut retitled = article("Retitled in Zotero");
        retitled["data"]["DOI"] = json!("10.5555/own.1");
        zotero.put([
            retitled,
            annotation("ANNOTAT1", "highlight", "Miss Brooke", "edited in Zotero"),
        ]);
        zotero.trash("ANNOTAT2", true);
        assert!(zotero.lib().items.values().all(|i| i["version"] == 0));
        let second = read(&engine, &server).await;
        assert!(second.complete, "{release:?} {second:?}");
        assert_eq!(
            engine
                .get_book(paper)
                .await
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("Retitled in Zotero"),
            "{release:?}"
        );
        assert_eq!(second.removed, 1, "{release:?}");
        assert_eq!(
            marks(&engine, paper).await,
            ["Miss Brooke | edited in Zotero"],
            "{release:?}"
        );

        zotero.sync();
        let synced = read(&engine, &server).await;
        assert_eq!(
            (synced.read, synced.works.len()),
            (0, 0),
            "{release:?}: numbered by zotero.org, nothing new"
        );
        zotero.trash("ANNOTAT2", false);
        let back = read(&engine, &server).await;
        assert_eq!(back.highlights.inserted, 1, "{release:?}");
        assert_eq!(marks(&engine, paper).await.len(), 2);
    }
}

/// An item is kept at the version it was fetched at: one edited after the listing and before
/// the fetch is kept as edited and not fetched again; one edited after the fetch is.
#[tokio::test]
async fn an_item_is_kept_at_the_version_it_was_fetched_at() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([article(TITLE)]);
    zotero.edit_after_listing(article("Provincial Life, as Edited Meanwhile"));
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);
    assert_eq!(
        engine
            .get_book(paper)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Provincial Life, as Edited Meanwhile")
    );
    let second = read(&engine, &server).await;
    assert_eq!(second.read, 0, "kept at the version fetched: {second:?}");

    zotero.put([article("Provincial Life, Edited Later")]);
    let third = read(&engine, &server).await;
    assert_eq!(third.read, 1);
    assert_eq!(
        engine
            .get_book(paper)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Provincial Life, Edited Later")
    );
}

/// A work only near a book in the library makes nothing, and its annotations wait, at every
/// read, until the reader says which book it is; then the book takes it and them.
#[tokio::test]
async fn a_work_near_a_book_waits_until_the_reader_says_which() {
    let (_tmp, engine) = engine().await;
    let near = engine
        .save_book(&Book {
            title: Some("Middlemarch: A Study of Provincial Life".into()),
            authors: vec!["Eliot, George".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    let (server, zotero) = Zotero::start().await;
    let mut work = middlemarch();
    work["data"]["ISBN"] = json!("");
    zotero.put([
        work,
        attachment(PDF, BOOK),
        annotation(
            "ANNOTAT1",
            "highlight",
            "We are all of us born in moral stupidity",
            "",
        ),
    ]);
    let first = read(&engine, &server).await;
    let ZoteroOutcome::Unmatched { candidates } = &first.works[0].outcome else {
        panic!("{:?}", first.works);
    };
    assert_eq!(candidates[0].book_id, near);
    assert_eq!(first.annotations_waiting, 1);
    assert_eq!(live_books(&engine).await, 1);
    let again = read(&engine, &server).await;
    assert_eq!(
        (again.read, again.annotations_waiting),
        (0, 1),
        "still waiting, and still counted"
    );

    let linked = engine.link_zotero_work("bookkey4", near).await.unwrap();
    assert_eq!(
        linked.works[0].outcome,
        ZoteroOutcome::Matched {
            book_id: near,
            by: ZoteroMatch::Reader
        }
    );
    assert_eq!(linked.highlights.inserted, 1);
    assert_eq!(linked.annotations_waiting, 0);
    assert_eq!(
        engine
            .get_book(near)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Middlemarch"),
        "Zotero owns the work's title"
    );

    let later = read(&engine, &server).await;
    assert!(
        later.works.is_empty(),
        "placed, so not placed again: {:?}",
        later.works
    );
    assert_eq!(live_books(&engine).await, 1);
    assert!(engine.link_zotero_work("NOSUCHKY", near).await.is_err());
    assert!(
        engine.link_zotero_work(PDF, near).await.is_err(),
        "an attachment under a work is no work"
    );
}

/// A work an earlier read could not place is placed again at every read: with `new`, it is
/// made a book beside the near one, and its annotations come with it.
#[tokio::test]
async fn a_later_read_with_new_makes_a_book_beside_a_near_one() {
    let (_tmp, engine) = engine().await;
    engine
        .save_book(&Book {
            title: Some("Middlemarch: A Study of Provincial Life".into()),
            authors: vec!["Eliot, George".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let (server, zotero) = Zotero::start().await;
    let mut work = middlemarch();
    work["data"]["ISBN"] = json!("");
    zotero.put([
        work,
        attachment(PDF, BOOK),
        annotation(
            "ANNOTAT1",
            "highlight",
            "We are all of us born in moral stupidity",
            "",
        ),
    ]);
    let first = read(&engine, &server).await;
    assert!(matches!(
        first.works[0].outcome,
        ZoteroOutcome::Unmatched { .. }
    ));

    let again = read(&engine, &server).await;
    assert_eq!(again.read, 0);
    assert!(
        matches!(again.works[0].outcome, ZoteroOutcome::Unmatched { .. }),
        "asked again, still near: {:?}",
        again.works
    );
    let mut opts = options(&server);
    opts.new = true;
    let report = engine.read_zotero(&opts).await.unwrap();
    let made = book_of(&report, BOOK);
    assert!(matches!(
        report.works[0].outcome,
        ZoteroOutcome::Created { .. }
    ));
    assert_eq!(report.highlights.inserted, 1);
    assert_eq!(engine.list_highlights(made).await.unwrap().len(), 1);
    assert_eq!(live_books(&engine).await, 2);
}

#[tokio::test]
async fn a_work_sharing_an_isbn_with_a_book_lands_on_it() {
    let (_tmp, engine) = engine().await;
    let held = engine
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            isbn_13: Some("9780141439549".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    let (server, zotero) = Zotero::start().await;
    zotero.put([middlemarch()]);
    let report = read(&engine, &server).await;
    assert_eq!(
        report.works[0].outcome,
        ZoteroOutcome::Matched {
            book_id: held,
            by: ZoteroMatch::Isbn
        }
    );
    assert_eq!(live_books(&engine).await, 1);
}

#[tokio::test]
async fn a_work_whose_title_and_authors_surely_name_a_book_lands_on_it() {
    let (_tmp, engine) = engine().await;
    let held = engine
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    let (server, zotero) = Zotero::start().await;
    let mut work = middlemarch();
    work["data"]["ISBN"] = json!("");
    zotero.put([work]);
    let report = read(&engine, &server).await;
    assert_eq!(
        report.works[0].outcome,
        ZoteroOutcome::Matched {
            book_id: held,
            by: ZoteroMatch::Title
        }
    );
    assert_eq!(live_books(&engine).await, 1);
}

/// Works whose titles differ by a number, a part or a subtitle are each a book of their own:
/// by its title a work lands on no book that holds another Zotero item, or a DOI, ISBN or
/// arXiv id unlike its own.
#[tokio::test]
async fn works_titled_alike_are_each_a_book_of_their_own() {
    for (one, two) in [
        (
            "Provincial paper number 1 on Middlemarch",
            "Provincial paper number 2 on Middlemarch",
        ),
        (
            "Provincial Life in Middlemarch, Part I",
            "Provincial Life in Middlemarch, Part II",
        ),
        (
            "Provincial Life in Middlemarch",
            "Provincial Life in Middlemarch: A Reply",
        ),
    ] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::start().await;
        zotero.put([article(one)]);
        let first = read(&engine, &server).await;
        let mut second = keyed(article(two), "SECOND22");
        second["data"]["DOI"] = json!("10.5555/own.2");
        zotero.put([second]);
        let report = read(&engine, &server).await;
        assert!(
            matches!(report.works[0].outcome, ZoteroOutcome::Created { .. }),
            "{two:?}: {:?}",
            report.works
        );
        assert_eq!(live_books(&engine).await, 2, "{two:?}");
        let b1 = book_of(&first, ARTICLE);
        assert_eq!(zotero_ids(&engine, b1).await, ["library/items/ARTICLE2"]);
        assert_eq!(
            engine.get_book(b1).await.unwrap().unwrap().title.as_deref(),
            Some(one)
        );
    }

    let (_tmp, engine) = engine().await;
    let held = engine
        .save_book(&Book {
            title: Some(TITLE.into()),
            authors: vec!["Dorothea Brooke".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    engine
        .storage()
        .link_item_identifier(held, "doi", "10.5555/reply.9", bookmole::Source::Crossref)
        .await
        .unwrap();
    let (server, zotero) = Zotero::start().await;
    zotero.put([article(TITLE)]);
    let report = read(&engine, &server).await;
    assert!(
        matches!(report.works[0].outcome, ZoteroOutcome::Created { .. }),
        "another DOI: {:?}",
        report.works
    );
}

/// A book in Recently deleted still holds its work: a later read, even of the work retitled in
/// Zotero, lands on it and leaves it there, with its new annotations; it is no work left to
/// place; restored, it is the one book.
#[tokio::test]
async fn a_book_in_recently_deleted_keeps_its_work_and_takes_what_comes_after() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
        middlemarch(),
    ]);
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);
    let novel = book_of(&first, BOOK);
    engine.remove_book(paper).await.unwrap();
    engine.remove_book(novel).await.unwrap();

    zotero.put([
        article("A Title Zotero Gave It Since"),
        annotation("ANNOTAT2", "highlight", "had that kind of beauty", ""),
    ]);
    let mut renamed = middlemarch();
    renamed["data"]["title"] = json!("Middlemarch, Retitled");
    zotero.put([renamed]);
    let second = read(&engine, &server).await;
    assert_eq!(book_of(&second, ARTICLE), paper);
    assert_eq!(
        second.works.iter().find(|w| w.key == BOOK).unwrap().outcome,
        ZoteroOutcome::Matched {
            book_id: novel,
            by: ZoteroMatch::Identifier
        },
        "by its Zotero identifier, not its ISBN"
    );
    assert_eq!(second.highlights.inserted, 1);
    assert_eq!(second.annotations_waiting, 0);
    assert_eq!(second.diagnostics.len(), 2, "{:?}", second.diagnostics);
    assert!(engine.book_removal(paper).await.unwrap().is_some());
    assert_eq!(engine.list_highlights(paper).await.unwrap().len(), 2);

    let third = read(&engine, &server).await;
    assert!(third.works.is_empty(), "nothing left to place: {third:?}");
    assert!(engine.restore_book(paper).await.unwrap());
    assert_eq!(live_books(&engine).await, 1);
}

/// A work whose book the reader removed for good stays without one, read after read, and even
/// when Zotero is read anew, until Zotero changes it; then it is a book again.
#[tokio::test]
async fn a_work_whose_book_was_removed_for_good_waits_until_zotero_changes_it() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
        middlemarch(),
    ]);
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);
    engine.remove_book(paper).await.unwrap();
    engine.remove_for_good(paper).await.unwrap();
    assert_eq!(live_books(&engine).await, 1);

    for _ in 0..2 {
        let again = read(&engine, &server).await;
        assert!(again.works.is_empty(), "{:?}", again.works);
        assert_eq!(again.annotations_waiting, 0);
        assert_eq!(live_books(&engine).await, 1);
    }
    zotero.put([annotation(
        "ANNOTAT2",
        "highlight",
        "had that kind of beauty",
        "",
    )]);
    let annotated = read(&engine, &server).await;
    assert!(annotated.works.is_empty(), "{:?}", annotated.works);
    zotero.set_up_again();
    let anew = read(&engine, &server).await;
    assert_eq!(anew.passed_over, 1);
    assert_eq!(
        anew.works
            .iter()
            .map(|w| w.key.as_str())
            .collect::<Vec<_>>(),
        [BOOK]
    );
    assert_eq!(live_books(&engine).await, 1);

    zotero.put([article("Provincial Life in Middlemarch, Revised")]);
    let changed = read(&engine, &server).await;
    let made = book_of(&changed, ARTICLE);
    assert!(matches!(
        changed.works[0].outcome,
        ZoteroOutcome::Created { .. }
    ));
    assert_eq!(marks(&engine, made).await.len(), 2);
    assert_eq!(live_books(&engine).await, 2);
}

/// A PDF kept in Zotero with no work above it is a work of its own once it has annotations:
/// named by its title, else its file's name, and placed as any work is.
#[tokio::test]
async fn a_pdf_standing_alone_with_annotations_is_a_work_of_its_own() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    let mut alone = item(
        "LONEPDF5",
        json!({"itemType": "attachment", "linkMode": "imported_file",
               "contentType": "application/pdf", "filename": "Dorothea's Plans.pdf"}),
    );
    zotero.put([alone.clone()]);
    let first = read(&engine, &server).await;
    assert!(first.works.is_empty(), "no annotations: no work");

    zotero.put([annotation_on(
        "ANNOTAT1",
        "LONEPDF5",
        "highlight",
        "plans for cottages",
        "",
    )]);
    let second = read(&engine, &server).await;
    let made = book_of(&second, "LONEPDF5");
    assert_eq!(
        engine
            .get_book(made)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Dorothea's Plans")
    );
    assert_eq!(second.highlights.inserted, 1);
    assert_eq!(engine.list_highlights(made).await.unwrap().len(), 1);

    alone["data"]["title"] = json!("Plans for Cottages at Tipton");
    zotero.put([alone]);
    let third = read(&engine, &server).await;
    assert_eq!(third.read, 1);
    assert_eq!(book_of(&third, "LONEPDF5"), made);
    assert_eq!(third.highlights.inserted, 0);
    assert_eq!(
        engine
            .get_book(made)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Plans for Cottages at Tipton")
    );
    assert_eq!(live_books(&engine).await, 1);
}

/// A PDF that stood alone, given a parent in Zotero: the parent lands on the PDF's book, which
/// keeps its highlights once each, and takes the PDF's later annotations.
#[tokio::test]
async fn a_pdf_given_a_parent_brings_the_parent_to_its_book() {
    let (_tmp, engine) = engine_on_disk().await;
    let (server, zotero) = Zotero::start().await;
    let mut alone = item(
        "LONEPDF5",
        json!({"itemType": "attachment", "linkMode": "imported_file",
               "contentType": "application/pdf", "filename": "Dorothea's Plans.pdf"}),
    );
    zotero.put([
        alone.clone(),
        annotation_on(
            "ANNOTAT1",
            "LONEPDF5",
            "highlight",
            "plans for cottages",
            "",
        ),
    ]);
    let first = read(&engine, &server).await;
    let lone = book_of(&first, "LONEPDF5");

    alone["data"]["parentItem"] = json!("PARENT77");
    zotero.put([
        keyed(article("Cottages for the Poor at Tipton"), "PARENT77"),
        alone,
    ]);
    let second = read(&engine, &server).await;
    assert_eq!(
        second.works[0].outcome,
        ZoteroOutcome::Matched {
            book_id: lone,
            by: ZoteroMatch::Attachment
        }
    );
    assert_eq!(live_books(&engine).await, 1);
    assert_eq!(
        every_highlight(&engine).await,
        [(lone, "plans for cottages".to_string())]
    );
    assert_eq!(
        engine
            .get_book(lone)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Cottages for the Poor at Tipton")
    );

    zotero.put([annotation_on(
        "ANNOTAT2",
        "LONEPDF5",
        "highlight",
        "a later one",
        "",
    )]);
    let third = read(&engine, &server).await;
    assert_eq!(third.highlights.inserted, 1);
    assert_eq!(
        every_highlight(&engine).await,
        [
            (lone, "a later one".to_string()),
            (lone, "plans for cottages".to_string())
        ]
    );
}

/// An annotation put in Zotero's trash loses its highlight; taken out again, it comes back as
/// one highlight. One whose highlight carries the reader's note keeps it, and is counted. Zotero
/// 10 numbers no move into the trash or out of it.
#[tokio::test]
async fn an_annotation_in_zotero_s_trash_loses_its_highlight_unless_the_reader_wrote_on_it() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
        annotation("ANNOTAT2", "highlight", "had that kind of beauty", ""),
    ]);
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);
    let marks = engine.list_highlights(paper).await.unwrap();
    let worked = marks
        .iter()
        .find(|h| h.text == "had that kind of beauty")
        .unwrap();
    engine
        .set_annotation(worked.id, Some("the reader's own thought"))
        .await
        .unwrap();

    let version = zotero.lib().version;
    zotero.trash("ANNOTAT1", true);
    zotero.trash("ANNOTAT2", true);
    assert_eq!(zotero.lib().version, version);
    let second = read(&engine, &server).await;
    assert_eq!((second.removed, second.kept), (1, 1));
    let left = engine.list_highlights(paper).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, worked.id);

    zotero.trash("ANNOTAT1", false);
    zotero.trash("ANNOTAT2", false);
    let third = read(&engine, &server).await;
    assert_eq!(
        (third.highlights.inserted, third.highlights.unchanged),
        (1, 1)
    );
    let back = engine.list_highlights(paper).await.unwrap();
    assert_eq!(back.len(), 2, "{back:?}");
    assert!(back.iter().any(|h| h.id == worked.id));
}

/// Only what Zotero marks deleted is taken as deleted: an annotation Zotero no longer has
/// (deleted in its reader, or emptied from its trash before a read saw it there) keeps its
/// highlight, and a listing with an entry it cannot read is no complete read.
#[tokio::test]
async fn an_annotation_zotero_no_longer_has_keeps_its_highlight() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
    ]);
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);

    zotero.forget("ANNOTAT1");
    zotero.lib().garble_listing = true;
    let garbled = read(&engine, &server).await;
    assert!(!garbled.complete);
    assert_eq!(garbled.unreadable, 1);
    let whole = read(&engine, &server).await;
    assert!(whole.complete);
    assert_eq!((whole.removed, whole.kept), (0, 0));
    assert_eq!(marks(&engine, paper).await, ["Miss Brooke"]);
}

/// A Zotero answering with nothing (a new profile, a data directory not found) takes nothing
/// as deleted, says so, and once its items are back each highlight is there once.
#[tokio::test]
async fn an_empty_zotero_takes_nothing_as_deleted() {
    for release in [Release::Seven, Release::Ten] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::as_release(release).await;
        zotero.put([
            article(TITLE),
            attachment(PDF, ARTICLE),
            annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
            annotation("ANNOTAT2", "note", "", "a note in Zotero"),
        ]);
        let first = read(&engine, &server).await;
        let paper = book_of(&first, ARTICLE);
        let before: Vec<i64> = engine
            .list_highlights(paper)
            .await
            .unwrap()
            .iter()
            .map(|h| h.id)
            .collect();

        let saved = std::mem::take(&mut zotero.lib().items);
        let added = std::mem::take(&mut zotero.lib().added);
        zotero.lib().by_edit = None;
        let empty = read(&engine, &server).await;
        assert_eq!((empty.listed, empty.removed), (0, 0), "{release:?}");
        assert_eq!(engine.list_highlights(paper).await.unwrap().len(), 2);

        zotero.lib().items = saved;
        zotero.lib().added = added;
        zotero.lib().by_edit = None;
        let back = read(&engine, &server).await;
        assert_eq!(back.highlights.inserted, 0, "{release:?}");
        let after: Vec<i64> = engine
            .list_highlights(paper)
            .await
            .unwrap()
            .iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(after, before);
        assert_eq!(live_books(&engine).await, 1);
    }
}

/// Zotero 10 set up again numbers the same items from the start: every item is read again,
/// edits made meanwhile are taken in, and nothing is taken as deleted.
#[tokio::test]
async fn zotero_set_up_again_is_read_again_whole() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
        annotation("ANNOTAT2", "highlight", "had that kind of beauty", ""),
    ]);
    for _ in 0..20 {
        let again = zotero.lib().items["ANNOTAT2"].clone();
        zotero.put([again]);
    }
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);

    zotero.set_up_again();
    {
        let mut lib = zotero.lib();
        for (key, field, value) in [
            (ARTICLE, "title", json!("Retitled in Zotero")),
            ("ANNOTAT1", "annotationComment", json!("edited in Zotero")),
        ] {
            let item = lib.items.get_mut(key).unwrap();
            item["data"][field] = value;
        }
    }
    zotero.put([annotation("ANNOTAT3", "highlight", "a new one", "")]);
    let second = read(&engine, &server).await;
    assert_eq!(second.changed, Some(ZoteroChange::Installation));
    assert!(second.complete);
    assert_eq!(
        engine
            .get_book(paper)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Retitled in Zotero")
    );
    assert_eq!(
        marks(&engine, paper).await,
        [
            "Miss Brooke | edited in Zotero",
            "a new one",
            "had that kind of beauty"
        ]
    );
    assert_eq!(second.removed, 0);
    let third = read(&engine, &server).await;
    assert_eq!((third.read, third.changed), (0, None));
}

/// A Zotero put back from a backup is at an earlier version than the last read saw: every item
/// is read again, each as the backup has it, and nothing is taken as deleted.
#[tokio::test]
async fn a_zotero_put_back_from_a_backup_is_read_again_whole() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
    ]);
    let backup = {
        let lib = zotero.lib();
        (lib.items.clone(), lib.added.clone(), lib.version)
    };
    zotero.put([
        article("Retitled after the backup"),
        annotation("ANNOTAT2", "highlight", "had that kind of beauty", ""),
    ]);
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);
    {
        let mut lib = zotero.lib();
        (lib.items, lib.added, lib.version) = backup;
        lib.by_edit = None;
    }
    let second = read(&engine, &server).await;
    assert_eq!(second.changed, Some(ZoteroChange::Earlier));
    assert!(second.complete);
    assert_eq!(
        engine
            .get_book(paper)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some(TITLE)
    );
    assert_eq!(second.removed, 0);
    assert_eq!(marks(&engine, paper).await.len(), 2);
    let third = read(&engine, &server).await;
    assert_eq!((third.read, third.changed), (0, None));
}

/// Zotero 9 and 10 answer a request naming keys with the children of each item named too, and
/// cut the answer at its limit: a read asks for items otherwise, and has each work and each
/// highlight after one read, however many annotations hang under a work.
#[tokio::test]
async fn children_zotero_adds_to_an_answer_take_no_item_s_place() {
    for release in [Release::Nine, Release::Ten] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::as_release(release).await;
        zotero.put([article(TITLE), attachment(PDF, ARTICLE)]);
        zotero.put((0..60).map(|i| {
            annotation(
                &format!("ANN{i:05}"),
                "highlight",
                &format!("passage {i}"),
                "",
            )
        }));
        zotero.put([middlemarch()]);
        let report = read(&engine, &server).await;
        assert!(report.complete, "{release:?}");
        assert_eq!(report.works.len(), 2);
        assert_eq!(report.highlights.inserted, 60);
        assert_eq!(report.annotations_waiting, 0);

        for p in 0..40 {
            let (w, a) = (format!("WORK{p:04}"), format!("ATTA{p:04}"));
            let mut work = keyed(article(&format!("Provincial paper number {p}")), &w);
            work["data"]["DOI"] = json!(format!("10.5555/own.{p}"));
            zotero.put([work, attachment(&a, &w)]);
            zotero.put((0..3).map(|i| {
                annotation_on(
                    &format!("A{p:03}N{i:03}"),
                    &a,
                    "highlight",
                    &format!("p{p} passage {i}"),
                    "",
                )
            }));
        }
        let many = read(&engine, &server).await;
        assert!(many.complete, "{release:?}");
        assert_eq!((many.works.len(), many.highlights.inserted), (40, 120));
        assert_eq!(live_books(&engine).await, 42);
        assert!(
            zotero.requests().iter().all(|r| !r.contains("itemKey")),
            "{release:?}"
        );
    }
}

/// A read that stops part way, as Zotero fails to answer or answers that its database is busy,
/// as this library's database refuses a write, or as the read is dropped, loses nothing: the
/// next read takes in all of it, each highlight once.
#[tokio::test]
async fn a_read_that_stops_part_way_loses_nothing() {
    #[derive(Debug, Clone, Copy)]
    enum Stop {
        Zotero(usize),
        Dropped(usize),
        Database,
    }
    let mut stops: Vec<Stop> = (0..8).map(Stop::Zotero).collect();
    stops.extend([Stop::Dropped(3), Stop::Dropped(4), Stop::Database]);
    for release in [Release::Seven, Release::Ten] {
        for stop in &stops {
            let (_tmp, engine) = engine_on_disk().await;
            let (server, zotero) = Zotero::as_release(release).await;
            zotero.put([
                article(TITLE),
                attachment(PDF, ARTICLE),
                annotation("ANNOTAT0", "highlight", "To be trashed", ""),
                annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
            ]);
            let first = read(&engine, &server).await;
            let paper = book_of(&first, ARTICLE);
            zotero.put([middlemarch()]);
            read(&engine, &server).await;

            zotero.put((0..120).map(|i| {
                annotation(
                    &format!("NEW{i:05}"),
                    "highlight",
                    &format!("passage {i:03}"),
                    "",
                )
            }));
            zotero.put([annotation(
                "ANNOTAT1",
                "highlight",
                "Miss Brooke",
                "edited in Zotero",
            )]);
            zotero.trash("ANNOTAT0", true);
            let served = zotero.lib().requests.len();
            match *stop {
                Stop::Zotero(n) => {
                    zotero.lib().fail_after = Some(served + n);
                    if let Ok(r) = engine.read_zotero(&options(&server)).await {
                        assert_eq!(r.complete, r.stopped.is_none(), "{stop:?}: {r:?}");
                    }
                }
                Stop::Dropped(n) => {
                    {
                        let mut lib = zotero.lib();
                        lib.fail_after = Some(served + n);
                        lib.slow = Some(Duration::from_secs(5));
                    }
                    let opts = options(&server);
                    let read = engine.read_zotero(&opts);
                    assert!(
                        tokio::time::timeout(Duration::from_millis(500), read)
                            .await
                            .is_err(),
                        "{stop:?}"
                    );
                }
                Stop::Database => {
                    sql(
                        &engine,
                        "CREATE TRIGGER busy BEFORE INSERT ON highlights
                          WHEN (SELECT count(*) FROM highlights) >= 40
                         BEGIN SELECT RAISE(ABORT, 'database is locked'); END",
                    )
                    .await;
                    let r = engine.read_zotero(&options(&server)).await.unwrap();
                    assert!(r.stopped.is_some() && !r.complete, "{r:?}");
                    sql(&engine, "DROP TRIGGER busy").await;
                }
            }
            {
                let mut lib = zotero.lib();
                lib.fail_after = None;
                lib.slow = None;
            }
            let next = read(&engine, &server).await;
            assert!(next.complete, "{release:?} {stop:?}: {next:?}");
            let on_paper = marks(&engine, paper).await;
            assert_eq!(on_paper.len(), 121, "{release:?} {stop:?}: {on_paper:?}");
            assert!(
                on_paper.contains(&"Miss Brooke | edited in Zotero".to_string()),
                "{release:?} {stop:?}"
            );
            assert!(
                !on_paper.contains(&"To be trashed".to_string()),
                "{release:?} {stop:?}"
            );
            assert_eq!(next.annotations_waiting, 0);
            let again = read(&engine, &server).await;
            assert_eq!(
                (again.read, again.highlights.inserted),
                (0, 0),
                "{release:?} {stop:?}"
            );
            assert_eq!(
                every_highlight(&engine).await.len(),
                121,
                "{release:?} {stop:?}"
            );
            assert_eq!(live_books(&engine).await, 2);
        }
    }
}

/// `n` works, each with a PDF holding two highlights.
fn works(n: usize) -> Vec<Value> {
    (0..n)
        .flat_map(|i| {
            let (work, pdf) = (format!("W{i:07}"), format!("P{i:07}"));
            [
                paper(
                    &work,
                    &format!("Provincial Study {i}"),
                    &format!("Brooke{i}"),
                ),
                attachment(&pdf, &work),
                highlight(&format!("A{i:07}"), &pdf, &format!("first passage {i}")),
                highlight(&format!("B{i:07}"), &pdf, &format!("second passage {i}")),
            ]
        })
        .collect()
}

/// How many highlights each book holds, by book.
async fn highlights_by_book(engine: &Engine) -> BTreeMap<i64, i64> {
    let pool = sqlx::SqlitePool::connect(engine.db_url()).await.unwrap();
    let all: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT b.id, count(h.id) FROM books b LEFT JOIN highlights h ON h.book_id = b.id
          GROUP BY b.id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    all.into_iter().collect()
}

/// Drives `read` until the library holds `books` books, then drops it.
async fn drop_once_it_wrote(
    engine: &Engine,
    read: impl std::future::Future<Output = bookmole::Result<ZoteroReport>>,
    books: usize,
) {
    let mut read = std::pin::pin!(read);
    loop {
        tokio::select! {
            r = &mut read => panic!("the read ended before it was dropped: {r:?}"),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
        if highlights_by_book(engine).await.len() >= books {
            return;
        }
    }
}

/// A first read keeps a work whole or not at all: where writing stops part way through a work's
/// highlights, its book is not kept without them, and the next read places it.
#[tokio::test]
async fn a_work_whose_highlights_cannot_be_written_is_not_kept_without_them() {
    const WORKS: usize = 12;
    let (_tmp, engine) = engine_on_disk().await;
    let (server, zotero) = Zotero::start().await;
    zotero.sign_in(42);
    zotero.put(works(WORKS));
    // The sixth work's second highlight cannot be written.
    sql(
        &engine,
        "CREATE TRIGGER busy BEFORE INSERT ON highlights
          WHEN (SELECT count(*) FROM highlights) >= 11
         BEGIN SELECT RAISE(ABORT, 'database is locked'); END",
    )
    .await;
    let stopped = engine.read_zotero(&options(&server)).await.unwrap();
    assert!(
        stopped.stopped.is_some() && !stopped.complete,
        "{stopped:?}"
    );
    let kept = highlights_by_book(&engine).await;
    assert_eq!(kept.len(), 5, "{kept:?}");
    assert!(kept.values().all(|&n| n == 2), "{kept:?}");
    sql(&engine, "DROP TRIGGER busy").await;

    let next = read(&engine, &server).await;
    assert!(next.complete, "{next:?}");
    let all = highlights_by_book(&engine).await;
    assert_eq!(all.len(), WORKS, "{all:?}");
    assert!(all.values().all(|&n| n == 2), "{all:?}");
}

/// A first read dropped part way, as when the app quits, keeps whole the works it wrote, and the
/// next read goes on from them: each work one book with its highlights, none twice.
#[tokio::test]
async fn a_first_read_dropped_part_way_keeps_whole_works_and_the_next_goes_on() {
    const WORKS: usize = 300;
    let (_tmp, engine) = engine_on_disk().await;
    let (server, zotero) = Zotero::start().await;
    zotero.sign_in(42);
    zotero.put(works(WORKS));
    let opts = options(&server);
    drop_once_it_wrote(&engine, engine.read_zotero(&opts), 20).await;
    let kept = highlights_by_book(&engine).await;
    assert!(kept.len() < WORKS, "{}", kept.len());
    assert!(kept.values().all(|&n| n == 2), "{kept:?}");

    let next = read(&engine, &server).await;
    assert!(next.complete, "{next:?}");
    let all = highlights_by_book(&engine).await;
    assert_eq!(all.len(), WORKS);
    assert!(all.values().all(|&n| n == 2), "{all:?}");
    let again = read(&engine, &server).await;
    assert_eq!((again.read, again.highlights.inserted), (0, 0));
}

/// Another write waits no more than a moment for a first read of a large library, which lets the
/// lock go between the chunks it writes in.
#[tokio::test]
async fn a_write_meanwhile_waits_a_moment_for_a_first_read() {
    let (_tmp, engine) = engine_on_disk().await;
    let (server, zotero) = Zotero::start().await;
    zotero.sign_in(42);
    zotero.put(works(400));
    let opts = options(&server);
    let mut read = std::pin::pin!(engine.read_zotero(&opts));
    while highlights_by_book(&engine).await.is_empty() {
        tokio::select! {
            r = &mut read => panic!("the read ended before anything was written: {r:?}"),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }
    let read = async {
        let report = read.await.unwrap();
        (report, Instant::now())
    };
    let writes = async {
        let mut waits = Vec::new();
        for i in 0..5 {
            let begun = Instant::now();
            engine
                .create_list(&format!("List {i}"), None)
                .await
                .unwrap();
            waits.push(begun.elapsed());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        (waits, Instant::now())
    };
    let ((report, read_ended), (waits, writes_ended)) = tokio::join!(read, writes);
    assert!(report.complete, "{report:?}");
    assert!(
        writes_ended < read_ended,
        "the writes waited for the whole read: {waits:?}"
    );
    // Within the second a writer waits at most, and well short of the time it gives up at.
    assert!(
        waits.iter().all(|w| *w < Duration::from_secs(4)),
        "{waits:?}"
    );
}

/// A change larger than one read takes is taken over several reads, each going on from what
/// the last kept, never more than a page of items an answer: in a first read, and in a later one
/// looking through what Zotero edited since; every annotation is placed once.
#[tokio::test]
async fn a_change_of_a_quarter_million_items_is_read_over_several_reads() {
    const ITEMS: usize = 250_000;
    // Few enough left by the first read that the third asks for them one by one.
    const FIRST: usize = 102_000;
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    let mut items = vec![article(TITLE), attachment(PDF, ARTICLE)];
    let mut annotations = 0;
    while items.len() < ITEMS {
        let n = items.len();
        items.push(if n % 125 == 0 {
            annotations += 1;
            annotation(
                &format!("A{n:07}"),
                "highlight",
                &format!("passage {n}"),
                "",
            )
        } else {
            item(
                &format!("N{n:07}"),
                json!({"itemType": "note", "parentItem": ARTICLE, "note": "<p>a note</p>"}),
            )
        });
    }
    let later = items.split_off(FIRST);
    zotero.put(items);
    let mut reads = vec![read(&engine, &server).await];
    zotero.put(later);
    loop {
        let report = read(&engine, &server).await;
        let done = report.complete;
        reads.push(report);
        if done || reads.len() > 5 {
            break;
        }
    }
    assert_eq!(reads.len(), 3, "100,000 a read");
    assert_eq!(
        reads.iter().map(|r| r.read).sum::<usize>(),
        ITEMS,
        "each item taken once"
    );
    assert_eq!(reads[0].left, FIRST - 100_000);
    assert_eq!(reads[1].left, ITEMS - 200_000);
    assert_eq!(
        reads.iter().map(|r| r.highlights.inserted).sum::<usize>(),
        annotations
    );
    assert_eq!(reads.last().unwrap().annotations_waiting, 0);
    let paper = book_of(&reads[0], ARTICLE);
    assert_eq!(
        engine.list_highlights(paper).await.unwrap().len(),
        annotations
    );
    assert_eq!(live_books(&engine).await, 1);
    for request in zotero.requests() {
        assert!(!request.contains("itemKey"), "{request}");
        let limit = request
            .split('&')
            .find_map(|p| p.strip_prefix("limit="))
            .map(|l| l.parse::<usize>().unwrap());
        assert!(limit.is_none_or(|l| l <= 100), "{request}");
    }
    assert_eq!(read(&engine, &server).await.read, 0);
}

/// A Zotero signed in to zotero.org names its works by the user's number, so the same work read
/// on another computer is the same item; a work read before signing in keeps its book and gains
/// that name.
#[tokio::test]
async fn a_zotero_signed_in_later_names_its_works_by_the_user_and_makes_no_second_book() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
    ]);
    let first = read(&engine, &server).await;
    let paper = book_of(&first, ARTICLE);
    assert_eq!(zotero_ids(&engine, paper).await, ["library/items/ARTICLE2"]);

    zotero.sign_in(475_425);
    let second = read(&engine, &server).await;
    assert_eq!(
        second.changed,
        Some(ZoteroChange::Library {
            was: None,
            now: Some("users/475425".into())
        })
    );
    assert_eq!(book_of(&second, ARTICLE), paper);
    assert_eq!(
        zotero_ids(&engine, paper).await,
        ["library/items/ARTICLE2", "users/475425/items/ARTICLE2"]
    );
    zotero.put([annotation(
        "ANNOTAT2",
        "underline",
        "her plain garments",
        "",
    )]);
    let third = read(&engine, &server).await;
    assert!(third.works.is_empty(), "{third:?}");
    assert_eq!(third.highlights.inserted, 1);
    assert_eq!(engine.list_highlights(paper).await.unwrap().len(), 2);
    assert_eq!(live_books(&engine).await, 1);
}

/// A book never holds items of two zotero.org libraries: once Zotero is signed in to another
/// user, straight away or after a time signed out, its works are made books of their own, and
/// the reader cannot link one to a book of the first.
#[tokio::test]
async fn a_book_never_holds_items_of_two_zotero_org_libraries() {
    for users in [&[42, 77][..], &[42, 0, 77]] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::start().await;
        zotero.sign_in(users[0]);
        zotero.put([
            article(TITLE),
            attachment(PDF, ARTICLE),
            annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
        ]);
        let first = read(&engine, &server).await;
        let paper = book_of(&first, ARTICLE);
        for &user in &users[1..] {
            zotero.sign_in(user);
            let again = read(&engine, &server).await;
            assert!(
                matches!(again.changed, Some(ZoteroChange::Library { .. })),
                "{again:?}"
            );
        }
        assert_eq!(live_books(&engine).await, 2, "{users:?}");
        let other = engine
            .list_books(&Default::default())
            .await
            .unwrap()
            .into_iter()
            .filter_map(|b| b.id)
            .find(|&b| b != paper)
            .unwrap();
        assert_eq!(
            zotero_ids(&engine, paper).await,
            ["library/items/ARTICLE2", "users/42/items/ARTICLE2"],
            "{users:?}"
        );
        assert_eq!(
            zotero_ids(&engine, other).await,
            ["library/items/ARTICLE2", "users/77/items/ARTICLE2"],
            "{users:?}"
        );
        assert_eq!(marks(&engine, other).await, ["Miss Brooke"]);
        zotero.put([middlemarch()]);
        let novel = book_of(&read(&engine, &server).await, BOOK);
        assert!(engine.link_zotero_work(ARTICLE, paper).await.is_err());
        assert!(engine.link_zotero_work(BOOK, novel).await.is_ok());
    }
}

/// A citation key Zotero gives that the library cannot hold is said in the read's summary.
#[tokio::test]
async fn a_citation_key_the_library_cannot_hold_is_said() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    let mut work = article(TITLE);
    work["data"]["citationKey"] = json!("brooke 1871 {draft}");
    zotero.put([work]);
    let report = read(&engine, &server).await;
    assert_eq!(
        report.refused_keys,
        [(ARTICLE.to_string(), "brooke 1871 {draft}".to_string())]
    );
}

#[tokio::test]
async fn a_zotero_that_refuses_or_is_not_there_says_so_and_changes_nothing() {
    let (_tmp, engine) = engine().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403).set_body_string("Local API is not enabled"))
        .mount(&server)
        .await;
    let e = engine.read_zotero(&options(&server)).await.unwrap_err();
    assert!(e.to_string().contains("allow other applications"), "{e}");

    let gone = ZoteroOptions {
        base: Some("http://127.0.0.1:9/api".into()),
        new: false,
    };
    assert!(engine.read_zotero(&gone).await.is_err());

    let garbled = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .mount(&garbled)
        .await;
    assert!(engine.read_zotero(&options(&garbled)).await.is_err());
    assert_eq!(live_books(&engine).await, 0);
}

/// Zotero's DOI for a work is only its word: it makes the work one with a book a provider
/// identified only where their titles agree.
#[tokio::test]
async fn a_work_naming_a_doi_a_book_holds_under_another_title_stays_apart() {
    let (_tmp, engine) = engine().await;
    let identified = engine
        .save_book(&Book {
            title: Some("Bulstrode's Bank and Its Failure".into()),
            authors: vec!["Harriet Bulstrode".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    engine
        .storage()
        .link_item_identifier(
            identified,
            "doi",
            "10.5555/own.1",
            bookmole::Source::Crossref,
        )
        .await
        .unwrap();
    let (server, zotero) = Zotero::start().await;
    zotero.put([article(TITLE)]);
    let report = read(&engine, &server).await;
    assert!(
        matches!(report.works[0].outcome, ZoteroOutcome::Created { .. }),
        "{:?}",
        report.works
    );
    let paper = book_of(&report, ARTICLE);
    assert_ne!(paper, identified);
    assert_eq!(live_books(&engine).await, 2);
    let source_of = |ids: Vec<bookmole::ItemIdentifier>| {
        ids.into_iter()
            .find(|i| i.scheme == "doi")
            .map(|i| i.source)
    };
    assert_eq!(
        source_of(engine.item_identifiers(identified).await.unwrap()).as_deref(),
        Some("crossref")
    );
    assert_eq!(
        source_of(engine.item_identifiers(paper).await.unwrap()).as_deref(),
        Some("zotero-relation")
    );
}

/// A paper of its own key naming no DOI.
fn paper(key: &str, title: &str, author: &str) -> Value {
    item(
        key,
        json!({
            "itemType": "journalArticle", "title": title,
            "creators": [{"creatorType": "author", "firstName": "Dorothea", "lastName": author}],
            "publicationTitle": "Journal of Provincial Studies", "date": "1871"
        }),
    )
}

fn lone_pdf(key: &str, filename: &str) -> Value {
    item(
        key,
        json!({"itemType": "attachment", "linkMode": "imported_file",
               "contentType": "application/pdf", "filename": filename}),
    )
}

fn highlight(key: &str, on: &str, text: &str) -> Value {
    annotation_on(key, on, "highlight", text, "")
}

async fn save(engine: &Engine, title: &str, author: &str) -> i64 {
    engine
        .save_book(&Book {
            title: Some(title.into()),
            authors: vec![author.into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap()
}

/// The book the reader's merge of `src` and `dst` left.
async fn merge(engine: &Engine, src: i64, dst: i64) -> i64 {
    engine.merge_books(src, dst).await.unwrap().remains
}

/// The reader merging the book a work was placed on takes the work along: later reads land on
/// the book it went into, as often as the reader merges, and no highlight is written twice;
/// whether or not Zotero is signed in to zotero.org.
#[tokio::test]
async fn a_work_follows_its_book_into_the_reader_s_merges() {
    for user in [0, 42] {
        let (_tmp, engine) = engine().await;
        let own = save(&engine, "A Treatise on Fever", "Tertius Lydgate").await;
        let (server, zotero) = Zotero::start().await;
        zotero.sign_in(user);
        zotero.put([
            lone_pdf(PDF, "scan-0042.pdf"),
            highlight("ANNOTAT1", PDF, "C one"),
            highlight("ANNOTAT2", PDF, "C two"),
        ]);
        let made = book_of(&read(&engine, &server).await, PDF);
        assert_ne!(made, own);
        let mut on = merge(&engine, made, own).await;

        let second = read(&engine, &server).await;
        assert!(second.works.is_empty(), "{user}: {second:?}");
        assert_eq!(live_books(&engine).await, 1, "{user}");
        assert_eq!(marks(&engine, on).await, ["C one", "C two"], "{user}");

        for (n, words) in ["C three", "C four"].into_iter().enumerate() {
            zotero.put([highlight(&format!("ANNOTAT{}", n + 3), PDF, words)]);
            let r = read(&engine, &server).await;
            assert_eq!(
                (r.highlights.inserted, r.annotations_waiting),
                (1, 0),
                "{user}: {r:?}"
            );
            assert_eq!(live_books(&engine).await, 1, "{user}");
            assert_eq!(marks(&engine, on).await.len(), n + 3, "{user}");
            let shelf = save(&engine, &format!("Fever, shelf {n}"), "Tertius Lydgate").await;
            on = merge(&engine, on, shelf).await;
        }
        let last = read(&engine, &server).await;
        assert_eq!((last.read, last.highlights.inserted), (0, 0), "{user}");
        assert_eq!(
            marks(&engine, on).await,
            ["C four", "C one", "C three", "C two"],
            "{user}"
        );
    }
}

/// Two works of one paper in Zotero, each made a book, merged by the reader: both works stay on
/// the book that remains, and later annotations of either land there.
#[tokio::test]
async fn two_works_of_one_paper_merged_by_the_reader_stay_one_book() {
    for user in [0, 42] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::start().await;
        zotero.sign_in(user);
        zotero.put([
            paper("WORKAAA1", TITLE, "Brooke"),
            attachment("PDFAAAA1", "WORKAAA1"),
            highlight("ANNA0001", "PDFAAAA1", "first passage"),
            paper("WORKBBB2", &format!("{TITLE} (preprint)"), "Brooke"),
            attachment("PDFBBBB2", "WORKBBB2"),
            highlight("ANNB0001", "PDFBBBB2", "B one"),
        ]);
        let first = read(&engine, &server).await;
        let (one, two) = (book_of(&first, "WORKAAA1"), book_of(&first, "WORKBBB2"));
        assert_ne!(one, two, "{user}");
        let on = merge(&engine, two, one).await;

        let second = read(&engine, &server).await;
        assert!(second.works.is_empty(), "{user}: {second:?}");
        zotero.put([highlight("ANNB0002", "PDFBBBB2", "B two")]);
        let third = read(&engine, &server).await;
        assert_eq!(
            (third.highlights.inserted, third.annotations_waiting),
            (1, 0),
            "{user}"
        );
        assert_eq!(live_books(&engine).await, 1, "{user}");
        assert_eq!(
            marks(&engine, on).await,
            ["B one", "B two", "first passage"],
            "{user}"
        );
    }
}

/// A work made a book that joins at once the book holding its DOI is on the book it joined:
/// its annotations are written there, and later reads find it there, without making it again.
#[tokio::test]
async fn a_work_joined_at_once_by_its_doi_stays_on_the_book_it_joined() {
    for user in [0, 42] {
        let (_tmp, engine) = engine().await;
        // Its authors are not the work's, so no title finds it; its title agrees, so the DOI
        // joins them.
        let identified = save(&engine, TITLE, "Celia Vincy").await;
        engine
            .storage()
            .link_item_identifier(
                identified,
                "doi",
                "10.5555/own.1",
                bookmole::Source::Crossref,
            )
            .await
            .unwrap();
        let (server, zotero) = Zotero::start().await;
        zotero.sign_in(user);
        zotero.put([
            article(TITLE),
            attachment(PDF, ARTICLE),
            annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
        ]);
        let first = read(&engine, &server).await;
        assert!(
            matches!(
                first.works[0].outcome,
                ZoteroOutcome::Matched {
                    by: ZoteroMatch::Joined,
                    ..
                }
            ),
            "{user}: {first:?}"
        );
        let on = book_of(&first, ARTICLE);
        assert_eq!(live_books(&engine).await, 1, "{user}");
        assert_eq!(
            (first.highlights.inserted, first.annotations_waiting),
            (1, 0),
            "{user}"
        );
        let again = read(&engine, &server).await;
        assert!(again.works.is_empty(), "{user}: {again:?}");

        zotero.put([annotation(
            "ANNOTAT2",
            "highlight",
            "had that kind of beauty",
            "",
        )]);
        let later = read(&engine, &server).await;
        assert_eq!(
            (later.highlights.inserted, later.annotations_waiting),
            (1, 0),
            "{user}"
        );
        assert_eq!(live_books(&engine).await, 1, "{user}");
        assert_eq!(
            marks(&engine, on).await,
            ["Miss Brooke", "had that kind of beauty"],
            "{user}"
        );
    }
}

/// Two works of one paper naming one DOI in one Zotero: the second, kept from the first's book
/// by its name, is made a book that joins the first's at once. Both works are on that book, and
/// every annotation of either is written there once.
#[tokio::test]
async fn two_works_naming_one_doi_in_one_zotero_are_one_book() {
    for user in [0, 42] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::start().await;
        zotero.sign_in(user);
        zotero.put([
            keyed(article(TITLE), "WORKAAA1"),
            attachment("PDFAAAA1", "WORKAAA1"),
            highlight("ANNA0001", "PDFAAAA1", "first passage"),
            keyed(article(TITLE), "WORKBBB2"),
            attachment("PDFBBBB2", "WORKBBB2"),
            highlight("ANNB0001", "PDFBBBB2", "B one"),
        ]);
        let first = read(&engine, &server).await;
        let on = book_of(&first, "WORKAAA1");
        assert_eq!(book_of(&first, "WORKBBB2"), on, "{user}: {first:?}");
        let made = first
            .works
            .iter()
            .filter(|w| matches!(w.outcome, ZoteroOutcome::Created { .. }))
            .count();
        assert_eq!(made, 1, "{user}: {first:?}");
        assert_eq!(
            (first.highlights.inserted, first.annotations_waiting),
            (2, 0),
            "{user}"
        );
        let again = read(&engine, &server).await;
        assert!(again.works.is_empty(), "{user}: {again:?}");
        zotero.put([highlight("ANNB0002", "PDFBBBB2", "B two")]);
        let later = read(&engine, &server).await;
        assert_eq!(
            (later.highlights.inserted, later.annotations_waiting),
            (1, 0),
            "{user}"
        );
        assert_eq!(live_books(&engine).await, 1, "{user}");
        assert_eq!(
            marks(&engine, on).await,
            ["B one", "B two", "first passage"],
            "{user}"
        );
    }
}

/// A work whose book is gone, folded away by something that left no trail, is not made a book
/// again while a book holds its name: where its title finds no book, it waits for the reader to
/// say which book it is.
#[tokio::test]
async fn a_work_whose_book_went_where_nothing_says_waits_for_the_reader() {
    let (_tmp, engine) = engine_on_disk().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        paper(ARTICLE, TITLE, "Brooke"),
        attachment(PDF, ARTICLE),
        highlight("ANNOTAT1", PDF, "Miss Brooke"),
    ]);
    let on = book_of(&read(&engine, &server).await, ARTICLE);
    sql(
        &engine,
        "UPDATE zotero_items SET data = json_set(data, '$.bookmole.book', 9999)
          WHERE key = 'ARTICLE2'",
    )
    .await;
    // Retitled in Zotero past what its title would find.
    zotero.put([paper(
        ARTICLE,
        "Sketches of Rome for a Gentleman's Journal",
        "Ladislaw",
    )]);
    let r = read(&engine, &server).await;
    let [w] = r.works.as_slice() else {
        panic!("{r:?}")
    };
    let ZoteroOutcome::Unmatched { candidates } = &w.outcome else {
        panic!("{r:?}")
    };
    assert_eq!(
        candidates.iter().map(|c| c.book_id).collect::<Vec<_>>(),
        [on]
    );
    assert_eq!(live_books(&engine).await, 1);

    let linked = engine.link_zotero_work(ARTICLE, on).await.unwrap();
    assert_eq!(book_of(&linked, ARTICLE), on);
    assert!(read(&engine, &server).await.works.is_empty());
    assert_eq!(live_books(&engine).await, 1);
    assert_eq!(marks(&engine, on).await, ["Miss Brooke"]);
}

/// Each card as `(its book, its highlight's book, word)`.
async fn cards(engine: &Engine) -> Vec<(i64, Option<i64>, String)> {
    let pool = sqlx::SqlitePool::connect(engine.db_url()).await.unwrap();
    let all = sqlx::query_as(
        "SELECT f.book_id, h.book_id, f.word FROM flashcards f
           LEFT JOIN highlights h ON h.id = f.highlight_id ORDER BY f.id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    all
}

/// A card on a highlight Zotero moves to another work's book goes along with it, as a merge of
/// the two books takes it; where that book has a card of the same word, the card gives way to
/// it, as in a merge. No card is left on a book its highlight is not on.
#[tokio::test]
async fn a_card_goes_with_its_highlight_to_another_work_s_book() {
    for clash in [false, true] {
        let (_tmp, engine) = engine_on_disk().await;
        let (server, zotero) = Zotero::start().await;
        zotero.put([
            paper("WORKAAA1", TITLE, "Brooke"),
            attachment("PDFAAAA1", "WORKAAA1"),
            highlight("ANNA0001", "PDFAAAA1", "first passage"),
            paper("WORKCCC3", "Dorothea's Letters from Rome", "Casaubon"),
            attachment("PDFCCCC3", "WORKCCC3"),
            highlight("ANNC0001", "PDFCCCC3", "a passage in Rome"),
        ]);
        let first = read(&engine, &server).await;
        let (from, to) = (book_of(&first, "WORKAAA1"), book_of(&first, "WORKCCC3"));
        let on_from = engine.list_highlights(from).await.unwrap()[0].id;
        let on_to = engine.list_highlights(to).await.unwrap()[0].id;
        engine
            .create_flashcard(from, Some(on_from), "Brooke", Some("first passage"))
            .await
            .unwrap();
        let theirs = if clash { "Brooke" } else { "Rome" };
        engine
            .create_flashcard(to, Some(on_to), theirs, Some("a passage in Rome"))
            .await
            .unwrap();
        let mut moved = zotero.lib().items["PDFAAAA1"].clone();
        moved["data"]["parentItem"] = json!("WORKCCC3");
        zotero.put([moved]);
        read(&engine, &server).await;
        let held = cards(&engine).await;
        assert!(
            held.iter().all(|(book, on, _)| *on == Some(*book)),
            "{clash}: {held:?}"
        );
        let expected: Vec<(i64, Option<i64>, String)> = if clash {
            vec![(to, Some(to), "Brooke".into())]
        } else {
            vec![
                (to, Some(to), "Brooke".into()),
                (to, Some(to), "Rome".into()),
            ]
        };
        assert_eq!(held, expected, "{clash}");
    }
}

/// A highlight keeps one name through every change of the library its Zotero is known by: an
/// installation's becomes a zotero.org library's once Zotero signs in, and stays so when Zotero
/// signs out or is set up again, so no other device's next read finds it gone. Another
/// zotero.org library is another library, its work another book. The reader's note stays on.
#[tokio::test]
async fn a_highlight_keeps_one_name_through_every_change_of_library() {
    let (_tmp, engine) = engine_on_disk().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        paper(ARTICLE, TITLE, "Brooke"),
        attachment(PDF, ARTICLE),
        highlight("ANNOTAT1", PDF, "Miss Brooke"),
    ]);
    let book = book_of(&read(&engine, &server).await, ARTICLE);
    let h = engine.list_highlights(book).await.unwrap()[0].id;
    engine
        .set_annotation(h, Some("the reader's own thought"))
        .await
        .unwrap();
    let named = |engine: &Engine| {
        let url = engine.db_url().to_string();
        async move {
            let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
            let all: Vec<(i64, Option<String>, Option<String>)> =
                sqlx::query_as("SELECT book_id, origin_id, annotation FROM highlights ORDER BY id")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            pool.close().await;
            all
        }
    };
    let note = Some("the reader's own thought".to_string());
    let one =
        |book: i64, name: &str| vec![(book, Some(format!("{name}/items/ANNOTAT1")), note.clone())];
    assert_eq!(named(&engine).await, one(book, "installation/install-1"));
    zotero.sign_in(42);
    read(&engine, &server).await;
    assert_eq!(named(&engine).await, one(book, "users/42"));
    zotero.sign_in(0);
    zotero.set_up_again();
    read(&engine, &server).await;
    assert_eq!(named(&engine).await, one(book, "users/42"));
    zotero.sign_in(43);
    let r = read(&engine, &server).await;
    let other = book_of(&r, ARTICLE);
    assert_ne!(other, book);
    assert_eq!(named(&engine).await, one(other, "users/43"));
}

/// A PDF moved in Zotero to another work, as filing it again or Zotero's Merge Items does,
/// takes its highlights to that work's book, each once, with what the reader wrote on them.
#[tokio::test]
async fn a_pdf_moved_to_another_work_takes_its_highlights_along() {
    for release in [Release::Seven, Release::Ten] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::as_release(release).await;
        zotero.put([
            paper("WORKAAA1", TITLE, "Brooke"),
            attachment("PDFAAAA1", "WORKAAA1"),
            highlight("ANNA0001", "PDFAAAA1", "first passage"),
            highlight("ANNA0002", "PDFAAAA1", "second passage"),
            paper("WORKCCC3", "Dorothea's Letters from Rome", "Casaubon"),
            attachment("PDFCCCC3", "WORKCCC3"),
        ]);
        let first = read(&engine, &server).await;
        let (from, to) = (book_of(&first, "WORKAAA1"), book_of(&first, "WORKCCC3"));
        let worked = engine
            .list_highlights(from)
            .await
            .unwrap()
            .into_iter()
            .find(|h| h.text == "second passage")
            .unwrap();
        engine
            .set_annotation(worked.id, Some("the reader's own thought"))
            .await
            .unwrap();

        let mut moved = zotero.lib().items["PDFAAAA1"].clone();
        moved["data"]["parentItem"] = json!("WORKCCC3");
        zotero.put([moved]);
        let r = read(&engine, &server).await;
        assert_eq!(r.highlights.inserted, 0, "{release:?}: {r:?}");
        assert!(marks(&engine, from).await.is_empty(), "{release:?}");
        assert_eq!(
            marks(&engine, to).await,
            ["first passage", "second passage"],
            "{release:?}"
        );
        let kept = engine.list_highlights(to).await.unwrap();
        let kept = kept.iter().find(|h| h.text == "second passage").unwrap();
        assert_eq!(
            kept.annotation.as_deref(),
            Some("the reader's own thought"),
            "{release:?}"
        );
        assert_eq!(read(&engine, &server).await.read, 0, "{release:?}");
        assert_eq!(marks(&engine, to).await.len(), 2, "{release:?}");
    }
}

/// Zotero's Merge Items: the duplicate work goes to Zotero's trash, keeping its book, and its
/// PDF moves under the work kept, taking its highlights to that work's book.
#[tokio::test]
async fn zotero_s_merge_items_moves_the_duplicate_s_highlights_to_the_work_kept() {
    for release in [Release::Seven, Release::Ten] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::as_release(release).await;
        zotero.put([
            paper("WORKAAA1", TITLE, "Brooke"),
            attachment("PDFAAAA1", "WORKAAA1"),
            highlight("ANNA0001", "PDFAAAA1", "first passage"),
            paper(
                "WORKBBB2",
                "Provincial life in Middlemarch [duplicate]",
                "Brooke",
            ),
            attachment("PDFBBBB2", "WORKBBB2"),
            highlight("ANNB0001", "PDFBBBB2", "B one"),
        ]);
        let first = read(&engine, &server).await;
        let (kept, duplicate) = (book_of(&first, "WORKAAA1"), book_of(&first, "WORKBBB2"));
        assert_ne!(kept, duplicate);
        let mut moved = zotero.lib().items["PDFBBBB2"].clone();
        moved["data"]["parentItem"] = json!("WORKAAA1");
        zotero.put([moved]);
        zotero.trash("WORKBBB2", true);
        let r = read(&engine, &server).await;
        assert_eq!(r.highlights.inserted, 0, "{release:?}: {r:?}");
        assert_eq!(
            marks(&engine, kept).await,
            ["B one", "first passage"],
            "{release:?}"
        );
        assert!(marks(&engine, duplicate).await.is_empty(), "{release:?}");
        assert_eq!(live_books(&engine).await, 2, "{release:?}");
    }
}

/// The look through what Zotero 7 to 9 edited goes on until it reaches an edit made before the
/// last read: a page shorter than asked for, or a count of items smaller than the library,
/// passes over no edit.
#[tokio::test]
async fn the_look_through_edits_goes_past_short_pages_and_short_counts() {
    for (short, off_by) in [(Some(60), 0), (None, -170)] {
        let (_tmp, engine) = engine().await;
        let (server, zotero) = Zotero::as_release(Release::Seven).await;
        zotero.put([
            article(TITLE),
            attachment(PDF, ARTICLE),
            annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
        ]);
        zotero.put((0..250).map(|i| {
            item(
                &format!("NOTE{i:04}"),
                json!({"itemType": "note", "parentItem": ARTICLE, "note": "<p>a note</p>"}),
            )
        }));
        let paper = book_of(&read(&engine, &server).await, ARTICLE);
        zotero.put([annotation(
            "ANNOTAT1",
            "highlight",
            "Miss Brooke",
            "the edit to find",
        )]);
        zotero.put((0..170).map(|i| {
            item(
                &format!("NOTE{i:04}"),
                json!({"itemType": "note", "parentItem": ARTICLE, "note": "<p>edited</p>"}),
            )
        }));
        {
            let mut lib = zotero.lib();
            lib.short_page = short;
            lib.total_off_by = off_by;
        }
        let r = read(&engine, &server).await;
        assert!(r.complete, "{short:?} {off_by}: {r:?}");
        assert_eq!(
            marks(&engine, paper).await,
            ["Miss Brooke | the edit to find"],
            "{short:?} {off_by}"
        );
    }
}

/// Two reads at once, from one engine or from two on one library, take turns: each new work is
/// made a book once, and each annotation a highlight once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_reads_at_once_take_turns() {
    let (tmp, engine) = engine_on_disk().await;
    let mut config = EngineConfig::in_memory(tmp.path());
    config.db_url = engine.db_url().to_string();
    let other = Engine::open(config).await.unwrap();
    let (server, zotero) = Zotero::start().await;
    let mut works = 0;
    for engines in [[&engine, &engine], [&engine, &other]] {
        zotero.put((works..works + 20).flat_map(|n| {
            let (w, p) = (format!("W{n:07}"), format!("P{n:07}"));
            [
                paper(
                    &w,
                    &format!("A study of fever number {n}"),
                    &format!("Author{n}"),
                ),
                attachment(&p, &w),
                highlight(&format!("A{n:07}"), &p, &format!("passage {n}")),
            ]
        }));
        works += 20;
        let o = options(&server);
        let (a, b) = tokio::join!(engines[0].read_zotero(&o), engines[1].read_zotero(&o));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!(a.complete && b.complete, "{a:?} {b:?}");
        assert_eq!(a.works.len() + b.works.len(), 20);
        assert_eq!(live_books(&engine).await, works as i64);
        let all = every_highlight(&engine).await;
        assert_eq!(all.len(), works);
        assert_eq!(
            all.iter().map(|(_, w)| w).collect::<BTreeSet<_>>().len(),
            works
        );
    }
}

/// Another installation of Zotero answering in place of the one a read began with stops the
/// read; the next read takes the new one in whole, each highlight once.
#[tokio::test]
async fn an_installation_answering_in_another_s_place_stops_the_read() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    zotero.put([
        article(TITLE),
        attachment(PDF, ARTICLE),
        annotation("ANNOTAT1", "highlight", "Miss Brooke", ""),
    ]);
    let paper = book_of(&read(&engine, &server).await, ARTICLE);
    zotero.put([annotation(
        "ANNOTAT2",
        "highlight",
        "had that kind of beauty",
        "",
    )]);
    let served = zotero.requests().len();
    zotero.lib().replaced_after = Some(served + 1);
    let stopped = engine.read_zotero(&options(&server)).await.unwrap();
    assert!(
        stopped
            .stopped
            .as_deref()
            .is_some_and(|s| s.contains("another installation")),
        "{stopped:?}"
    );
    assert!(!stopped.complete);

    let next = read(&engine, &server).await;
    assert_eq!(next.changed, Some(ZoteroChange::Installation));
    assert!(next.complete);
    assert_eq!(
        marks(&engine, paper).await,
        ["Miss Brooke", "had that kind of beauty"]
    );
    assert_eq!(live_books(&engine).await, 1);
}

/// The share of this process's time on a processor so far, from `/proc` where there is one.
fn cpu_seconds() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let ticks: f64 = fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?;
    Some(ticks / 100.0)
}

/// The time SQLite spent on each kind of statement, as sqlx reports it: `(statements, seconds)` by
/// the statement's first words.
#[derive(Clone, Default)]
struct SqlTime(Arc<Mutex<BTreeMap<String, (usize, f64)>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for SqlTime {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Seen(Option<f64>, String);
        impl tracing::field::Visit for Seen {
            fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
                if field.name() == "elapsed_secs" {
                    self.0 = Some(value);
                }
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "db.statement"
                    || (field.name() == "summary" && self.1.is_empty())
                {
                    self.1 = value
                        .split_whitespace()
                        .take(8)
                        .collect::<Vec<_>>()
                        .join(" ");
                }
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if (field.name() == "db.statement" || field.name() == "summary")
                    && self.1.is_empty()
                {
                    let text = format!("{value:?}");
                    self.1 = text
                        .split_whitespace()
                        .take(8)
                        .collect::<Vec<_>>()
                        .join(" ");
                }
            }
        }
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let mut seen = Seen::default();
        event.record(&mut seen);
        if let Some(secs) = seen.0 {
            if secs > 0.5 {
                println!("  a statement of {secs:.2} s: {}", seen.1);
            }
            let mut all = self.0.lock().unwrap();
            let entry = all.entry(seen.1).or_default();
            entry.0 += 1;
            entry.1 += secs;
        }
    }
}

/// Measures, in a release build, a first read of `ZOTERO_PROBE_WORKS` works (each a paper, its
/// PDF and two highlights; 500 and 2,500 by default), on disk, while another writer saves a list
/// every 100 ms: the read's time, where it went (before the first request, answering requests
/// here, between them, after the last), the time on a processor, and the writer's waits.
/// `cargo test --release -p bookmole --test zotero -- --ignored --nocapture first_reads_timed`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, run by hand in a release build"]
async fn first_reads_timed() {
    let sql = SqlTime::default();
    if std::env::var("ZOTERO_PROBE_SQL").is_ok() {
        use tracing_subscriber::layer::SubscriberExt;
        let filter = tracing_subscriber::filter::Targets::new()
            .with_target("sqlx::query", tracing::Level::DEBUG);
        // Each worker thread of the runtime emits: a default set on this one would miss them.
        #[allow(
            clippy::disallowed_methods,
            reason = "a measurement installs the subscriber it reads"
        )]
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(tracing_subscriber::Layer::with_filter(sql.clone(), filter)),
        )
        .unwrap();
    }
    let sizes: Vec<usize> = std::env::var("ZOTERO_PROBE_WORKS")
        .map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_else(|_| vec![500, 2_500]);
    for works_n in sizes {
        let opened = Instant::now();
        let (_tmp, engine) = engine_on_disk().await;
        let open = opened.elapsed();
        let (server, zotero) = Zotero::start().await;
        zotero.sign_in(42);
        zotero.put(works(works_n));
        let opts = options(&server);
        let done = std::sync::atomic::AtomicBool::new(false);
        let cpu = cpu_seconds();
        let begun = Instant::now();
        let reading = async {
            let r = engine.read_zotero(&opts).await.unwrap();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            r
        };
        let writing = async {
            let mut waits = Vec::new();
            let mut i = 0;
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                let at = Instant::now();
                engine
                    .create_list(&format!("List {i}"), None)
                    .await
                    .unwrap();
                waits.push(at.elapsed());
                i += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            waits
        };
        let (report, mut waits) = tokio::join!(reading, writing);
        let wall = begun.elapsed();
        let cpu = cpu.zip(cpu_seconds()).map(|(a, b)| b - a);
        assert!(report.complete, "{report:?}");
        let served = zotero.lib().served_at.clone();
        let answering: Duration = served.iter().map(|s| s.1).sum();
        let first = served.first().map(|s| s.0.duration_since(begun));
        let last = served.last().map(|s| s.0 + s.1);
        let after = last.map(|l| (begun + wall).duration_since(l));
        let mut gaps: Vec<(Duration, usize)> = served
            .windows(2)
            .enumerate()
            .map(|(i, w)| (w[1].0.duration_since(w[0].0 + w[0].1), i + 1))
            .collect();
        gaps.sort_unstable_by(|a, b| b.cmp(a));
        waits.sort_unstable();
        let pct = |p: usize| waits.get((waits.len() * p / 100).min(waits.len().saturating_sub(1)));
        println!(
            "{} items ({works_n} works): open {open:?}; read {wall:?}, cpu {cpu:?} s; \
             {} requests, answering here {answering:?}; before the first {first:?}, after the \
             last {after:?}; largest gaps between requests {:?}; writer: {} saves, median {:?}, \
             p95 {:?}, longest {:?}; highlights {}",
            works_n * 4,
            served.len(),
            &gaps[..gaps.len().min(5)],
            waits.len(),
            pct(50),
            pct(95),
            waits.last(),
            report.highlights.inserted,
        );
        let mut kinds: Vec<(String, (usize, f64))> = std::mem::take(&mut *sql.0.lock().unwrap())
            .into_iter()
            .collect();
        if !kinds.is_empty() {
            let total: f64 = kinds.iter().map(|k| k.1.1).sum();
            let count: usize = kinds.iter().map(|k| k.1.0).sum();
            kinds.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
            println!("  SQL: {count} statements, {total:.2} s; the costliest kinds:");
            for (kind, (n, secs)) in kinds.iter().take(12) {
                println!("    {secs:8.3} s {n:8} x  {kind}");
            }
        }
    }
}
