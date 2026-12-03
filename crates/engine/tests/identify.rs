//! A file added to the library says what it is: the identifiers it names are asked of their
//! owners, and a record is taken as the item's only when its title is one the file states.
//! Providers here are scripted; nothing leaves the machine.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bookmole::pdf::{SyntheticPdf, SyntheticText};
use bookmole::providers::{ItemRecord, MetadataProvider, ProviderBook, ProviderId, SearchRequest};
use bookmole::{Book, Engine, EngineError, FileImportOptions, FileMatch, Source};
use common::engine;

/// A provider that answers from a script, or fails while `down` is set.
struct Owner {
    id: ProviderId,
    records: HashMap<String, ItemRecord>,
    down: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
}

impl Owner {
    fn answer(&self, key: &str) -> bookmole::Result<Option<ItemRecord>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err(EngineError::Provider {
                provider: self.id,
                message: "error sending request: connection refused".into(),
            });
        }
        Ok(self.records.get(key).cloned())
    }
}

#[async_trait::async_trait]
impl MetadataProvider for Owner {
    fn id(&self) -> ProviderId {
        self.id
    }
    async fn search(&self, _: &SearchRequest) -> bookmole::Result<Vec<ProviderBook>> {
        panic!("a provider of identifiers was searched")
    }
    async fn by_isbn(&self, _: &str) -> bookmole::Result<Option<ProviderBook>> {
        panic!("a provider of identifiers was asked an ISBN")
    }
    async fn by_doi(&self, doi: &str) -> bookmole::Result<Option<ItemRecord>> {
        self.answer(doi)
    }
    async fn by_arxiv(&self, id: &str) -> bookmole::Result<Option<ItemRecord>> {
        self.answer(id)
    }
}

/// Crossref and arXiv, scripted, with a switch that takes both down and a count of what was
/// asked.
struct Owners {
    down: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
}

fn install(engine: &Engine, records: Vec<ItemRecord>) -> Owners {
    let down = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(AtomicUsize::new(0));
    let mut by: HashMap<ProviderId, HashMap<String, ItemRecord>> = HashMap::new();
    for r in records {
        let (_, value) = r.key.split_once(':').unwrap();
        by.entry(r.provider)
            .or_default()
            .insert(value.to_string(), r.clone());
    }
    let providers: Vec<Box<dyn MetadataProvider>> = [ProviderId::Crossref, ProviderId::Arxiv]
        .into_iter()
        .map(|id| {
            Box::new(Owner {
                id,
                records: by.remove(&id).unwrap_or_default(),
                down: down.clone(),
                asked: asked.clone(),
            }) as Box<dyn MetadataProvider>
        })
        .collect();
    engine.replace_providers(providers);
    Owners { down, asked }
}

fn crossref(doi: &str, title: &str) -> ItemRecord {
    ItemRecord::of(
        ProviderId::Crossref,
        format!("doi:{doi}"),
        Book {
            title: Some(title.into()),
            authors: vec!["Dorothea Brooke".into()],
            publisher: Some("Example Press".into()),
            publish_year: Some(1871),
            kind: Some("paper".into()),
            ..Default::default()
        },
        vec![
            (
                "container-title".into(),
                "Journal of Provincial Studies".into(),
            ),
            ("volume".into(), "12".into()),
        ],
        vec![("doi".into(), doi.into())],
    )
}

fn arxiv(id: &str, title: &str, doi: Option<&str>) -> ItemRecord {
    let mut ids = vec![("arxiv".to_string(), id.to_string())];
    ids.extend(doi.map(|d| ("doi".to_string(), d.to_string())));
    ItemRecord::of(
        ProviderId::Arxiv,
        format!("arxiv:{id}"),
        Book {
            title: Some(title.into()),
            authors: vec!["Tertius Lydgate".into()],
            publish_year: Some(2024),
            first_published: Some(2024),
            kind: Some("paper".into()),
            ..Default::default()
        },
        vec![("type".into(), "preprint".into())],
        ids,
    )
}

const TITLE: &str = "Provincial Life in Middlemarch";

