//! A file added to the library says what it is: the identifiers it names are asked of their
//! owners, and a record is taken as the item's only when its title is one the file states.
//! Providers here are scripted; nothing leaves the machine.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bookmole::pdf::{SyntheticPdf, SyntheticText};
use bookmole::providers::{
    ItemRecord, Manners, MetadataProvider, ProviderBook, ProviderId, SearchRequest,
};
use bookmole::storage::{FIRST_RETRY_WAIT, LONGEST_RETRY_WAIT};
use bookmole::{
    Book, CopyForm, Engine, EngineError, FileImportOptions, FileMatch, LearnedFrom, NewCopy,
    RecordSaved, Source, Tenure,
};
use common::engine;

/// A provider that answers from a script, or fails while `down` is set.
struct Owner {
    id: ProviderId,
    records: HashMap<String, ItemRecord>,
    down: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
    manners: Option<Arc<Manners>>,
}

impl Owner {
    async fn answer(&self, key: &str) -> bookmole::Result<Option<ItemRecord>> {
        if let Some(m) = &self.manners {
            m.turn(self.id).await?;
        }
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
        self.answer(doi).await
    }
    async fn by_arxiv(&self, id: &str) -> bookmole::Result<Option<ItemRecord>> {
        self.answer(id).await
    }
    fn manners(&self) -> Option<&Manners> {
        self.manners.as_deref()
    }
}

/// A book provider that knows no ISBN, or fails while `down` is set.
struct Shelf {
    id: ProviderId,
    down: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
    manners: Arc<Manners>,
}

#[async_trait::async_trait]
impl MetadataProvider for Shelf {
    fn id(&self) -> ProviderId {
        self.id
    }
    async fn search(&self, _: &SearchRequest) -> bookmole::Result<Vec<ProviderBook>> {
        panic!("a book provider was searched")
    }
    async fn by_isbn(&self, _: &str) -> bookmole::Result<Option<ProviderBook>> {
        self.manners.turn(self.id).await?;
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err(EngineError::Provider {
                provider: self.id,
                message: "error sending request: connection refused".into(),
            });
        }
        Ok(None)
    }
    fn manners(&self) -> Option<&Manners> {
        Some(&self.manners)
    }
}

/// A PDF long enough to be a book whose first page labels an ISBN.
fn book_with_isbn(dir: &Path, name: &str) -> PathBuf {
    let bytes = SyntheticPdf {
        pages: 60,
        text: vec![vec![SyntheticText::at(
            72.0,
            700.0,
            10.0,
            "ISBN 978-1-900000-17-8",
        )]],
        ..Default::default()
    }
    .build();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// Crossref and arXiv, scripted, with a switch that takes both down and a count of what was
/// asked.
struct Owners {
    down: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
}

fn install(engine: &Engine, records: Vec<ItemRecord>) -> Owners {
    install_with(engine, records, None)
}

/// [`install`] with the providers keeping `manners`, as the real ones keep their rates.
fn install_with(
    engine: &Engine,
    records: Vec<ItemRecord>,
    manners: Option<Arc<Manners>>,
) -> Owners {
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
                manners: manners.clone(),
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

/// An arXiv record whose authors name the DOI it was published under, as arXiv's `arxiv:doi`.
fn arxiv(id: &str, title: &str, doi: Option<&str>) -> ItemRecord {
    let ids = vec![("arxiv".to_string(), id.to_string())];
    let related: Vec<(String, String)> = doi
        .map(|d| ("doi".to_string(), d.to_string()))
        .into_iter()
        .collect();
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
        vec![("type".into(), "article".into())],
        ids,
    )
    .with_related(related)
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

/// As if the first wait after a provider failed on an identifier were over.
async fn an_hour_passes(engine: &Engine) {
    engine
        .storage()
        .age_item_candidates(FIRST_RETRY_WAIT)
        .await
        .unwrap();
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
    let report = engine
        .import_file(&path, FileImportOptions::default())
        .await
        .unwrap();
    let book_id = report.book_id.unwrap();
    let by = report.identified_by.expect("the record was taken");
    assert_eq!(
        (by.scheme, by.value.as_str(), by.found_in),
        ("doi", "10.5555/own.1", bookmole::FoundIn::Info)
    );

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
    assert_eq!(
        r.matched, None,
        "a book holding the DOI under another title is not the file's"
    );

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
    let report = engine
        .import_file(&path, FileImportOptions::default())
        .await
        .unwrap();
    assert!(report.identified_by.is_none(), "nothing was taken");
    let book_id = report.book_id.unwrap();
    assert_eq!(
        engine.pending_identifiers(book_id).await.unwrap().len(),
        1,
        "the DOI waits"
    );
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
    let report = engine.identify_pending().await.unwrap();
    assert!(
        report.warnings.is_empty(),
        "not asked again within the hour"
    );

    owners.down.store(false, Ordering::SeqCst);
    an_hour_passes(&engine).await;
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

/// A paper whose first page labels `doi` and whose `/Info` states `title`, if any: the DOI is
/// read from its text, not declared.
fn cited_on_first_page(dir: &Path, name: &str, doi: &str, title: Option<&str>) -> PathBuf {
    let bytes = SyntheticPdf {
        pages: 4,
        info: title
            .map(|t| vec![("Title".to_string(), t.as_bytes().to_vec())])
            .unwrap_or_default(),
        text: vec![vec![SyntheticText::at(
            72.0,
            700.0,
            10.0,
            &format!("doi:{doi}"),
        )]],
        ..Default::default()
    }
    .build();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// A file naming an identifier a book holds is that book's where the file's title agrees with
/// the book's, asking nothing; a file stating no title is only where it declares the identifier
/// and the reader or a provider's record gave the book it.
#[tokio::test]
async fn a_file_naming_an_identifier_a_book_holds_is_that_book_s_when_its_title_agrees() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, Vec::new());
    let held = common::seed_book(&engine, TITLE).await;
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

    let untitled = paper(tmp.path(), "e2.pdf", "10.5555/own.4", None);
    let r = engine.identify_file(&untitled).await.unwrap();
    assert_eq!(
        r.matched,
        Some((held, FileMatch::Identifier)),
        "declared in its metadata, and the reader linked it"
    );
    assert_eq!(live_books(&engine).await, 1);
    assert_eq!(
        owners.asked.load(Ordering::SeqCst),
        0,
        "a match asks nothing"
    );

    let read = cited_on_first_page(tmp.path(), "e3.pdf", "10.5555/own.4", None);
    let r = engine.identify_file(&read).await.unwrap();
    assert_eq!(
        r.matched, None,
        "read off a first page, with no title to bear it out"
    );
}

/// A book holding the identifier under a title the file does not state is another work: the
/// file is its own item, and the two are listed as possible duplicates.
#[tokio::test]
async fn a_file_whose_title_is_not_the_holding_book_s_is_its_own_item() {
    let (tmp, engine) = engine().await;
    install(&engine, Vec::new());
    let held = common::seed_book(&engine, "Bulstrode's Bank and Its Failure").await;
    engine
        .link_item_identifier(held, "doi", "10.5555/own.41")
        .await
        .unwrap();
    let path = paper(tmp.path(), "e4.pdf", "10.5555/own.41", Some(TITLE));
    let r = engine
        .import_file(&path, FileImportOptions::default())
        .await
        .unwrap();
    let mine = r.book_id.unwrap();
    assert_ne!(mine, held);
    assert!(r.created_book);
    assert_eq!(live_books(&engine).await, 2);
    assert!(engine.copies_for_book(held).await.unwrap().is_empty());
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(|g| g.book_ids == [held, mine]
            && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)),
        "{listed:?}"
    );
}

/// A reply names the DOI of the work it answers on its first page; the book holding that DOI
/// is not the reply's.
#[tokio::test]
async fn a_doi_cited_on_a_first_page_under_another_title_files_nothing_under_it() {
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/parent.1", TITLE)]);
    let parent = common::seed_book(&engine, TITLE).await;
    engine
        .link_item_identifier(parent, "doi", "10.5555/parent.1")
        .await
        .unwrap();
    let reply = cited_on_first_page(
        tmp.path(),
        "reply.pdf",
        "10.5555/parent.1",
        Some("Bulstrode's Bank and Its Failure"),
    );
    let mine = import(&engine, &reply).await;
    assert_ne!(mine, parent);
    assert_eq!(live_books(&engine).await, 2);
    assert!(engine.copies_for_book(parent).await.unwrap().is_empty());
    assert!(
        ids(&engine, mine).await.is_empty(),
        "a cited DOI is not linked"
    );
    assert_eq!(
        engine
            .get_book(mine)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Bulstrode's Bank and Its Failure")
    );
}

/// Two papers made from one template declare its placeholder DOI, which no provider knows. Each
/// keeps it as the file's word, and they stay two.
#[tokio::test]
async fn two_files_declaring_one_unknown_doi_under_different_titles_stay_two() {
    let (tmp, engine) = engine().await;
    install(&engine, Vec::new());
    let a = import(
        &engine,
        &paper(tmp.path(), "t1.pdf", "10.5555/nnnnnnn.nnnnnnn", Some(TITLE)),
    )
    .await;
    let b = import(
        &engine,
        &paper(
            tmp.path(),
            "t2.pdf",
            "10.5555/nnnnnnn.nnnnnnn",
            Some("Bulstrode's Bank and Its Failure"),
        ),
    )
    .await;
    assert_ne!(a, b);
    assert_eq!(live_books(&engine).await, 2);
    for book in [a, b] {
        assert_eq!(
            ids(&engine, book).await,
            [("doi".into(), "10.5555/nnnnnnn.nnnnnnn".into(), "pdf".into())]
        );
    }
    engine.identify_pending().await.unwrap();
    assert_eq!(live_books(&engine).await, 2);
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(
            |g| g.book_ids == [a, b] && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)
        ),
        "{listed:?}"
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
            (
                "doi".into(),
                "10.5555/published.1".into(),
                "arxiv-relation".into()
            ),
        ],
        "the DOI its authors name is kept, as theirs"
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
    assert_eq!(book.shown_kind(), Some("essay"));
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

    // A book from before, with its EPUB here and no kind, gets one; the reader's is shown over
    // the file's.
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
    assert_eq!(report.kinds, 2);
    assert_eq!(
        engine.get_book(old).await.unwrap().unwrap().kind.as_deref(),
        Some("book")
    );
    let mine = engine.get_book(mine).await.unwrap().unwrap();
    assert_eq!(
        (mine.shown_kind(), mine.kind.as_deref()),
        (Some("essay"), Some("book"))
    );
    assert_eq!(engine.identify_pending().await.unwrap().kinds, 0);
    let _ = Source::Epub;
}

