//! The reader's Zotero, read through its local API: every item listed with its version, what is
//! newer than what was kept fetched by key; each work placed on a book, its annotations kept as
//! highlights. Zotero here is a scripted library served on this machine; nothing leaves it.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bookmole::zotero::{ZoteroMatch, ZoteroOptions, ZoteroOutcome, ZoteroReport};
use bookmole::{Book, Engine, HighlightMark, HighlightOrigin, PosKind};
use common::engine;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ARTICLE: &str = "ARTICLE2";
const PDF: &str = "PDFATTA3";
const BOOK: &str = "BOOKKEY4";
const TITLE: &str = "Provincial Life in Middlemarch";

/// The library of a Zotero beside this computer, served as its local API serves it.
#[derive(Clone, Default)]
struct Zotero(Arc<Mutex<Library>>);

#[derive(Default)]
struct Library {
    /// The zotero.org user it is signed in as; 0 where it is not.
    user: u64,
    version: i64,
    items: BTreeMap<String, Value>,
    /// How many keys each request by key named.
    asked: Vec<usize>,
    /// Items as they are once the next listing has been served: an edit made meanwhile.
    after_listing: Vec<Value>,
    /// Whether the next listing names an item badly.
    garble_listing: bool,
}

impl Zotero {
    async fn start() -> (MockServer, Zotero) {
        let server = MockServer::start().await;
        let zotero = Zotero::default();
        Mock::given(method("GET"))
            .and(path("/api/users/0/items"))
            .respond_with(zotero.clone())
            .mount(&server)
            .await;
        (server, zotero)
    }

    fn lib(&self) -> std::sync::MutexGuard<'_, Library> {
        self.0.lock().unwrap()
    }

    /// Puts `items` in the library as they are now, each at a version after the last.
    fn put(&self, items: impl IntoIterator<Item = Value>) {
        let mut lib = self.lib();
        for item in items {
            lib.version += 1;
            let item = versioned(item, lib.version);
            let key = item["key"].as_str().unwrap().to_string();
            lib.items.insert(key, item);
        }
    }

    /// Puts the item `key` in Zotero's trash, or takes it out.
    fn trash(&self, key: &str, trashed: bool) {
        let mut item = self.lib().items[key].clone();
        match trashed {
            true => item["data"]["deleted"] = json!(1),
            false => {
                item["data"].as_object_mut().unwrap().remove("deleted");
            }
        }
        self.put([item]);
    }

    /// Deletes `key` for good, as emptying Zotero's trash does.
    fn forget(&self, key: &str) {
        let mut lib = self.lib();
        lib.version += 1;
        lib.items.remove(key);
    }

    fn sign_in(&self, user: u64) {
        self.lib().user = user;
    }

    fn edit_after_listing(&self, item: Value) {
        self.lib().after_listing.push(item);
    }
}

fn versioned(mut item: Value, version: i64) -> Value {
    item["version"] = json!(version);
    item["data"]["version"] = json!(version);
    item
}

impl Respond for Zotero {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
        let mut lib = self.lib();
        let trashed_too = query.get("includeTrashed").map(String::as_str) == Some("1");
        let user = lib.user;
        let shown = |item: &Value| {
            let mut item = item.clone();
            item["library"] = json!({"type": "user", "id": user, "name": "My Library"});
            item
        };
        let visible = |item: &&Value| trashed_too || item["data"].get("deleted").is_none();
        let body = if query.get("format").map(String::as_str) == Some("versions") {
            let mut listed: serde_json::Map<String, Value> = lib
                .items
                .iter()
                .filter(|(_, item)| visible(item))
                .map(|(key, item)| (key.clone(), item["version"].clone()))
                .collect();
            if std::mem::take(&mut lib.garble_listing) {
                listed.insert("NOT A KEY".into(), json!(1));
            }
            let edits = std::mem::take(&mut lib.after_listing);
            let version = lib.version;
            drop(lib);
            for edit in edits {
                self.put([edit]);
            }
            return ResponseTemplate::new(200)
                .insert_header("Last-Modified-Version", version.to_string())
                .set_body_json(Value::Object(listed));
        } else if let Some(keys) = query.get("itemKey") {
            let keys: Vec<&str> = keys.split(',').collect();
            lib.asked.push(keys.len());
            keys.iter()
                .filter_map(|k| lib.items.get(*k))
                .filter(visible)
                .map(shown)
                .collect::<Vec<_>>()
        } else {
            let limit: usize = query
                .get("limit")
                .and_then(|l| l.parse().ok())
                .unwrap_or(usize::MAX);
            lib.items
                .values()
                .filter(visible)
                .take(limit)
                .map(shown)
                .collect()
        };
        ResponseTemplate::new(200)
            .insert_header("Last-Modified-Version", lib.version.to_string())
            .set_body_json(body)
    }
}