/// A paper whose `/Info` names `doi` and `title`, and whose first page says nothing more.
fn paper(dir: &Path, name: &str, doi: &str, title: Option<&str>) -> PathBuf {
    let mut info = vec![("doi".to_string(), doi.as_bytes().to_vec())];
    if let Some(t) = title {
        info.push(("Title".into(), t.as_bytes().to_vec()));
    }
    let bytes = SyntheticPdf {
        pages: 4,
        info,
        text: vec![vec![SyntheticText::at(72.0, 700.0, 10.0, name)]],
        ..Default::default()
    }
    .build();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

async fn import(engine: &Engine, path: &Path) -> i64 {
    let r = engine
        .import_file(path, FileImportOptions::default())
        .await
        .expect("import");
    r.book_id.expect("a book")
}

async fn ids(engine: &Engine, book: i64) -> Vec<(String, String, String)> {
    engine
        .item_identifiers(book)
        .await
        .unwrap()
        .into_iter()
        .map(|i| (i.scheme, i.value, i.source))
        .collect()
}

async fn live_books(engine: &Engine) -> i64 {
    engine
        .count_books(&bookmole::BookFilter::default())
        .await
        .unwrap()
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
async fn a_record_whose_title_the_file_states_becomes_the_item() {
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/own.1", TITLE)]);
    let path = paper(tmp.path(), "a.pdf", "10.5555/own.1", Some(TITLE));
    let book_id = import(&engine, &path).await;

    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some(TITLE));
    assert_eq!(book.kind.as_deref(), Some("paper"));
    assert_eq!(book.authors, ["Dorothea Brooke"]);
    assert_eq!(
        claim_of(&engine, book_id, "title").await.as_deref(),
        Some("crossref")
    );
    assert_eq!(
        claim_of(&engine, book_id, "kind").await.as_deref(),
        Some("crossref")
    );
    assert_eq!(
        ids(&engine, book_id).await,
        [("doi".into(), "10.5555/own.1".into(), "crossref".into())]
    );
    let fields: Vec<(String, String, String)> = engine
        .item_fields(book_id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.field, f.value, f.source))
        .collect();
    assert_eq!(
        fields,
        [
            (
                "container-title".into(),
                "Journal of Provincial Studies".into(),
                "crossref".into()
            ),
            ("volume".into(), "12".into(), "crossref".into()),
        ]
    );
    assert!(engine.item_suggestions(book_id).await.unwrap().is_empty());
    let copies = engine.copies_for_book(book_id).await.unwrap();
    assert_eq!(copies.len(), 1, "the file is the item's copy");
}

/// A record whose title the file does not state is offered, never applied; its DOI waits with
/// it, so an item holding that DOI is not made one with this one.
#[tokio::test]
async fn a_record_the_file_does_not_bear_out_is_a_suggestion_and_joins_nothing() {
    let (tmp, engine) = engine().await;
    install(
        &engine,
        vec![crossref(
            "10.5555/cited.1",
            "Bulstrode's Bank and Its Failure",
        )],
    );
    let cited = common::seed_book(&engine, "Bulstrode's Bank and Its Failure").await;
    engine
        .link_item_identifier(cited, "doi", "10.5555/cited.1")
        .await
        .unwrap();
    let theirs = paper(tmp.path(), "b.pdf", "10.5555/cited.1", Some(TITLE));
    let r = engine.identify_file(&theirs).await.unwrap();
    assert_eq!(r.matched.map(|m| m.1), Some(FileMatch::Identifier));

    // The same DOI on a file whose identity a book does not hold yet.
    let (tmp2, engine) = common::engine().await;
    install(
        &engine,
        vec![crossref(
            "10.5555/cited.1",
            "Bulstrode's Bank and Its Failure",
        )],
    );
    let path = paper(tmp2.path(), "c.pdf", "10.5555/cited.1", Some(TITLE));
    let book_id = import(&engine, &path).await;
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(
        book.title.as_deref(),
        Some(TITLE),
        "made from what the file says"
    );
    assert_eq!(book.kind, None);
    assert!(
        ids(&engine, book_id).await.is_empty(),
        "the DOI is not linked"
    );
    let offered = engine.item_suggestions(book_id).await.unwrap();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].provider, "crossref");
    assert_eq!(offered[0].key, "doi:10.5555/cited.1");

    let other = common::seed_book(&engine, "Bulstrode's Bank and Its Failure").await;
    engine
        .link_item_identifier(other, "doi", "10.5555/cited.1")
        .await
        .unwrap();
    assert!(
        engine.get_book(book_id).await.unwrap().is_some(),
        "not joined"
    );
    assert_eq!(live_books(&engine).await, 2);
    drop(tmp);
}