/// The kind the reader clears from a book with an EPUB stays cleared, and is not counted as
/// one filled, when pending items are asked about and when the file is added again; the reader
/// may say one again.
#[tokio::test]
async fn an_epub_book_s_kind_the_reader_cleared_stays_cleared() {
    let (tmp, engine) = engine().await;
    install(&engine, Vec::new());
    let path = tmp.path().join("middlemarch.epub");
    common::write_isbnless_epub(&path, "Middlemarch");
    let book_id = import(&engine, &path).await;
    let kind = async || {
        engine
            .get_book(book_id)
            .await
            .unwrap()
            .unwrap()
            .shown_kind()
            .map(str::to_string)
    };
    assert_eq!(kind().await.as_deref(), Some("book"));

    assert_eq!(
        engine.clear_item_kind(book_id).await.unwrap().shown_kind(),
        None
    );
    assert_eq!(engine.identify_pending().await.unwrap().kinds, 0);
    assert_eq!(kind().await, None);
    assert_eq!(import(&engine, &path).await, book_id);
    assert_eq!(kind().await, None);
    assert_eq!(engine.identify_pending().await.unwrap().kinds, 0);
    assert_eq!(
        claim_of(&engine, book_id, "kind").await.as_deref(),
        Some("user")
    );

    engine.set_item_kind(book_id, "essay").await.unwrap();
    assert_eq!(kind().await.as_deref(), Some("essay"));
    engine.reset_item_kind(book_id).await.unwrap();
    assert_eq!(kind().await.as_deref(), Some("book"));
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

/// A record carrying a detail too long to keep, an identifier that is none and a kind too long
/// to be one is written without them; the file is added.
#[tokio::test]
async fn what_the_library_cannot_hold_of_a_record_is_left_out_and_the_rest_kept() {
    let (tmp, engine) = engine().await;
    let mut r = crossref("10.5555/own.20", TITLE);
    r.fields.push(("note".into(), "x".repeat(64 * 1024)));
    r.fields.push((
        "a-name-far-longer-than-any-csl-variable-is-allowed-to-be-at-all-ever".into(),
        "1".into(),
    ));
    r.identifiers.push(("doi".into(), "not a doi".into()));
    r.book.kind = Some("k".repeat(200));
    install(&engine, vec![r]);
    let book_id = import(
        &engine,
        &paper(tmp.path(), "big.pdf", "10.5555/own.20", Some(TITLE)),
    )
    .await;
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.publisher.as_deref(), Some("Example Press"));
    assert_eq!(book.kind, None, "a kind no kind can be is left out");
    let fields: Vec<String> = engine
        .item_fields(book_id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.field)
        .collect();
    assert_eq!(fields, ["container-title", "volume"]);
    assert_eq!(ids(&engine, book_id).await.len(), 1);
}

/// A record that cannot be written at all does not keep the file out: the item is made from
/// the file, and its identifier waits to be asked about again.
#[tokio::test]
async fn a_record_that_cannot_be_written_leaves_the_file_added_and_the_identifier_waiting() {
    let (tmp, engine) = engine().await;
    let mut r = crossref("10.5555/own.21", TITLE);
    r.claims.push(bookmole::FieldClaim {
        field: "no such column".into(),
        provider: ProviderId::Crossref,
    });
    install(&engine, vec![r]);
    let book_id = import(
        &engine,
        &paper(tmp.path(), "broken.pdf", "10.5555/own.21", Some(TITLE)),
    )
    .await;
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some(TITLE));
    assert_eq!(book.publisher, None, "nothing of the record");
    assert!(ids(&engine, book_id).await.is_empty());
    assert!(engine.item_suggestions(book_id).await.unwrap().is_empty());
    assert_eq!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .len(),
        1
    );

    let report = engine.identify_pending().await.unwrap();
    assert!(report.identified.is_empty());
    assert_eq!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .len(),
        1,
        "kept until its record is written"
    );
}

/// A preprint's record names the DOI it was published under; the published record is the same
/// work by title, so the two are one item with both identifiers.
#[tokio::test]
async fn a_preprint_and_its_published_record_with_one_title_are_one_item() {
    let (_tmp, engine) = engine().await;
    install(
        &engine,
        vec![
            arxiv("2401.00031", TITLE, Some("10.5555/published.31")),
            crossref("10.5555/published.31", TITLE),
        ],
    );
    for text in ["arXiv:2401.00031", "10.5555/published.31"] {
        let found = engine.lookup_identifier(text).await.unwrap();
        engine
            .save_item_record(&found.results[0].record)
            .await
            .unwrap();
    }
    assert_eq!(live_books(&engine).await, 1);
    let held = engine
        .storage()
        .books_for_identifier("arxiv", "2401.00031")
        .await
        .unwrap();
    let held: Vec<(String, String)> = ids(&engine, held[0])
        .await
        .into_iter()
        .map(|(scheme, _, source)| (scheme, source))
        .collect();
    assert_eq!(
        held,
        [
            ("arxiv".to_string(), "arxiv".to_string()),
            ("doi".into(), "crossref".into())
        ],
        "the DOI is the published record's own now, no longer only a relation's"
    );
}

/// A relation naming another item's DOI joins nothing when the titles differ: the two stay
/// apart and are listed. The reader linking it by hand does not join them either: under two
/// titles, merging is the reader's to do.
#[tokio::test]
async fn a_relation_naming_an_unrelated_item_joins_nothing_across_titles_even_linked_by_hand() {
    let (_tmp, engine) = engine().await;
    let other = common::seed_book(&engine, "Bulstrode's Bank and Its Failure").await;
    engine
        .link_item_identifier(other, "doi", "10.5555/elsewhere.1")
        .await
        .unwrap();
    install(
        &engine,
        vec![arxiv("2401.00032", TITLE, Some("10.5555/elsewhere.1"))],
    );
    let found = engine.lookup_identifier("2401.00032").await.unwrap();
    let saved = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap();
    let preprint = saved.id.unwrap();
    assert_ne!(preprint, other);
    assert_eq!(live_books(&engine).await, 2);
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(|g| g.book_ids == [other, preprint]
            && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)),
        "{listed:?}"
    );

    engine
        .link_item_identifier(preprint, "doi", "10.5555/elsewhere.1")
        .await
        .unwrap();
    assert_eq!(live_books(&engine).await, 2);
}

/// A record found by a DOI the reader gave a book under another title does not overwrite or
/// join that book: saving it makes a book of its own, which saving it again finds, and the two
/// are listed.
#[tokio::test]
async fn a_saved_record_leaves_a_book_the_reader_linked_under_another_title_alone() {
    let (_tmp, engine) = engine().await;
    let held = common::seed_book(&engine, "My notes on a paper").await;
    engine
        .link_item_identifier(held, "doi", "10.5555/own.33")
        .await
        .unwrap();
    install(&engine, vec![crossref("10.5555/own.33", TITLE)]);
    let found = engine.lookup_identifier("10.5555/own.33").await.unwrap();
    assert_eq!(found.results[0].shelf_id, None);
    let saved = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap()
        .id
        .unwrap();
    assert_ne!(saved, held);
    assert_eq!(
        ids(&engine, saved).await,
        [("doi".into(), "10.5555/own.33".into(), "crossref".into())]
    );
    let again = engine.lookup_identifier("10.5555/own.33").await.unwrap();
    assert_eq!(again.results[0].shelf_id, Some(saved));
    let resaved = engine
        .save_item_record(&again.results[0].record)
        .await
        .unwrap();
    assert_eq!(resaved.id, Some(saved));
    assert_eq!(live_books(&engine).await, 2);
    let book = engine.get_book(held).await.unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some("My notes on a paper"));
    assert_eq!(book.authors, ["George Eliot"]);
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(|g| g.book_ids == [held, saved]
            && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)),
        "{listed:?}"
    );
}

/// Accepting the record offered where the reader's differently titled book holds its DOI
/// applies it to the file's own item and joins nothing.
#[tokio::test]
async fn accepting_a_record_held_apart_applies_it_to_its_own_item_only() {
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/flag.1", TITLE)]);
    let held = flagged(&engine).await;
    let mine = import(
        &engine,
        &paper(tmp.path(), "f.pdf", "10.5555/flag.1", Some(TITLE)),
    )
    .await;
    let offered = engine.item_suggestions(mine).await.unwrap();
    assert_eq!(
        engine.accept_item_suggestion(offered[0].id).await.unwrap(),
        mine
    );
    assert_eq!(live_books(&engine).await, 2);
    let book = engine.get_book(mine).await.unwrap().unwrap();
    assert_eq!(book.publisher.as_deref(), Some("Example Press"));
    assert_eq!(
        engine
            .get_book(held)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Bulstrode's Bank and Its Failure")
    );
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(|g| g.book_ids == [held, mine]
            && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)),
        "{listed:?}"
    );
}

/// Whichever comes first, the file's record or the reader's link under another title, the two
/// stay apart.
#[tokio::test]
async fn a_reader_s_link_after_the_record_joins_nothing_across_titles() {
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/flag.2", TITLE)]);
    let mine = import(
        &engine,
        &paper(tmp.path(), "f.pdf", "10.5555/flag.2", Some(TITLE)),
    )
    .await;
    assert_eq!(
        ids(&engine, mine).await,
        [("doi".into(), "10.5555/flag.2".into(), "crossref".into())]
    );
    let held = common::seed_book(&engine, "Bulstrode's Bank and Its Failure").await;
    engine
        .link_item_identifier(held, "doi", "10.5555/flag.2")
        .await
        .unwrap();
    assert_eq!(live_books(&engine).await, 2);
    assert_eq!(
        engine
            .get_book(held)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Bulstrode's Bank and Its Failure")
    );
}

