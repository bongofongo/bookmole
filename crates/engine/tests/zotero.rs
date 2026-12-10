//! The reader's Zotero, read through its local API: a library read whole, then what changed;
//! each work placed on a book, its annotations kept as highlights. Zotero here is a local
//! scripted server; nothing leaves the machine.

mod common;

use bookmole::zotero::{ZoteroMatch, ZoteroOptions, ZoteroOutcome, ZoteroReport};
use bookmole::{Book, Engine, HighlightMark, HighlightOrigin, PosKind};
use common::engine;
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ARTICLE: &str = "ARTICLE2";
const PDF: &str = "PDFATTA3";
const BOOK: &str = "BOOKKEY4";
const TITLE: &str = "Provincial Life in Middlemarch";

fn item(key: &str, version: i64, data: Value) -> Value {
    let mut data = data;
    data["key"] = json!(key);
    data["version"] = json!(version);
    json!({"key": key, "version": version, "library": {"type": "user", "id": 0}, "data": data})
}

fn article(version: i64, title: &str) -> Value {
    item(
        ARTICLE,
        version,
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
        5,
        json!({"itemType": "attachment", "parentItem": parent, "linkMode": "imported_file",
               "contentType": "application/pdf", "filename": "paper.pdf"}),
    )
}

fn annotation(key: &str, version: i64, kind: &str, text: &str, comment: &str) -> Value {
    item(
        key,
        version,
        json!({
            "itemType": "annotation", "parentItem": PDF, "annotationType": kind,
            "annotationText": text, "annotationComment": comment, "annotationColor": "#ffd400",
            "annotationPageLabel": "46",
            "annotationPosition": "{\"pageIndex\":1,\"rects\":[[72,700,300,712]]}",
            "dateAdded": "2026-05-02T11:15:00Z"
        }),
    )
}

fn middlemarch() -> Value {
    item(
        BOOK,
        7,
        json!({
            "itemType": "book", "title": "Middlemarch",
            "creators": [{"creatorType": "author", "firstName": "George", "lastName": "Eliot"}],
            "ISBN": "978-0-14-143954-9", "publisher": "Penguin", "date": "1994"
        }),
    )
}

/// Answers the items changed since `since` at library version `version`, all in one page.
async fn serve(server: &MockServer, since: i64, version: i64, items: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path("/api/users/0/items"))
        .and(query_param("since", since.to_string()))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Last-Modified-Version", version.to_string())
                .insert_header("Total-Results", items.len().to_string())
                .set_body_json(items),
        )
        .mount(server)
        .await;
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