#[tokio::test]
async fn a_file_with_an_identifier_and_no_title_is_not_taken_on_its_word() {
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/own.2", TITLE)]);
    let path = paper(tmp.path(), "untitled.pdf", "10.5555/own.2", None);
    let book_id = import(&engine, &path).await;
    assert_eq!(engine.item_suggestions(book_id).await.unwrap().len(), 1);
    assert!(ids(&engine, book_id).await.is_empty());
}

#[tokio::test]
async fn offline_the_file_is_added_and_a_later_call_identifies_it() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, vec![crossref("10.5555/own.3", TITLE)]);
    owners.down.store(true, Ordering::SeqCst);
    let path = paper(tmp.path(), "d.pdf", "10.5555/own.3", Some(TITLE));
    let book_id = import(&engine, &path).await;
    assert_eq!(engine.get_book(book_id).await.unwrap().unwrap().kind, None);
    assert!(ids(&engine, book_id).await.is_empty());
    let waiting = engine.storage().item_candidates(book_id).await.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        (waiting[0].scheme.as_str(), waiting[0].found_in.as_str()),
        ("doi", "info")
    );

    let report = engine.identify_pending().await.unwrap();
    assert!(report.identified.is_empty());
    assert_eq!(report.warnings.len(), 1, "still down");
    assert_eq!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .len(),
        1
    );

    owners.down.store(false, Ordering::SeqCst);
    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.identified, [book_id]);
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.kind.as_deref(), Some("paper"));
    assert_eq!(
        claim_of(&engine, book_id, "kind").await.as_deref(),
        Some("crossref")
    );
    assert_eq!(ids(&engine, book_id).await.len(), 1);
    assert!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .is_empty()
    );

    let asked = owners.asked.load(Ordering::SeqCst);
    engine.identify_pending().await.unwrap();
    assert_eq!(
        owners.asked.load(Ordering::SeqCst),
        asked,
        "nothing left to ask"
    );
}

#[tokio::test]
async fn a_file_naming_an_identifier_a_book_holds_is_that_book_s() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, vec![crossref("10.5555/own.4", TITLE)]);
    let held = common::seed_book(&engine, "Something else entirely").await;
    engine
        .link_item_identifier(held, "doi", "10.5555/own.4")
        .await
        .unwrap();
    let path = paper(tmp.path(), "e.pdf", "10.5555/own.4", Some(TITLE));
    let r = engine
        .import_file(&path, FileImportOptions::default())
        .await
        .unwrap();
    assert_eq!(r.book_id, Some(held));
    assert_eq!(r.matched_by, Some(FileMatch::Identifier));
    assert!(!r.created_book);
    assert_eq!(live_books(&engine).await, 1);
    assert_eq!(
        owners.asked.load(Ordering::SeqCst),
        0,
        "a match asks nothing"
    );
}

#[tokio::test]
async fn the_same_doi_added_twice_is_one_item() {
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/own.5", TITLE)]);
    let first = import(
        &engine,
        &paper(tmp.path(), "f.pdf", "10.5555/own.5", Some(TITLE)),
    )
    .await;
    // Different bytes, same work.
    let second = import(
        &engine,
        &paper(tmp.path(), "g.pdf", "doi:10.5555/OWN.5", Some(TITLE)),
    )
    .await;
    assert_eq!(first, second);
    assert_eq!(live_books(&engine).await, 1);

    let found = engine
        .lookup_identifier("https://doi.org/10.5555/own.5")
        .await
        .unwrap();
    assert_eq!(found.results.len(), 1);
    assert_eq!(found.results[0].shelf_id, Some(first));
    let saved = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap();
    assert_eq!(saved.id, Some(first));
    assert_eq!(live_books(&engine).await, 1);
}