/// A book a provider's record gave the DOI takes the file whatever the reader has since titled
/// it, and keeps the reader's title.
#[tokio::test]
async fn a_book_a_record_gave_the_doi_takes_the_file_and_keeps_the_reader_s_title() {
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/own.34", TITLE)]);
    let found = engine.lookup_identifier("10.5555/own.34").await.unwrap();
    let held = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap()
        .id
        .unwrap();
    engine
        .set_book_fields(
            held,
            &Book {
                title: Some("My Middlemarch".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let path = paper(tmp.path(), "mine.pdf", "10.5555/own.34", Some(TITLE));
    assert_eq!(import(&engine, &path).await, held);
    assert_eq!(live_books(&engine).await, 1);
    assert_eq!(
        engine
            .get_book(held)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("My Middlemarch")
    );
}

/// The reader gave a book a DOI; a file of another work, whose record the DOI names, is its own
/// item: the book is not touched, the record is offered, and the two are listed.
#[tokio::test]
async fn a_record_for_a_doi_the_reader_gave_another_title_lands_nowhere() {
    for declared in [true, false] {
        let (tmp, engine) = engine().await;
        install(&engine, vec![crossref("10.5555/flag.1", TITLE)]);
        let held = flagged(&engine).await;
        let path = if declared {
            paper(tmp.path(), "f.pdf", "10.5555/flag.1", Some(TITLE))
        } else {
            cited_on_first_page(tmp.path(), "f.pdf", "10.5555/flag.1", Some(TITLE))
        };
        let r = engine
            .import_file(&path, FileImportOptions::default())
            .await
            .unwrap();
        let mine = r.book_id.unwrap();
        assert!(r.created_book, "declared: {declared}");
        assert_apart(&engine, held, mine).await;
    }
}

/// The same, when the provider answers only after the file was added.
#[tokio::test]
async fn a_record_found_later_for_a_doi_the_reader_gave_another_title_lands_nowhere() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, vec![crossref("10.5555/flag.1", TITLE)]);
    let held = flagged(&engine).await;
    owners.down.store(true, Ordering::SeqCst);
    let mine = import(
        &engine,
        &paper(tmp.path(), "f.pdf", "10.5555/flag.1", Some(TITLE)),
    )
    .await;
    assert_ne!(mine, held);
    owners.down.store(false, Ordering::SeqCst);
    let report = engine.identify_pending().await.unwrap();
    assert!(report.identified.is_empty());
    assert_eq!(report.suggested, [mine]);
    assert_apart(&engine, held, mine).await;
    assert!(
        engine
            .storage()
            .item_candidates(mine)
            .await
            .unwrap()
            .is_empty()
    );
}

/// A book the reader titled and gave the DOI `10.5555/flag.1` by hand.
async fn flagged(engine: &Engine) -> i64 {
    let held = common::seed_book(engine, "Bulstrode's Bank and Its Failure").await;
    engine
        .link_item_identifier(held, "doi", "10.5555/flag.1")
        .await
        .unwrap();
    held
}

async fn assert_apart(engine: &Engine, held: i64, mine: i64) {
    assert_ne!(mine, held);
    assert_eq!(live_books(engine).await, 2);
    let book = engine.get_book(held).await.unwrap().unwrap();
    assert_eq!(
        book.title.as_deref(),
        Some("Bulstrode's Bank and Its Failure")
    );
    assert_eq!(book.authors, ["George Eliot"]);
    assert!(engine.copies_for_book(held).await.unwrap().is_empty());
    let offered = engine.item_suggestions(mine).await.unwrap();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].key, "doi:10.5555/flag.1");
    assert_eq!(
        ids(engine, mine).await,
        [("doi".into(), "10.5555/flag.1".into(), "pdf".into())]
    );
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(|g| g.book_ids == [held, mine]
            && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)),
        "{listed:?}"
    );
}

/// A reply names the DOI of the work it answers on its first page, and that work's title in its
/// own: it is never that work, whether the library holds the work or not.
#[tokio::test]
async fn a_reply_is_its_own_item_whether_or_not_the_work_it_answers_is_here() {
    let reply_title = "Provincial Life in Middlemarch: A Reply";
    let (tmp, engine) = engine().await;
    install(&engine, vec![crossref("10.5555/parent.2", TITLE)]);
    let parent = common::seed_book(&engine, TITLE).await;
    engine
        .link_item_identifier(parent, "doi", "10.5555/parent.2")
        .await
        .unwrap();
    let reply = cited_on_first_page(tmp.path(), "r.pdf", "10.5555/parent.2", Some(reply_title));
    let mine = import(&engine, &reply).await;
    assert_ne!(mine, parent);
    assert!(engine.copies_for_book(parent).await.unwrap().is_empty());
    assert_eq!(live_books(&engine).await, 2);

    let (tmp, engine) = common::engine().await;
    install(&engine, vec![crossref("10.5555/parent.3", TITLE)]);
    let reply = cited_on_first_page(tmp.path(), "r.pdf", "10.5555/parent.3", Some(reply_title));
    let mine = import(&engine, &reply).await;
    let book = engine.get_book(mine).await.unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some(reply_title));
    assert!(ids(&engine, mine).await.is_empty(), "no DOI is the reply's");
    let parents_own = paper(tmp.path(), "p.pdf", "10.5555/parent.3", Some(TITLE));
    let theirs = import(&engine, &parents_own).await;
    assert_ne!(theirs, mine);
    assert_eq!(engine.copies_for_book(mine).await.unwrap().len(), 1);
    assert_eq!(live_books(&engine).await, 2);
}

/// A provider whose turn is not free does not hold a file back: ten e-prints are added at once,
/// and what was not asked is asked by a later call.
#[tokio::test]
async fn adding_waits_on_no_provider_s_turn() {
    let (tmp, engine) = engine().await;
    let records: Vec<ItemRecord> = (0..10)
        .map(|i| {
            arxiv(
                &format!("2401.{:05}", 100 + i),
                &format!("{TITLE} part {i}"),
                None,
            )
        })
        .collect();
    let owners = install_with(&engine, records.clone(), Some(Arc::new(Manners::arxiv())));
    let start = std::time::Instant::now();
    let mut books = Vec::new();
    for i in 0..10 {
        let bytes = SyntheticPdf {
            pages: 2,
            info: vec![("Title".into(), format!("{TITLE} part {i}").into_bytes())],
            text: vec![vec![SyntheticText::at(
                20.0,
                400.0,
                10.0,
                &format!("arXiv:2401.{:05}v1  [cs.CL]  1 Jan 2024", 100 + i),
            )]],
            ..Default::default()
        }
        .build();
        let p = tmp.path().join(format!("e{i}.pdf"));
        std::fs::write(&p, bytes).unwrap();
        books.push(import(&engine, &p).await);
    }
    assert!(
        start.elapsed() < std::time::Duration::from_secs(15),
        "nine waits of three seconds were taken: {:?}",
        start.elapsed()
    );
    assert_eq!(owners.asked.load(Ordering::SeqCst), 1, "one turn was free");
    assert_eq!(live_books(&engine).await, 10);

    // A later call waits for each turn: a provider allowing one request each half second.
    let owners = install_with(&engine, records, Some(Arc::new(Manners::new(2.0, 1))));
    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.identified.len(), 9);
    assert_eq!(owners.asked.load(Ordering::SeqCst), 9);
    for book in books {
        assert_eq!(
            engine
                .get_book(book)
                .await
                .unwrap()
                .unwrap()
                .kind
                .as_deref(),
            Some("paper")
        );
    }
}

/// A record no provider bounded (an abstract of a megabyte, ten thousand authors, hundreds of
/// related identifiers, control characters in a detail) does not keep the file out, and what of
/// it the library can hold is kept.
#[tokio::test]
async fn an_unbounded_record_does_not_keep_the_file_out() {
    let (tmp, engine) = engine().await;
    let mut r = crossref("10.5555/own.40", TITLE);
    r.book.description = Some("word ".repeat(200_000));
    r.book.authors = (0..10_000).map(|i| format!("Author {i}")).collect();
    r.fields.push(("page".into(), "45\u{0}-\u{7}67".into()));
    r = r.with_related(
        (0..300)
            .map(|i| ("arxiv".to_string(), format!("2401.{:05}", 1000 + i)))
            .collect(),
    );
    install(&engine, vec![r]);
    let book_id = import(
        &engine,
        &paper(tmp.path(), "unbounded.pdf", "10.5555/own.40", Some(TITLE)),
    )
    .await;
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some(TITLE));
    assert!(
        ids(&engine, book_id)
            .await
            .iter()
            .any(|(s, v, _)| s == "doi" && v == "10.5555/own.40"),
        "the file's own DOI is kept"
    );
    assert_eq!(live_books(&engine).await, 1);
    assert_eq!(book.publisher.as_deref(), Some("Example Press"));
    assert_eq!(
        ids(&engine, book_id).await.len(),
        16,
        "its own DOI and as many related as one record links"
    );
}

/// Adding a book's PDF waits on no book provider's turn for its ISBN either: the ISBN waits for
/// a later call.
#[tokio::test]
async fn adding_waits_on_no_provider_s_turn_for_an_isbn() {
    let (tmp, engine) = engine().await;
    let manners = Arc::new(Manners::new(0.2, 1));
    manners.wait_turn().await;
    let asked = Arc::new(AtomicUsize::new(0));
    engine.replace_providers(vec![Box::new(Shelf {
        id: ProviderId::OpenLibrary,
        down: Arc::new(AtomicBool::new(false)),
        asked: asked.clone(),
        manners,
    })]);
    let start = std::time::Instant::now();
    let book_id = import(&engine, &book_with_isbn(tmp.path(), "book.pdf")).await;
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "waited {:?}",
        start.elapsed()
    );
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    let waiting = engine.storage().item_candidates(book_id).await.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        (waiting[0].scheme.as_str(), waiting[0].value.as_str()),
        ("isbn", "9781900000178")
    );
}

/// An ISBN is dropped as unknown only once every book provider answered: one failing while
/// another knows nothing leaves it to ask again.
#[tokio::test]
async fn an_isbn_one_provider_could_not_answer_for_is_asked_again() {
    let (tmp, engine) = engine().await;
    let asked = Arc::new(AtomicUsize::new(0));
    let down = Arc::new(AtomicBool::new(true));
    engine.replace_providers(vec![
        Box::new(Shelf {
            id: ProviderId::OpenLibrary,
            down: Arc::new(AtomicBool::new(false)),
            asked: asked.clone(),
            manners: Arc::new(Manners::unlimited()),
        }),
        Box::new(Shelf {
            id: ProviderId::GoogleBooks,
            down: down.clone(),
            asked: asked.clone(),
            manners: Arc::new(Manners::unlimited()),
        }),
    ]);
    let book_id = import(&engine, &book_with_isbn(tmp.path(), "book.pdf")).await;
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .len(),
        1,
        "one provider failed"
    );
    engine.identify_pending().await.unwrap();
    assert_eq!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .len(),
        1,
        "still failing"
    );
    down.store(false, Ordering::SeqCst);
    an_hour_passes(&engine).await;
    engine.identify_pending().await.unwrap();
    assert!(
        engine
            .storage()
            .item_candidates(book_id)
            .await
            .unwrap()
            .is_empty(),
        "every provider said it knows none"
    );
}