fn item(key: &str, data: Value) -> Value {
    let mut data = data;
    data["key"] = json!(key);
    json!({"key": key, "version": 0, "data": data})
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
    engine.read_zotero(&options(server)).await.expect("read")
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
    assert_eq!(report.read, 6);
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

/// A later read fetches only what is newer than what was kept. Zotero's word replaces its own,
/// and a value the reader gave here stays; an annotation edited in Zotero is refreshed in place.
#[tokio::test]
async fn a_later_read_fetches_what_changed_and_refreshes_it_in_place() {
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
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
    assert_eq!(second.read, 2);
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
    assert_eq!((third.read, third.works.len()), (0, 0));
    assert!(third.complete);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 2);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
}

/// An annotation put in Zotero's trash loses its highlight; taken out again, it comes back as
/// one highlight. One whose highlight carries the reader's note keeps it, and is counted.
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

    zotero.trash("ANNOTAT1", true);
    zotero.trash("ANNOTAT2", true);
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

/// An annotation deleted for good (Zotero's trash emptied) loses its highlight once a listing
/// that came back whole no longer names it; a listing with an entry it cannot read takes
/// nothing as deleted.
#[tokio::test]
async fn an_annotation_zotero_no_longer_has_goes_only_after_a_whole_listing() {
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
    assert_eq!(garbled.removed, 0);
    assert_eq!(engine.list_highlights(paper).await.unwrap().len(), 1);

    let whole = read(&engine, &server).await;
    assert!(whole.complete);
    assert_eq!(whole.removed, 1);
    assert!(engine.list_highlights(paper).await.unwrap().is_empty());
    assert_eq!(read(&engine, &server).await.removed, 0);
}

/// A change larger than one read fetches is fetched over several reads, each going on from what
/// the last kept, never more than fifty keys a request; every annotation is placed once.
#[tokio::test]
async fn a_change_of_a_quarter_million_items_is_read_over_several_reads() {
    const ANNOTATIONS: usize = 2_000;
    const ITEMS: usize = 250_000;
    let (_tmp, engine) = engine().await;
    let (server, zotero) = Zotero::start().await;
    let mut items = vec![article(TITLE), attachment(PDF, ARTICLE)];
    // Keys in an order that puts annotations before and after their attachment and work.
    for i in 0..ANNOTATIONS {
        items.push(annotation(
            &format!("{}{i:06}", if i % 2 == 0 { "A0" } else { "Z0" }),
            "highlight",
            &format!("passage {i}"),
            "",
        ));
    }
    while items.len() < ITEMS {
        let n = items.len();
        items.push(item(
            &format!("N{n:07}"),
            json!({"itemType": "note", "parentItem": ARTICLE, "note": "<p>a note</p>"}),
        ));
    }
    zotero.put(items);

    let mut reads = Vec::new();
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
        "each item fetched once"
    );
    assert_eq!(reads[0].left, ITEMS - 100_000);
    assert_eq!(
        reads.iter().map(|r| r.highlights.inserted).sum::<usize>(),
        ANNOTATIONS
    );
    assert_eq!(reads.last().unwrap().annotations_waiting, 0);
    let paper = book_of(&reads[0], ARTICLE);
    assert_eq!(
        engine.list_highlights(paper).await.unwrap().len(),
        ANNOTATIONS
    );
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
    let largest = zotero.lib().asked.iter().copied().max();
    assert_eq!(largest, Some(50));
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 0);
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
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 2);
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