#[tokio::test]
async fn a_looked_up_record_saved_twice_is_one_item_with_a_copy() {
    let (_tmp, engine) = engine().await;
    install(
        &engine,
        vec![arxiv("2401.00001", TITLE, Some("10.5555/published.1"))],
    );
    let found = engine
        .lookup_identifier("arXiv:2401.00001v2")
        .await
        .unwrap();
    assert_eq!(found.results.len(), 1);
    assert_eq!(found.results[0].shelf_id, None);
    let saved = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap();
    let id = saved.id.unwrap();
    assert_eq!(saved.kind.as_deref(), Some("paper"));
    assert_eq!(
        ids(&engine, id).await,
        [
            ("arxiv".into(), "2401.00001".into(), "arxiv".into()),
            ("doi".into(), "10.5555/published.1".into(), "arxiv".into()),
        ],
        "an e-print and its published DOI are one item"
    );
    assert_eq!(engine.copies_for_book(id).await.unwrap().len(), 1);
    let again = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap();
    assert_eq!(again.id, Some(id));
    assert_eq!(engine.copies_for_book(id).await.unwrap().len(), 1);

    let by_doi = engine
        .lookup_identifier("10.48550/arXiv.2401.00001")
        .await
        .unwrap();
    assert_eq!(
        by_doi.results[0].shelf_id,
        Some(id),
        "arXiv's DOI is asked of arXiv"
    );
    let unknown = engine
        .lookup_identifier("10.5555/nobody.knows")
        .await
        .unwrap();
    assert!(unknown.results.is_empty() && unknown.warnings.is_empty());
    assert!(matches!(
        engine.lookup_identifier("Middlemarch").await,
        Err(EngineError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn accepting_a_suggestion_applies_it_and_keeps_what_the_reader_set() {
    let (tmp, engine) = engine().await;
    install(
        &engine,
        vec![crossref("10.5555/own.6", "A Study of Provincial Life")],
    );
    let path = paper(tmp.path(), "h.pdf", "10.5555/own.6", Some(TITLE));
    let book_id = import(&engine, &path).await;
    engine
        .set_book_fields(
            book_id,
            &Book {
                title: Some("My Middlemarch".into()),
                kind: Some("essay".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let offered = engine.item_suggestions(book_id).await.unwrap();
    assert_eq!(offered.len(), 1);
    let holder = engine.accept_item_suggestion(offered[0].id).await.unwrap();
    assert_eq!(holder, book_id);
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some("My Middlemarch"));
    assert_eq!(book.kind.as_deref(), Some("essay"));
    assert_eq!(book.publisher.as_deref(), Some("Example Press"));
    assert_eq!(
        claim_of(&engine, book_id, "title").await.as_deref(),
        Some("user")
    );
    assert_eq!(
        claim_of(&engine, book_id, "publisher").await.as_deref(),
        Some("crossref")
    );
    assert_eq!(
        ids(&engine, book_id).await.len(),
        1,
        "its DOI is linked now"
    );
    assert!(engine.item_suggestions(book_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_dismissed_suggestion_stays_dismissed() {
    let (tmp, engine) = engine().await;
    install(
        &engine,
        vec![crossref("10.5555/own.7", "A Study of Provincial Life")],
    );
    let path = paper(tmp.path(), "i.pdf", "10.5555/own.7", Some(TITLE));
    let book_id = import(&engine, &path).await;
    let offered = engine.item_suggestions(book_id).await.unwrap();
    assert!(engine.dismiss_item_suggestion(offered[0].id).await.unwrap());
    assert!(engine.item_suggestions(book_id).await.unwrap().is_empty());
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.publisher, None, "nothing of it was applied");
    // The same offer made again stays dismissed.
    engine
        .storage()
        .suggest_for_item(book_id, "crossref", "doi:10.5555/own.7", &offered[0].record)
        .await
        .unwrap();
    assert!(engine.item_suggestions(book_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_file_with_no_identifier_asks_nothing_and_has_no_kind() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, Vec::new());
    let p = tmp.path().join("plain.pdf");
    std::fs::write(&p, bookmole::pdf::synthetic_pdf(5, Some(TITLE.as_bytes()))).unwrap();
    let book_id = import(&engine, &p).await;
    assert_eq!(owners.asked.load(Ordering::SeqCst), 0);
    assert_eq!(engine.get_book(book_id).await.unwrap().unwrap().kind, None);
}

#[tokio::test]
async fn an_identifier_no_provider_knows_is_an_answer_and_the_file_s_own_is_kept() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, Vec::new());
    let path = paper(tmp.path(), "j.pdf", "10.5555/own.8", Some(TITLE));
    let book_id = import(&engine, &path).await;
    assert_eq!(
        ids(&engine, book_id).await,
        [("doi".into(), "10.5555/own.8".into(), "pdf".into())],
        "declared in the file's own metadata"
    );
    assert!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .is_empty()
    );
    let asked = owners.asked.load(Ordering::SeqCst);
    engine.identify_pending().await.unwrap();
    assert_eq!(
        owners.asked.load(Ordering::SeqCst),
        asked,
        "not asked again"
    );
}

#[tokio::test]
async fn an_epub_book_gets_its_kind_and_keeps_the_one_the_reader_gave() {
    let (tmp, engine) = engine().await;
    install(&engine, Vec::new());
    let a = tmp.path().join("a.epub");
    common::write_isbnless_epub(&a, "Middlemarch");
    let book_id = import(&engine, &a).await;
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.kind.as_deref(), Some("book"));
    assert_eq!(
        claim_of(&engine, book_id, "kind").await.as_deref(),
        Some("epub")
    );

    // A book from before, with its EPUB here and no kind, gets one; the reader's stays.
    let old = common::seed_book(&engine, "Daniel Deronda").await;
    let mine = common::seed_book(&engine, "Romola").await;
    engine
        .set_book_fields(
            mine,
            &Book {
                kind: Some("essay".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for (book, name) in [(old, "dd.epub"), (mine, "romola.epub")] {
        let p = tmp.path().join(name);
        common::write_isbnless_epub(&p, name);
        engine.add_file_to_book(book, &p).await.unwrap();
    }
    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.kinds, 1);
    assert_eq!(
        engine.get_book(old).await.unwrap().unwrap().kind.as_deref(),
        Some("book")
    );
    assert_eq!(
        engine
            .get_book(mine)
            .await
            .unwrap()
            .unwrap()
            .kind
            .as_deref(),
        Some("essay")
    );
    assert_eq!(engine.identify_pending().await.unwrap().kinds, 0);
    let _ = Source::Epub;
}

/// An annotated e-print: arXiv's stamp names it, its `/Info` states its title, and its reader's
/// marks are read as they are for any PDF.
#[tokio::test]
async fn an_annotated_e_print_is_identified_and_its_marks_read() {
    use bookmole::preview::{SyntheticPage, synthetic_annotated_pdf_with};
    let (tmp, engine) = engine().await;
    install(
        &engine,
        vec![arxiv("2401.00001", TITLE, Some("10.5555/published.2"))],
    );
    let line = "Dorothea found the town provincial and kind";
    let bytes = synthetic_annotated_pdf_with(
        &[SyntheticPage {
            lines: vec![
                (72.0, 700.0, 1, line.to_string()),
                (
                    20.0,
                    400.0,
                    2,
                    "arXiv:2401.00001v1  [cs.CL]  1 Jan 2024".to_string(),
                ),
            ],
            annots: vec![
                "/Subtype /Highlight /Rect [72 697 144 712] \
                 /QuadPoints [72 712 144 712 72 697 144 697] /NM (nm-1)"
                    .to_string(),
            ],
        }],
        &[("Title", TITLE)],
        None,
    );
    let path = tmp.path().join("eprint.pdf");
    std::fs::write(&path, bytes).unwrap();
    let book_id = import(&engine, &path).await;
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.kind.as_deref(), Some("paper"));
    assert_eq!(book.authors, ["Tertius Lydgate"]);
    assert_eq!(ids(&engine, book_id).await.len(), 2);
    let marks = engine
        .storage()
        .imported_highlights(book_id, bookmole::HighlightOrigin::Preview)
        .await
        .unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].text, "Dorothea f");
}