/// Taking a suggestion confirms the record's own identifiers, not those its relations name: a
/// relation to a DOI a book of another title holds leaves the two apart, listed.
#[tokio::test]
async fn accepting_a_suggestion_joins_nothing_by_its_relations_across_titles() {
    let (tmp, engine) = engine().await;
    let other = common::seed_book(&engine, "Bulstrode's Bank and Its Failure").await;
    engine
        .link_item_identifier(other, "doi", "10.5555/elsewhere.2")
        .await
        .unwrap();
    install(
        &engine,
        vec![arxiv(
            "2401.00060",
            "A Study of Provincial Life",
            Some("10.5555/elsewhere.2"),
        )],
    );
    let bytes = SyntheticPdf {
        pages: 2,
        info: vec![("Title".into(), TITLE.as_bytes().to_vec())],
        text: vec![vec![SyntheticText::at(
            20.0,
            400.0,
            10.0,
            "arXiv:2401.00060v1  [cs.CL]  1 Jan 2024",
        )]],
        ..Default::default()
    }
    .build();
    let path = tmp.path().join("preprint.pdf");
    std::fs::write(&path, bytes).unwrap();
    let mine = import(&engine, &path).await;
    let offered = engine.item_suggestions(mine).await.unwrap();
    assert_eq!(offered.len(), 1);
    let holder = engine.accept_item_suggestion(offered[0].id).await.unwrap();
    assert_eq!(holder, mine);
    assert_eq!(live_books(&engine).await, 2);
    assert_eq!(
        ids(&engine, mine).await,
        [
            ("arxiv".into(), "2401.00060".into(), "arxiv".into()),
            (
                "doi".into(),
                "10.5555/elsewhere.2".into(),
                "arxiv-relation".into()
            ),
        ]
    );
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(|g| g.book_ids == [other, mine]
            && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)),
        "{listed:?}"
    );
}

/// A file's item identified later joins the book a provider's record already gave its DOI,
/// though the reader's differently titled book holds the DOI too; that book stays apart.
#[tokio::test]
async fn a_file_s_item_joins_the_record_s_book_beside_the_reader_s_differently_titled_one() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, vec![crossref("10.5555/flag.1", TITLE)]);
    let held = flagged(&engine).await;
    owners.down.store(true, Ordering::SeqCst);
    let mine = import(
        &engine,
        &paper(tmp.path(), "f.pdf", "10.5555/flag.1", Some(TITLE)),
    )
    .await;
    owners.down.store(false, Ordering::SeqCst);
    let found = engine.lookup_identifier("10.5555/flag.1").await.unwrap();
    let saved = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap()
        .id
        .unwrap();
    assert_eq!(live_books(&engine).await, 3);

    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.identified.len(), 1, "{report:?}");
    assert_eq!(live_books(&engine).await, 2);
    let remains = report.identified[0];
    assert!([mine, saved].contains(&remains));
    assert_eq!(engine.copies_for_book(remains).await.unwrap().len(), 2);
    let book = engine.get_book(held).await.unwrap().unwrap();
    assert_eq!(
        book.title.as_deref(),
        Some("Bulstrode's Bank and Its Failure")
    );
    let listed = engine.storage().possible_duplicates().await.unwrap().books;
    assert!(
        listed.iter().any(|g| g.book_ids.contains(&held)
            && g.book_ids.contains(&remains)
            && g.alike.contains(&bookmole::BooksAlike::SameIdentifier)),
        "{listed:?}"
    );
}

/// One scripted provider's switch and count of what it was asked.
#[derive(Clone, Default)]
struct Switch {
    down: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
}

impl Switch {
    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

const ITEM_PROVIDERS: [ProviderId; 3] = [
    ProviderId::Crossref,
    ProviderId::Arxiv,
    ProviderId::OpenAlex,
];

/// Crossref, arXiv and OpenAlex, scripted, each answering a record by its own identifier and
/// with a switch of its own.
fn install_each(engine: &Engine, records: Vec<ItemRecord>) -> HashMap<ProviderId, Switch> {
    install_these(engine, &ITEM_PROVIDERS, records, HashMap::new())
}

/// [`install_each`] with only `ids` built, each keeping its `manners` if given one.
fn install_these(
    engine: &Engine,
    ids: &[ProviderId],
    records: Vec<ItemRecord>,
    manners: HashMap<ProviderId, Arc<Manners>>,
) -> HashMap<ProviderId, Switch> {
    let mut by: HashMap<ProviderId, HashMap<String, ItemRecord>> = HashMap::new();
    for r in records {
        let (_, value) = r.identifiers[0].clone();
        by.entry(r.provider).or_default().insert(value, r);
    }
    let mut switches = HashMap::new();
    let providers: Vec<Box<dyn MetadataProvider>> = ids
        .iter()
        .map(|&id| {
            let s = Switch::default();
            switches.insert(id, s.clone());
            Box::new(Owner {
                id,
                records: by.remove(&id).unwrap_or_default(),
                down: s.down,
                asked: s.asked,
                manners: manners.get(&id).cloned(),
            }) as Box<dyn MetadataProvider>
        })
        .collect();
    engine.replace_providers(providers);
    switches
}

fn openalex(scheme: &str, value: &str, title: &str) -> ItemRecord {
    ItemRecord::of(
        ProviderId::OpenAlex,
        "openalex:W2741809807".into(),
        Book {
            title: Some(title.into()),
            authors: vec!["Dorothea Brooke".into()],
            publish_year: Some(1871),
            kind: Some("paper".into()),
            ..Default::default()
        },
        vec![(
            "container-title".into(),
            "Journal of Provincial Studies".into(),
        )],
        vec![(scheme.into(), value.into())],
    )
}

/// A DOI Crossref has no record of (another agency registered it) is asked of OpenAlex, whose
/// record is taken as any owner's is.
#[tokio::test]
async fn a_doi_crossref_has_no_record_of_is_asked_of_openalex() {
    let (tmp, engine) = engine().await;
    let each = install_each(&engine, vec![openalex("doi", "10.5555/own.20", TITLE)]);
    let path = paper(tmp.path(), "oa.pdf", "10.5555/own.20", Some(TITLE));
    let book_id = import(&engine, &path).await;
    let book = engine.get_book(book_id).await.unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some(TITLE));
    assert_eq!(book.kind.as_deref(), Some("paper"));
    assert_eq!(
        claim_of(&engine, book_id, "title").await.as_deref(),
        Some("openalex")
    );
    assert_eq!(
        ids(&engine, book_id).await,
        [("doi".into(), "10.5555/own.20".into(), "openalex".into())]
    );
    assert_eq!(
        (
            each[&ProviderId::Crossref].asked(),
            each[&ProviderId::Arxiv].asked(),
            each[&ProviderId::OpenAlex].asked()
        ),
        (1, 0, 1)
    );
}

#[tokio::test]
async fn openalex_is_not_asked_what_the_owner_answers() {
    let (tmp, engine) = engine().await;
    let each = install_each(
        &engine,
        vec![
            crossref("10.5555/own.21", TITLE),
            openalex("doi", "10.5555/own.21", "Another Title Altogether"),
        ],
    );
    let path = paper(tmp.path(), "cr.pdf", "10.5555/own.21", Some(TITLE));
    let book_id = import(&engine, &path).await;
    assert_eq!(
        claim_of(&engine, book_id, "title").await.as_deref(),
        Some("crossref")
    );
    assert_eq!(each[&ProviderId::OpenAlex].asked(), 0);
    assert!(engine.item_suggestions(book_id).await.unwrap().is_empty());
}

/// What neither knows is an answer and is not asked again. While Crossref is down, the DOI
/// waits for Crossref and OpenAlex is not asked: it is asked only what Crossref has no record of.
#[tokio::test]
async fn a_doi_waits_while_its_owner_is_down_and_openalex_is_not_asked() {
    let (tmp, engine) = engine().await;
    let each = install_each(
        &engine,
        vec![
            crossref("10.5555/own.22", TITLE),
            openalex("doi", "10.5555/own.22", "Another Title Altogether"),
        ],
    );
    let unknown = import(
        &engine,
        &paper(
            tmp.path(),
            "u.pdf",
            "10.5555/own.23",
            Some("Unknown Anywhere"),
        ),
    )
    .await;
    assert!(
        engine
            .storage()
            .item_candidates(unknown)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(each[&ProviderId::OpenAlex].asked(), 1);

    each[&ProviderId::Crossref]
        .down
        .store(true, Ordering::SeqCst);
    let waiting = import(
        &engine,
        &paper(tmp.path(), "w.pdf", "10.5555/own.22", Some(TITLE)),
    )
    .await;
    assert_eq!(engine.pending_identifiers(waiting).await.unwrap().len(), 1);
    assert_eq!(engine.get_book(waiting).await.unwrap().unwrap().kind, None);
    assert!(
        engine
            .identify_pending()
            .await
            .unwrap()
            .identified
            .is_empty()
    );
    assert_eq!(
        each[&ProviderId::OpenAlex].asked(),
        1,
        "OpenAlex is not asked while Crossref cannot answer"
    );

    each[&ProviderId::Crossref]
        .down
        .store(false, Ordering::SeqCst);
    an_hour_passes(&engine).await;
    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.identified, [waiting]);
    assert_eq!(
        claim_of(&engine, waiting, "title").await.as_deref(),
        Some("crossref")
    );
    assert_eq!(each[&ProviderId::OpenAlex].asked(), 1, "Crossref answered");
}