#[tokio::test]
async fn a_first_read_makes_each_work_a_book_and_its_annotations_highlights() {
    let (_tmp, engine) = engine().await;
    let server = MockServer::start().await;
    serve(
        &server,
        0,
        40,
        vec![
            article(10, TITLE),
            attachment(PDF, ARTICLE),
            annotation(
                "ANNOTAT1",
                11,
                "highlight",
                "Miss Brooke had that kind of beauty",
                "",
            ),
            annotation("ANNOTAT2", 12, "note", "", "see the prelude"),
            annotation("ANNOTAT3", 13, "image", "", ""),
            middlemarch(),
        ],
    )
    .await;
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

/// The second read asks only what changed. Zotero's word replaces its own, and a value the
/// reader gave here stays; an annotation edited in Zotero is refreshed in place.
#[tokio::test]
async fn a_later_read_asks_what_changed_and_refreshes_it_in_place() {
    let (_tmp, engine) = engine().await;
    let server = MockServer::start().await;
    serve(
        &server,
        0,
        40,
        vec![
            article(10, TITLE),
            attachment(PDF, ARTICLE),
            annotation("ANNOTAT1", 11, "highlight", "Miss Brooke", "first thought"),
        ],
    )
    .await;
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

    let mut renamed = article(41, "Provincial Life in Middlemarch, Revised");
    renamed["data"]["publisher"] = json!("Zotero's press");
    serve(
        &server,
        40,
        45,
        vec![
            renamed,
            annotation("ANNOTAT1", 44, "highlight", "Miss Brooke", "second thought"),
        ],
    )
    .await;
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

    serve(&server, 45, 45, Vec::new()).await;
    let third = read(&engine, &server).await;
    assert_eq!((third.read, third.works.len()), (0, 0));
    assert!(third.complete);
}

/// A work only near a book in the library makes nothing, and its annotations wait; when the
/// reader says which book it is, the book takes it and them.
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
    let server = MockServer::start().await;
    let mut work = middlemarch();
    work["data"]["ISBN"] = json!("");
    serve(
        &server,
        0,
        40,
        vec![
            work,
            attachment(PDF, BOOK),
            annotation(
                "ANNOTAT1",
                11,
                "highlight",
                "We are all of us born in moral stupidity",
                "",
            ),
        ],
    )
    .await;
    let first = read(&engine, &server).await;
    let ZoteroOutcome::Unmatched { candidates } = &first.works[0].outcome else {
        panic!("{:?}", first.works);
    };
    assert_eq!(candidates[0].book_id, near);
    assert_eq!(first.annotations_waiting, 1);
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 1);

    let linked = engine.link_zotero_work("bookkey4", near).await.unwrap();
    assert_eq!(
        linked.works[0].outcome,
        ZoteroOutcome::Matched {
            book_id: near,
            by: ZoteroMatch::Reader
        }
    );
    assert_eq!(linked.highlights.inserted, 1);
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

    serve(&server, 40, 40, Vec::new()).await;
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
        "an attachment is no work"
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
    let server = MockServer::start().await;
    let mut work = middlemarch();
    work["data"]["ISBN"] = json!("");
    serve(
        &server,
        0,
        40,
        vec![
            work,
            attachment(PDF, BOOK),
            annotation(
                "ANNOTAT1",
                11,
                "highlight",
                "We are all of us born in moral stupidity",
                "",
            ),
        ],
    )
    .await;
    let first = read(&engine, &server).await;
    assert!(matches!(
        first.works[0].outcome,
        ZoteroOutcome::Unmatched { .. }
    ));

    serve(&server, 40, 40, Vec::new()).await;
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
    let server = MockServer::start().await;
    serve(&server, 0, 40, vec![middlemarch()]).await;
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
    let server = MockServer::start().await;
    let mut work = middlemarch();
    work["data"]["ISBN"] = json!("");
    serve(&server, 0, 40, vec![work]).await;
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

/// A title no other in a test is near: three words of letters drawn from `i`.
fn unlike(i: u64) -> String {
    let mut x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
    let mut words = Vec::new();
    for _ in 0..3 {
        let mut w = String::new();
        for _ in 0..7 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            w.push(char::from(b'a' + (x % 26) as u8));
        }
        words.push(w);
    }
    words.join(" ")
}

/// A library read over several pages, and one that changed while it was read, which is asked
/// again from the same place.
#[tokio::test]
async fn pages_are_read_to_the_end_and_a_library_changed_meanwhile_is_read_again() {
    let (_tmp, engine) = engine().await;
    let server = MockServer::start().await;
    let works: Vec<Value> = (0..150)
        .map(|i| {
            item(
                &format!("W{i:07}"),
                i + 1,
                json!({"itemType": "journalArticle", "title": unlike(i as u64)}),
            )
        })
        .collect();
    for (start, version) in [(0, 200), (100, 201)] {
        Mock::given(method("GET"))
            .and(path("/api/users/0/items"))
            .and(query_param("since", "0"))
            .and(query_param("start", start.to_string()))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Last-Modified-Version", version.to_string())
                    .insert_header("Total-Results", "150")
                    .set_body_json(&works[start..(start + 100).min(150)]),
            )
            .mount(&server)
            .await;
    }
    let report = read(&engine, &server).await;
    assert_eq!(report.read, 150);
    assert_eq!(report.works.len(), 150);
    assert!(!report.complete, "the version moved between pages");
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 150);

    let again = read(&engine, &server).await;
    assert_eq!(again.read, 150, "asked again from the start");
    assert_eq!(engine.count_books(&Default::default()).await.unwrap(), 150);
    assert!(again.works.iter().all(|w| matches!(
        w.outcome,
        ZoteroOutcome::Matched {
            by: ZoteroMatch::Identifier,
            ..
        }
    )));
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
    let server = MockServer::start().await;
    serve(&server, 0, 40, vec![article(10, TITLE)]).await;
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