/// An arXiv id arXiv has no record of is asked of OpenAlex by the id, and the DOI it files the
/// work under joins only where titles agree. While arXiv cannot answer, it waits for arXiv.
#[tokio::test]
async fn an_arxiv_id_arxiv_has_no_record_of_is_asked_of_openalex() {
    let (tmp, engine) = engine().await;
    let record = openalex("arxiv", "2401.00005", TITLE)
        .with_related(vec![("doi".into(), "10.5555/pub".into())]);
    let each = install_each(&engine, vec![record]);
    each[&ProviderId::Arxiv].down.store(true, Ordering::SeqCst);
    let path = paper(
        tmp.path(),
        "ax.pdf",
        "10.48550/arXiv.2401.00005",
        Some(TITLE),
    );
    let report = engine
        .import_file(&path, FileImportOptions::default())
        .await
        .unwrap();
    let book_id = report.book_id.unwrap();
    assert!(report.identified_by.is_none(), "{report:?}");
    assert!(
        !engine
            .pending_identifiers(book_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(each[&ProviderId::OpenAlex].asked(), 0);

    each[&ProviderId::Arxiv].down.store(false, Ordering::SeqCst);
    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.identified, [book_id]);
    assert_eq!(
        claim_of(&engine, book_id, "title").await.as_deref(),
        Some("openalex")
    );
    let linked = ids(&engine, book_id).await;
    assert!(
        linked.contains(&("arxiv".into(), "2401.00005".into(), "openalex".into())),
        "{linked:?}"
    );
    assert!(
        engine
            .pending_identifiers(book_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        (
            each[&ProviderId::Crossref].asked(),
            each[&ProviderId::Arxiv].asked(),
            each[&ProviderId::OpenAlex].asked()
        ),
        (0, 2, 1)
    );
}

/// Papers added together: arXiv allows a request every three seconds, so only the first is
/// asked at once. The rest wait for arXiv's turn, never taking OpenAlex's record instead (for an
/// arXiv id OpenAlex may describe the published version, another venue and pages).
#[tokio::test]
async fn papers_added_together_wait_for_arxiv_rather_than_ask_openalex() {
    let (tmp, engine) = engine().await;
    let mut records = Vec::new();
    for i in 0..4 {
        let id = format!("2401.{:05}", 200 + i);
        let title = format!("{TITLE} part {i}");
        records.push(arxiv(&id, &title, None));
        records.push(openalex("arxiv", &id, &title));
    }
    let slow = HashMap::from([(ProviderId::Arxiv, Arc::new(Manners::arxiv()))]);
    let each = install_these(&engine, &ITEM_PROVIDERS, records.clone(), slow);
    let mut books = Vec::new();
    for i in 0..4 {
        let id = format!("2401.{:05}", 200 + i);
        let path = paper(
            tmp.path(),
            &format!("ax{i}.pdf"),
            &format!("10.48550/arXiv.{id}"),
            Some(&format!("{TITLE} part {i}")),
        );
        books.push(import(&engine, &path).await);
    }
    assert_eq!(each[&ProviderId::Arxiv].asked(), 1, "one turn was free");
    assert_eq!(each[&ProviderId::OpenAlex].asked(), 0);
    for b in &books[1..] {
        assert!(!engine.pending_identifiers(*b).await.unwrap().is_empty());
    }

    let quick = HashMap::from([(ProviderId::Arxiv, Arc::new(Manners::new(2.0, 1)))]);
    let each = install_these(&engine, &ITEM_PROVIDERS, records, quick);
    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.identified.len(), 3);
    assert_eq!(each[&ProviderId::OpenAlex].asked(), 0);
    for b in &books {
        assert_eq!(
            claim_of(&engine, *b, "title").await.as_deref(),
            Some("arxiv")
        );
        let fields = engine.storage().item_fields(*b).await.unwrap();
        assert!(
            fields.iter().all(|f| f.source == "arxiv"),
            "{:?}",
            fields
                .iter()
                .map(|f| (&f.field, &f.source))
                .collect::<Vec<_>>()
        );
    }
}

/// A reader who switched Crossref off sends DOIs nowhere: OpenAlex, on by default, is not asked
/// in its place, and the DOI waits for Crossref.
#[tokio::test]
async fn a_doi_whose_owner_the_reader_switched_off_is_asked_of_nobody() {
    let (tmp, engine) = engine().await;
    engine
        .set_search_provider_enabled(ProviderId::Crossref, false)
        .await
        .unwrap();
    // As built now, scripted so that nothing leaves the machine.
    let each = install_these(
        &engine,
        &[ProviderId::Arxiv, ProviderId::OpenAlex],
        vec![openalex("doi", "10.5555/own.24", TITLE)],
        HashMap::new(),
    );
    let book = import(
        &engine,
        &paper(tmp.path(), "off.pdf", "10.5555/own.24", Some(TITLE)),
    )
    .await;
    assert_eq!(engine.pending_identifiers(book).await.unwrap().len(), 1);
    assert_eq!(engine.get_book(book).await.unwrap().unwrap().kind, None);
    let looked = engine.lookup_identifier("10.5555/own.24").await.unwrap();
    assert!(looked.results.is_empty());
    assert!(looked.none_asked);
    assert!(
        engine
            .identify_pending()
            .await
            .unwrap()
            .identified
            .is_empty()
    );
    assert_eq!(each[&ProviderId::OpenAlex].asked(), 0);
}

/// A DOI its owner fails on every time it is asked waits longer after each failure, from an hour
/// to 30 days: over a month of hourly calls it is asked ten times, not 720, and then once a month.
#[tokio::test]
async fn an_identifier_a_provider_always_fails_on_is_asked_ever_less_often() {
    let (tmp, engine) = engine().await;
    let owners = install(&engine, vec![crossref("10.5555/own.30", TITLE)]);
    owners.down.store(true, Ordering::SeqCst);
    let book = import(
        &engine,
        &paper(tmp.path(), "down.pdf", "10.5555/own.30", Some(TITLE)),
    )
    .await;
    let at_import = owners.asked.load(Ordering::SeqCst);
    let wait = || async {
        engine
            .storage()
            .item_candidate_wait(book, "doi", "10.5555/own.30")
            .await
            .unwrap()
    };
    assert_eq!(
        wait().await,
        None,
        "asking as the file came in starts no wait"
    );

    let mut asked_at = Vec::new();
    for hour in 0..30 * 24 {
        let before = owners.asked.load(Ordering::SeqCst);
        engine.identify_pending().await.unwrap();
        if owners.asked.load(Ordering::SeqCst) > before {
            asked_at.push(hour);
        }
        an_hour_passes(&engine).await;
    }
    assert_eq!(asked_at, [0, 1, 3, 7, 15, 31, 63, 127, 255, 511]);
    assert_eq!(
        owners.asked.load(Ordering::SeqCst) - at_import,
        asked_at.len()
    );
    assert_eq!(wait().await, Some(512 * FIRST_RETRY_WAIT));

    for _ in 0..3 {
        engine
            .storage()
            .age_item_candidates(LONGEST_RETRY_WAIT)
            .await
            .unwrap();
        engine.identify_pending().await.unwrap();
        assert_eq!(wait().await, Some(LONGEST_RETRY_WAIT));
    }
    assert_eq!(engine.pending_identifiers(book).await.unwrap().len(), 1);

    owners.down.store(false, Ordering::SeqCst);
    engine
        .storage()
        .age_item_candidates(LONGEST_RETRY_WAIT)
        .await
        .unwrap();
    assert_eq!(engine.identify_pending().await.unwrap().identified, [book]);
    assert!(engine.pending_identifiers(book).await.unwrap().is_empty());
}

/// Asking nobody is no failure: while the owner has asked to be left alone, or no provider is
/// switched on, an identifier's wait stays as it was, however long that goes on.
#[tokio::test]
async fn a_provider_closed_or_switched_off_does_not_lengthen_the_wait() {
    let (tmp, engine) = engine().await;
    let manners = Arc::new(Manners::unlimited());
    let owners = install_with(
        &engine,
        vec![crossref("10.5555/own.31", TITLE)],
        Some(manners.clone()),
    );
    owners.down.store(true, Ordering::SeqCst);
    let failed = import(
        &engine,
        &paper(tmp.path(), "failed.pdf", "10.5555/own.31", Some(TITLE)),
    )
    .await;
    engine.identify_pending().await.unwrap();
    manners.close_for(std::time::Duration::from_secs(600));
    let closed = import(
        &engine,
        &paper(tmp.path(), "closed.pdf", "10.5555/own.32", Some(TITLE)),
    )
    .await;
    let waits = || async {
        let s = engine.storage();
        (
            s.item_candidate_wait(failed, "doi", "10.5555/own.31")
                .await
                .unwrap(),
            s.item_candidate_wait(closed, "doi", "10.5555/own.32")
                .await
                .unwrap(),
        )
    };
    assert_eq!(waits().await, (Some(FIRST_RETRY_WAIT), None));

    let asked = owners.asked.load(Ordering::SeqCst);
    for _ in 0..40 {
        engine
            .storage()
            .age_item_candidates(LONGEST_RETRY_WAIT)
            .await
            .unwrap();
        let report = engine.identify_pending().await.unwrap();
        assert!(
            !report.warnings.is_empty(),
            "each call says it was not asked"
        );
    }
    assert_eq!(
        owners.asked.load(Ordering::SeqCst),
        asked,
        "nobody was asked"
    );
    assert_eq!(waits().await, (Some(FIRST_RETRY_WAIT), None));

    engine.replace_providers(Vec::new());
    for _ in 0..40 {
        engine
            .storage()
            .age_item_candidates(LONGEST_RETRY_WAIT)
            .await
            .unwrap();
        engine.identify_pending().await.unwrap();
    }
    assert_eq!(waits().await, (Some(FIRST_RETRY_WAIT), None));
}

/// An ISBN's wait is held to the same rule: a book provider that failed on it lengthens it, one
/// that asked to be left alone does not.
#[tokio::test]
async fn an_isbn_waits_longer_only_after_a_provider_failed_on_it() {
    let (tmp, engine) = engine().await;
    let down = Arc::new(AtomicBool::new(true));
    let asked = Arc::new(AtomicUsize::new(0));
    let manners = Arc::new(Manners::unlimited());
    engine.replace_providers(vec![Box::new(Shelf {
        id: ProviderId::GoogleBooks,
        down: down.clone(),
        asked: asked.clone(),
        manners: manners.clone(),
    })]);
    let book = import(&engine, &book_with_isbn(tmp.path(), "book.pdf")).await;
    let wait = || async {
        engine
            .storage()
            .item_candidate_wait(book, "isbn", "9781900000178")
            .await
            .unwrap()
    };
    assert_eq!(wait().await, None);
    engine.identify_pending().await.unwrap();
    assert_eq!(wait().await, Some(FIRST_RETRY_WAIT));

    manners.close_for(std::time::Duration::from_secs(600));
    let before = asked.load(Ordering::SeqCst);
    for _ in 0..10 {
        engine
            .storage()
            .age_item_candidates(LONGEST_RETRY_WAIT)
            .await
            .unwrap();
        engine.identify_pending().await.unwrap();
    }
    assert_eq!(asked.load(Ordering::SeqCst), before, "nobody was asked");
    assert_eq!(wait().await, Some(FIRST_RETRY_WAIT));
}

/// A failure recorded while the clock was ahead, by a day or a year, holds the identifier no
/// longer than its wait once the clock is right: a wait due further off than itself is due.
#[tokio::test]
async fn a_failure_under_a_clock_set_ahead_holds_it_no_longer_than_its_wait() {
    for (ahead, asked_after) in [(0, 1), (86_400, 0), (365 * 86_400, 0)] {
        let (tmp, engine) = engine().await;
        let owners = install(&engine, vec![crossref("10.5555/own.90", TITLE)]);
        owners.down.store(true, Ordering::SeqCst);
        let book = import(
            &engine,
            &paper(tmp.path(), "ahead.pdf", "10.5555/own.90", Some(TITLE)),
        )
        .await;
        engine.identify_pending().await.unwrap();
        // As though the failure had been written by a clock `ahead` seconds ahead of this one.
        engine.storage().age_item_candidates(-ahead).await.unwrap();
        owners.down.store(false, Ordering::SeqCst);
        let mut identified_after = None;
        for hour in 0..=48 {
            if hour > 0 {
                an_hour_passes(&engine).await;
            }
            if engine
                .identify_pending()
                .await
                .unwrap()
                .identified
                .contains(&book)
            {
                identified_after = Some(hour);
                break;
            }
        }
        assert_eq!(identified_after, Some(asked_after), "{ahead} s ahead");
    }
}

/// An identifier whose wait ends while its owner has asked to be left alone is still due once
/// the owner opens again: a pass that asked nobody does not start the wait over.
#[tokio::test]
async fn a_provider_closed_as_the_wait_ends_does_not_start_it_over() {
    let (tmp, engine) = engine().await;
    let manners = Arc::new(Manners::unlimited());
    let owners = install_with(
        &engine,
        vec![crossref("10.5555/own.33", TITLE)],
        Some(manners.clone()),
    );
    owners.down.store(true, Ordering::SeqCst);
    let book = import(
        &engine,
        &paper(tmp.path(), "due.pdf", "10.5555/own.33", Some(TITLE)),
    )
    .await;
    engine.identify_pending().await.unwrap();
    owners.down.store(false, Ordering::SeqCst);
    an_hour_passes(&engine).await;

    manners.close_for(std::time::Duration::from_millis(200));
    let asked = owners.asked.load(Ordering::SeqCst);
    assert!(
        engine
            .identify_pending()
            .await
            .unwrap()
            .identified
            .is_empty()
    );
    assert_eq!(
        owners.asked.load(Ordering::SeqCst),
        asked,
        "nobody was asked"
    );
    while manners.closed_for().is_some() {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(engine.identify_pending().await.unwrap().identified, [book]);
}

/// A provider whose turn is further off than its whole budget is not asked, and that is no
/// failure: the identifier's wait stays as it was, and the budget is not spent waiting.
#[tokio::test]
async fn a_turn_further_off_than_the_budget_is_not_a_failure() {
    let (tmp, engine) = engine().await;
    // One turn in ten seconds: the import takes it.
    let owners = install_with(&engine, vec![], Some(Arc::new(Manners::new(0.1, 1))));
    owners.down.store(true, Ordering::SeqCst);
    let book = import(
        &engine,
        &paper(tmp.path(), "slow.pdf", "10.5555/own.91", Some(TITLE)),
    )
    .await;
    owners.down.store(false, Ordering::SeqCst);
    let wait = || async {
        engine
            .storage()
            .item_candidate_wait(book, "doi", "10.5555/own.91")
            .await
            .unwrap()
    };
    assert_eq!(wait().await, None);
    let asked = owners.asked.load(Ordering::SeqCst);

    let started = std::time::Instant::now();
    let report = engine.identify_pending().await.unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "waited {:?} for a turn",
        started.elapsed()
    );
    assert_eq!(
        owners.asked.load(Ordering::SeqCst),
        asked,
        "nobody was asked"
    );
    assert_eq!(wait().await, None, "{:?}", report.warnings);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.detail.contains("not free")),
        "{:?}",
        report.warnings
    );
}

/// Crossref answering `record` after `delay`, at the rate `manners` keeps.
struct Slow {
    delay: std::time::Duration,
    manners: Arc<Manners>,
    asked: Arc<AtomicUsize>,
    record: ItemRecord,
}

#[async_trait::async_trait]
impl MetadataProvider for Slow {
    fn id(&self) -> ProviderId {
        ProviderId::Crossref
    }
    async fn search(&self, _: &SearchRequest) -> bookmole::Result<Vec<ProviderBook>> {
        panic!("a provider of identifiers was searched")
    }
    async fn by_isbn(&self, _: &str) -> bookmole::Result<Option<ProviderBook>> {
        panic!("a provider of identifiers was asked an ISBN")
    }
    async fn by_doi(&self, doi: &str) -> bookmole::Result<Option<ItemRecord>> {
        self.manners.turn(ProviderId::Crossref).await?;
        self.asked.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        Ok((self.record.key == format!("doi:{doi}")).then(|| self.record.clone()))
    }
    async fn by_arxiv(&self, _: &str) -> bookmole::Result<Option<ItemRecord>> {
        Ok(None)
    }
    fn manners(&self) -> Option<&Manners> {
        Some(&self.manners)
    }
}

/// A turn some seconds off but within the provider's budget is waited for before the budget
/// starts: an answer that then takes two and a half seconds is taken, not timed out.
#[tokio::test]
async fn a_turn_waited_for_leaves_the_answer_its_whole_budget() {
    let (tmp, engine) = engine().await;
    // One turn in four and a half seconds, taken now: the import does not wait for the next.
    let manners = Arc::new(Manners::new(1.0 / 4.5, 1));
    let asked = Arc::new(AtomicUsize::new(0));
    engine.replace_providers(vec![Box::new(Slow {
        delay: std::time::Duration::from_millis(2500),
        manners: manners.clone(),
        asked: asked.clone(),
        record: crossref("10.5555/own.92", TITLE),
    })]);
    manners.wait_turn().await;
    let book = import(
        &engine,
        &paper(tmp.path(), "turn.pdf", "10.5555/own.92", Some(TITLE)),
    )
    .await;
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert_eq!(engine.pending_identifiers(book).await.unwrap().len(), 1);

    // Waited for inside the budget, the turn would leave the answer too little of it.
    let off = manners.wait_before_turn();
    assert!(off > std::time::Duration::from_secs(3), "{off:?}");
    let report = engine.identify_pending().await.unwrap();
    assert_eq!(report.identified, [book], "{:?}", report.warnings);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(engine.pending_identifiers(book).await.unwrap().is_empty());
}

const MONOGRAPH_ISBN: &str = "9781900000178";

/// Crossref's record of a monograph: its ISBN is the book's.
fn monograph(doi: &str, title: &str) -> ItemRecord {
    let mut r = crossref(doi, title);
    r.book.isbn_13 = Some(MONOGRAPH_ISBN.into());
    r.book.kind = Some("book".into());
    r
}

/// A book holding [`MONOGRAPH_ISBN`], titled `title` by the reader when `readers` is set and
/// otherwise by nobody in particular.
async fn holding_the_isbn(engine: &Engine, title: &str, readers: bool) -> i64 {
    let id = engine
        .save_book(&Book {
            title: Some(if readers { "Untitled scan" } else { title }.into()),
            isbn_13: Some(MONOGRAPH_ISBN.into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    if readers {
        engine
            .set_book_fields(
                id,
                &Book {
                    title: Some(title.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    id
}

/// A record saved whose ISBN a book holds under a title the reader gave it, which is not the
/// record's, is offered to that book and nothing of it is written; saved again it is offered
/// once. Accepted, it fills that book and the reader's title stays.
#[tokio::test]
async fn a_saved_record_sharing_an_isbn_with_a_book_the_reader_titled_otherwise_is_offered() {
    let (_tmp, engine) = engine().await;
    let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
    install(&engine, vec![monograph("10.5555/mono.1", TITLE)]);
    let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
    assert_eq!(found.results[0].shelf_id, Some(held));
    for _ in 0..2 {
        let saved = engine
            .save_item_record(&found.results[0].record)
            .await
            .unwrap();
        assert_eq!(saved.id, Some(held));
        assert_eq!(saved.publisher, None, "nothing of the record is written");
        assert_eq!(saved.kind, None);
        assert!(ids(&engine, held).await.is_empty());
        let offered = engine.item_suggestions(held).await.unwrap();
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].key, "doi:10.5555/mono.1");
    }
    assert_eq!(live_books(&engine).await, 1);

    let offered = engine.item_suggestions(held).await.unwrap();
    assert_eq!(
        engine.accept_item_suggestion(offered[0].id).await.unwrap(),
        held
    );
    let book = engine.get_book(held).await.unwrap().unwrap();
    assert_eq!(
        book.title.as_deref(),
        Some("Bulstrode's Bank and Its Failure")
    );
    assert_eq!(book.publisher.as_deref(), Some("Example Press"));
    assert_eq!(
        ids(&engine, held).await,
        [("doi".into(), "10.5555/mono.1".into(), "crossref".into())]
    );
}

/// An offer of that kind dismissed stays dismissed when the record is saved again, and nothing
/// of it is written.
#[tokio::test]
async fn a_dismissed_record_sharing_an_isbn_with_the_reader_s_titled_book_stays_dismissed() {
    let (_tmp, engine) = engine().await;
    let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
    install(&engine, vec![monograph("10.5555/mono.1", TITLE)]);
    let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
    let record = &found.results[0].record;
    engine.save_item_record(record).await.unwrap();
    let offered = engine.item_suggestions(held).await.unwrap();
    assert!(engine.dismiss_item_suggestion(offered[0].id).await.unwrap());
    let (again, how) = engine.save_item_record_reported(record).await.unwrap();
    assert_eq!(how, RecordSaved::Dismissed);
    assert_eq!(again.id, Some(held));
    assert_eq!(again.publisher, None);
    assert!(engine.item_suggestions(held).await.unwrap().is_empty());
}

/// A record added again and again, as a reader does: offered while the book holding its ISBN
/// has the reader's other title; written once the reader gives the book the record's title, its
/// offer gone then; and written again after the reader retitles the book once more, since the
/// book now holds its DOI. Each save says what it did.
#[tokio::test]
async fn a_record_saved_again_says_whether_it_was_offered_or_written() {
    let (_tmp, engine) = engine().await;
    let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
    install(&engine, vec![monograph("10.5555/mono.1", TITLE)]);
    let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
    let record = &found.results[0].record;
    let retitle = async |title: &str| {
        let book = Book {
            title: Some(title.into()),
            ..Default::default()
        };
        engine.set_book_fields(held, &book).await.unwrap();
    };
    let offers = async || engine.item_suggestions(held).await.unwrap().len();

    for _ in 0..2 {
        let (book, how) = engine.save_item_record_reported(record).await.unwrap();
        assert_eq!((book.id, how), (Some(held), RecordSaved::Offered));
        assert_eq!(offers().await, 1);
    }

    retitle(TITLE).await;
    let (book, how) = engine.save_item_record_reported(record).await.unwrap();
    assert_eq!((book.id, how), (Some(held), RecordSaved::Written));
    assert_eq!(book.publisher.as_deref(), Some("Example Press"));
    assert_eq!(offers().await, 0, "the record written is offered no longer");

    retitle("Another Title Entirely").await;
    let (book, how) = engine.save_item_record_reported(record).await.unwrap();
    assert_eq!((book.id, how), (Some(held), RecordSaved::Written));
    assert_eq!(book.title.as_deref(), Some("Another Title Entirely"));
    assert_eq!(offers().await, 0);
}

/// The reader giving a book an ISBN another book holds is refused by name, whatever form the
/// ISBN is written in, and nothing of the edit is written.
#[tokio::test]
async fn an_isbn_another_book_holds_is_refused_naming_that_book() {
    let (_tmp, engine) = engine().await;
    let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
    let other = common::seed_book(&engine, "Daniel Deronda").await;
    // The reader's ISBN is kept as typed: one typed the same way is refused naming its book too.
    let typed = common::seed_book(&engine, "Felix Holt, the Radical").await;
    let hyphenated = "978-0-316-76948-8";
    let by_hand = Book {
        isbn_13: Some(hyphenated.into()),
        ..Default::default()
    };
    engine.set_book_fields(typed, &by_hand).await.unwrap();
    for (given, holder, title) in [
        (MONOGRAPH_ISBN, held, "Bulstrode's Bank and Its Failure"),
        (
            "978-1-900000-17-8",
            held,
            "Bulstrode's Bank and Its Failure",
        ),
        (hyphenated, typed, "Felix Holt, the Radical"),
        ("9780316769488", typed, "Felix Holt, the Radical"),
    ] {
        let edit = Book {
            title: Some("Romola".into()),
            isbn_13: Some(given.into()),
            ..Default::default()
        };
        match engine.set_book_fields(other, &edit).await {
            Err(EngineError::InvalidInput(m)) => assert!(
                m.contains(&format!("#{holder}"))
                    && m.contains(title)
                    && !m.contains("Recently deleted"),
                "{m}"
            ),
            r => panic!("{given}: {r:?}"),
        }
    }
    let book = engine.get_book(other).await.unwrap().unwrap();
    assert_eq!(
        (book.title.as_deref(), book.isbn_13),
        (Some("Daniel Deronda"), None)
    );
}

/// An ISBN the reader typed with hyphens is the same ISBN to every lookup by its plain
/// spelling: the shelf of a book carrying it, a record carrying it, and a provider's book carrying
/// it all find the reader's book, whose spelling stays as typed.
#[tokio::test]
async fn an_isbn_typed_with_hyphens_is_found_by_its_plain_spelling() {
    let (_tmp, engine) = engine().await;
    let typed = common::seed_book(&engine, TITLE).await;
    let hyphenated = "978-1-900000-17-8";
    let by_hand = Book {
        isbn_13: Some(hyphenated.into()),
        ..Default::default()
    };
    engine.set_book_fields(typed, &by_hand).await.unwrap();
    let print = NewCopy::new(typed, Some(CopyForm::Print), Tenure::Own, LearnedFrom::User);
    engine.add_copy(&print).await.unwrap();
    let plain = Book {
        title: Some(TITLE.into()),
        isbn_13: Some(MONOGRAPH_ISBN.into()),
        publisher: Some("Example Press".into()),
        ..Default::default()
    };
    assert_eq!(engine.shelf_of(&plain).await.unwrap(), Some(typed));
    for query in [MONOGRAPH_ISBN, "1900000172"] {
        let found: Vec<i64> = engine
            .search_library(query, 5)
            .await
            .unwrap()
            .iter()
            .map(|m| m.book_id)
            .collect();
        assert_eq!(found, [typed], "{query}");
    }

    install(&engine, vec![monograph("10.5555/mono.7", TITLE)]);
    let found = engine.lookup_identifier("10.5555/mono.7").await.unwrap();
    assert_eq!(found.results[0].shelf_id, Some(typed));
    let (book, how) = engine
        .save_item_record_reported(&found.results[0].record)
        .await
        .unwrap();
    assert_eq!((book.id, how), (Some(typed), RecordSaved::Written));

    let merged = engine
        .storage()
        .upsert_book(&plain, Some(Source::OpenLibrary))
        .await
        .unwrap();
    assert_eq!(merged, typed);
    assert_eq!(live_books(&engine).await, 1);
    let book = engine.get_book(typed).await.unwrap().unwrap();
    assert_eq!(book.isbn_13.as_deref(), Some(hyphenated));
}

/// An ISBN-10 is the ISBN-13 it is another form of, however spelt: another book given it is
/// refused naming the book holding the ISBN-13, the book's own ISBN-10 is not refused it, and a
/// lookup by it finds that book.
#[tokio::test]
async fn an_isbn_in_its_other_form_is_one_isbn() {
    let (_tmp, engine) = engine().await;
    let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
    let other = common::seed_book(&engine, "Daniel Deronda").await;
    let ten = |isbn: &str| Book {
        isbn_10: Some(isbn.into()),
        ..Default::default()
    };
    for isbn in ["1900000172", "1-900000-17-2"] {
        match engine.set_book_fields(other, &ten(isbn)).await {
            Err(EngineError::InvalidInput(m)) => assert!(m.contains(&format!("#{held}")), "{m}"),
            r => panic!("{isbn}: {r:?}"),
        }
    }
    assert_eq!(
        engine.shelf_of(&ten("1-900000-17-2")).await.unwrap(),
        Some(held)
    );
    let own = engine
        .set_book_fields(held, &ten("1-900000-17-2"))
        .await
        .unwrap();
    assert_eq!(own.isbn_10.as_deref(), Some("1-900000-17-2"));
}

/// A provider's book carrying a book's ISBN in the other form, alone or beside the form the book
/// holds, fills that book with it: no second book holds the ISBN, and the upsert does not fail
/// on the form the book holds.
#[tokio::test]
async fn a_providers_book_with_an_isbn_in_its_other_form_fills_the_book_holding_it() {
    for thirteen in [None, Some(MONOGRAPH_ISBN)] {
        let (_tmp, engine) = engine().await;
        let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
        let provided = Book {
            title: Some("Bulstrode's Bank".into()),
            isbn_10: Some("1900000172".into()),
            isbn_13: thirteen.map(Into::into),
            publisher: Some("Example Press".into()),
            ..Default::default()
        };
        let merged = engine
            .storage()
            .upsert_book(&provided, Some(Source::OpenLibrary))
            .await
            .unwrap();
        assert_eq!(merged, held, "{thirteen:?}");
        assert_eq!(live_books(&engine).await, 1, "{thirteen:?}");
        let book = engine.get_book(held).await.unwrap().unwrap();
        assert_eq!(
            (book.isbn_10.as_deref(), book.isbn_13.as_deref()),
            (Some("1900000172"), Some(MONOGRAPH_ISBN)),
            "{thirteen:?}"
        );
        assert_eq!(book.publisher.as_deref(), Some("Example Press"));
        assert_eq!(
            book.title.as_deref(),
            Some("Bulstrode's Bank and Its Failure")
        );
    }
}

/// A record whose title differs from the reader's only in Unicode form or in diacritics is the
/// reader's book's, and written onto it.
#[tokio::test]
async fn a_record_whose_title_differs_only_in_form_or_diacritics_is_written() {
    let record_title = "Caf\u{e9} Society in Middlemarch";
    for readers in [
        "Cafe\u{301} Society in Middlemarch",
        "Cafe Society in Middlemarch",
    ] {
        let (_tmp, engine) = engine().await;
        let held = holding_the_isbn(&engine, readers, true).await;
        install(&engine, vec![monograph("10.5555/mono.1", record_title)]);
        let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
        let (book, how) = engine
            .save_item_record_reported(&found.results[0].record)
            .await
            .unwrap();
        assert_eq!(
            (book.id, how),
            (Some(held), RecordSaved::Written),
            "{readers}"
        );
        assert_eq!(
            book.title.as_deref(),
            Some(readers),
            "the reader's title stays"
        );
        assert!(engine.item_suggestions(held).await.unwrap().is_empty());
    }
}

/// The record is written onto the book holding its ISBN, as before, where the reader did not
/// give it its title, or gave it one the record's agrees with.
#[tokio::test]
async fn a_record_sharing_an_isbn_fills_a_book_whose_title_is_not_the_reader_s_or_agrees() {
    for (title, readers) in [
        ("Bulstrode's Bank and Its Failure", false),
        ("Provincial life in Middlemarch", true),
    ] {
        let (_tmp, engine) = engine().await;
        let held = holding_the_isbn(&engine, title, readers).await;
        install(&engine, vec![monograph("10.5555/mono.1", TITLE)]);
        let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
        let saved = engine
            .save_item_record(&found.results[0].record)
            .await
            .unwrap();
        assert_eq!(saved.id, Some(held), "{title}");
        assert_eq!(saved.publisher.as_deref(), Some("Example Press"), "{title}");
        assert!(engine.item_suggestions(held).await.unwrap().is_empty());
        assert_eq!(live_books(&engine).await, 1);
    }
}

/// A file whose record's ISBN a book holds under a title the reader gave it, which is not the
/// record's, is its own item and is offered the record; the reader's book takes neither the
/// file nor anything of the record.
#[tokio::test]
async fn a_file_whose_record_shares_an_isbn_with_the_reader_s_titled_book_is_its_own_item() {
    let (tmp, engine) = engine().await;
    let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
    install(&engine, vec![monograph("10.5555/mono.2", TITLE)]);
    let r = engine
        .import_file(
            &paper(tmp.path(), "m.pdf", "10.5555/mono.2", Some(TITLE)),
            FileImportOptions::default(),
        )
        .await
        .unwrap();
    let mine = r.book_id.unwrap();
    assert_ne!(mine, held);
    assert!(r.created_book);
    assert!(r.identified_by.is_none());
    let book = engine.get_book(held).await.unwrap().unwrap();
    assert_eq!(
        book.title.as_deref(),
        Some("Bulstrode's Bank and Its Failure")
    );
    assert_eq!(book.publisher, None);
    assert!(engine.copies_for_book(held).await.unwrap().is_empty());
    assert!(engine.item_suggestions(held).await.unwrap().is_empty());
    let offered = engine.item_suggestions(mine).await.unwrap();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].key, "doi:10.5555/mono.2");
}

/// Giving a book an ISBN a book in Recently deleted holds is refused saying where that book is
/// and what would free the ISBN; nothing of the edit is written.
#[tokio::test]
async fn an_isbn_a_book_in_recently_deleted_holds_is_refused_saying_so() {
    let (_tmp, engine) = engine().await;
    let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
    let other = common::seed_book(&engine, "Daniel Deronda").await;
    engine.remove_book(held).await.unwrap();
    let edit = Book {
        isbn_13: Some(MONOGRAPH_ISBN.into()),
        ..Default::default()
    };
    match engine.set_book_fields(other, &edit).await {
        Err(EngineError::InvalidInput(m)) => assert!(
            m.contains(&format!("#{held}"))
                && m.contains("Recently deleted")
                && m.contains("restore it or remove it for good"),
            "{m}"
        ),
        r => panic!("{r:?}"),
    }
    assert_eq!(engine.get_book(other).await.unwrap().unwrap().isbn_13, None);
}

/// A record saved whose ISBN a book in Recently deleted holds under a title the reader gave it,
/// which is not the record's, is offered to that book, which stays where it is with nothing of
/// the record written; a book there holding it under a title nobody gave is still filled and
/// brought back, as before.
#[tokio::test]
async fn a_record_sharing_an_isbn_with_a_removed_book_the_reader_titled_otherwise_is_offered() {
    for (readers, saved) in [(true, RecordSaved::Offered), (false, RecordSaved::Written)] {
        let (_tmp, engine) = engine().await;
        let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", readers).await;
        engine.remove_book(held).await.unwrap();
        install(&engine, vec![monograph("10.5555/mono.1", TITLE)]);
        let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
        assert_eq!(found.results[0].shelf_id, None, "{readers}");
        let (book, how) = engine
            .save_item_record_reported(&found.results[0].record)
            .await
            .unwrap();
        assert_eq!((book.id, how), (Some(held), saved), "{readers}");
        let removed = engine.book_removal(held).await.unwrap().is_some();
        assert_eq!(removed, readers, "{readers}");
        if readers {
            assert_eq!(book.publisher, None);
            assert!(ids(&engine, held).await.is_empty());
            assert_eq!(live_books(&engine).await, 0);
        }
    }
}

/// Two books folded while one has an offer dismissed that the other has standing: the dismissal
/// holds on the book that remains, whichever of the two had it.
#[tokio::test]
async fn a_dismissed_offer_stays_dismissed_when_its_book_is_folded() {
    for dismissed_on_held in [true, false] {
        let (_tmp, engine) = engine().await;
        let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
        let other = common::seed_book(&engine, "Daniel Deronda").await;
        install(&engine, vec![monograph("10.5555/mono.1", TITLE)]);
        let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
        engine
            .save_item_record(&found.results[0].record)
            .await
            .unwrap();
        let on_held = engine.item_suggestions(held).await.unwrap()[0].clone();
        let on_other = engine
            .storage()
            .suggest_for_item(other, &on_held.provider, &on_held.key, &on_held.record)
            .await
            .unwrap();
        let dismissed = if dismissed_on_held {
            on_held.id
        } else {
            on_other
        };
        assert!(engine.dismiss_item_suggestion(dismissed).await.unwrap());
        let remains = engine.merge_books(held, other).await.unwrap().remains;
        assert!(
            engine.item_suggestions(remains).await.unwrap().is_empty(),
            "dismissed on {}",
            if dismissed_on_held { "held" } else { "other" }
        );
    }
}

/// Offers stay on the device that found them: one standing for a record whose identifiers the
/// item has since come to hold as that record's, as when the reader took it on another device,
/// is not shown; one whose identifiers the item holds only on a file's word still is.
#[tokio::test]
async fn an_offer_whose_record_the_item_holds_is_offered_no_longer() {
    for (source, shown) in [(Source::Pdf, true), (ProviderId::Crossref.into(), false)] {
        let (_tmp, engine) = engine().await;
        let held = holding_the_isbn(&engine, "Bulstrode's Bank and Its Failure", true).await;
        install(&engine, vec![monograph("10.5555/mono.1", TITLE)]);
        let found = engine.lookup_identifier("10.5555/mono.1").await.unwrap();
        engine
            .save_item_record(&found.results[0].record)
            .await
            .unwrap();
        assert_eq!(engine.item_suggestions(held).await.unwrap().len(), 1);
        engine
            .storage()
            .link_item_identifier(held, "doi", "10.5555/mono.1", source)
            .await
            .unwrap();
        let offered = engine.item_suggestions(held).await.unwrap();
        assert_eq!(offered.len(), usize::from(shown), "{source:?}");
    }
}

/// An e-print whose first page carries arXiv's stamp for `id`, with `title` in its `/Info`.
fn e_print(dir: &Path, name: &str, id: &str, title: &str) -> PathBuf {
    let bytes = SyntheticPdf {
        pages: 2,
        info: vec![("Title".into(), title.as_bytes().to_vec())],
        text: vec![vec![SyntheticText::at(
            20.0,
            400.0,
            10.0,
            &format!("arXiv:{id}v1  [cs.CL]  1 Jan 2024"),
        )]],
        ..Default::default()
    }
    .build();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// A PDF naming no identifier, with `title` in its `/Info`.
fn titled(dir: &Path, name: &str, title: &str) -> PathBuf {
    let bytes = SyntheticPdf {
        pages: 4,
        info: vec![("Title".into(), title.as_bytes().to_vec())],
        text: vec![vec![SyntheticText::at(72.0, 700.0, 10.0, name)]],
        ..Default::default()
    }
    .build();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// Two papers of one title naming different DOIs, or different arXiv ids, are two works: the
/// second is its own item, joined to nothing and offered nothing, whether the first's
/// identifier is kept as its file's word or waits for a provider. A third naming the first's
/// identifier is the first's.
#[tokio::test]
async fn papers_of_one_title_with_different_identifiers_are_two_items() {
    for down in [false, true] {
        for scheme in ["doi", "arxiv"] {
            let (tmp, engine) = engine().await;
            install(&engine, Vec::new())
                .down
                .store(down, Ordering::SeqCst);
            let file = |name: &str, n: u32| match scheme {
                "doi" => paper(tmp.path(), name, &format!("10.5555/alike.{n}"), Some(TITLE)),
                _ => e_print(tmp.path(), name, &format!("2401.{:05}", 40 + n), TITLE),
            };
            let case = format!("{scheme}, providers down: {down}");
            let first = import(&engine, &file("one.pdf", 1)).await;
            let second = engine
                .import_file(&file("two.pdf", 2), FileImportOptions::default())
                .await
                .unwrap();
            assert!(second.created_book, "{case}: {second:?}");
            assert_ne!(second.book_id, Some(first), "{case}");
            assert_eq!(second.matched_by, None, "{case}");
            assert!(second.candidates.is_empty(), "{case}");
            assert_eq!(live_books(&engine).await, 2, "{case}");
            let third = import(&engine, &file("three.pdf", 1)).await;
            assert_eq!(third, first, "{case}");
            assert_eq!(live_books(&engine).await, 2, "{case}");
        }
    }
}

/// Files naming no identifier whose titles differ in a number are two items, whatever word
/// stands before it; one number written two ways is one item.
#[tokio::test]
async fn files_whose_titles_differ_in_a_number_are_two_items() {
    let (tmp, engine) = engine().await;
    install(&engine, Vec::new());
    let first = import(
        &engine,
        &titled(tmp.path(), "l3.pdf", &format!("{TITLE}, Lecture 3")),
    )
    .await;
    let other = engine
        .import_file(
            &titled(tmp.path(), "l4.pdf", &format!("{TITLE}, Lecture 4")),
            FileImportOptions::default(),
        )
        .await
        .unwrap();
    assert!(other.created_book, "{other:?}");
    assert_ne!(other.book_id, Some(first));
    assert!(other.candidates.is_empty());

    let volume = import(
        &engine,
        &titled(tmp.path(), "v2.pdf", &format!("{TITLE}, Volume II")),
    )
    .await;
    let same = engine
        .import_file(
            &titled(tmp.path(), "v2b.pdf", &format!("{TITLE}, Volume 2")),
            FileImportOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(same.book_id, Some(volume));
    assert_eq!(same.matched_by, Some(FileMatch::Title));
    assert_eq!(live_books(&engine).await, 3);
}

/// A short title sharing one word of two with a book's is another work: the file is its own
/// item, with no candidate to choose from first. A title that is the book's spelt otherwise is
/// still offered.
#[tokio::test]
async fn a_file_sharing_one_word_of_two_with_a_book_s_title_is_not_offered_it() {
    let (tmp, engine) = engine().await;
    install(&engine, Vec::new());
    let first = import(&engine, &titled(tmp.path(), "a.pdf", "Lydgate Ledger")).await;
    let other = engine
        .import_file(
            &titled(tmp.path(), "b.pdf", "Bulstrode Ledger"),
            FileImportOptions::default(),
        )
        .await
        .unwrap();
    assert!(other.created_book, "{other:?}");
    assert_ne!(other.book_id, Some(first));
    assert!(other.candidates.is_empty());

    let near = engine
        .import_file(
            &titled(tmp.path(), "c.pdf", "Lydgate Ledgers"),
            FileImportOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(near.book_id, None, "{near:?}");
    assert_eq!(
        near.candidates
            .iter()
            .map(|c| c.book_id)
            .collect::<Vec<_>>(),
        [first]
    );
    assert_eq!(live_books(&engine).await, 2);
}

/// Twenty papers of one series, "Number 0" to "Number 19", each naming its own DOI, are twenty
/// items, whether their DOIs wait for a provider or a provider answers for each later.
#[tokio::test]
async fn twenty_numbered_papers_of_one_series_are_twenty_items() {
    let (tmp, engine) = engine().await;
    let titles: Vec<(String, String)> = (0..20)
        .map(|i| (format!("10.5555/many.{i}"), format!("{TITLE}, Number {i}")))
        .collect();
    let owners = install(
        &engine,
        titles.iter().map(|(doi, t)| crossref(doi, t)).collect(),
    );
    owners.down.store(true, Ordering::SeqCst);
    let mut books = Vec::new();
    for (i, (doi, title)) in titles.iter().enumerate() {
        let path = paper(tmp.path(), &format!("m{i}.pdf"), doi, Some(title));
        books.push(import(&engine, &path).await);
    }
    assert_eq!(live_books(&engine).await, 20);
    for book in &books {
        assert_eq!(
            engine.storage().item_candidates(*book).await.unwrap().len(),
            1
        );
    }

    owners.down.store(false, Ordering::SeqCst);
    engine.identify_pending().await.unwrap();
    engine.identify_pending().await.unwrap();
    assert_eq!(live_books(&engine).await, 20);
    for (book, (doi, title)) in books.iter().zip(&titles) {
        assert_eq!(
            engine
                .get_book(*book)
                .await
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some(title.as_str())
        );
        assert_eq!(
            ids(&engine, *book).await,
            [("doi".into(), doi.clone(), "crossref".into())]
        );
    }
}

/// A DOI a book holds by a relation names another form of its work: a paper of its title naming
/// that DOI is the book's, and one naming another DOI is another work.
#[tokio::test]
async fn a_paper_naming_another_doi_than_its_book_s_published_one_is_its_own_item() {
    let (tmp, engine) = engine().await;
    install(
        &engine,
        vec![arxiv("2401.00051", TITLE, Some("10.5555/published.51"))],
    );
    let found = engine.lookup_identifier("arXiv:2401.00051").await.unwrap();
    let preprint = engine
        .save_item_record(&found.results[0].record)
        .await
        .unwrap()
        .id
        .unwrap();
    let other = engine
        .import_file(
            &paper(tmp.path(), "other.pdf", "10.5555/other.52", Some(TITLE)),
            FileImportOptions::default(),
        )
        .await
        .unwrap();
    assert!(other.created_book, "{other:?}");
    assert_ne!(other.book_id, Some(preprint));
    assert!(other.candidates.is_empty());
    let published = engine
        .import_file(
            &paper(
                tmp.path(),
                "published.pdf",
                "10.5555/published.51",
                Some(TITLE),
            ),
            FileImportOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(published.book_id, Some(preprint), "{published:?}");
    assert_eq!(live_books(&engine).await, 2);
}
