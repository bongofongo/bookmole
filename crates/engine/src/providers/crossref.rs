//! Crossref's REST API, asked for one work by its DOI. It answers nothing else: a search finds
//! nothing here.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;

use super::{
    ItemRecord, Manners, MetadataProvider, ProviderBook, ProviderId, SearchRequest, body_capped,
    bounded, normalize_language, retry_after,
};
use crate::book::{Book, normalize_isbn};
use crate::error::{EngineError, Result};
use crate::identifiers;

const DEFAULT_BASE: &str = "https://api.crossref.org";

/// Largest answer read; a work with a long reference list is a few hundred kilobytes.
const MAX_WORK_BYTES: usize = 8 * 1024 * 1024;
/// Longest abstract kept, in bytes; a longer one is cut at a character boundary.
const MAX_ABSTRACT_BYTES: usize = 16 * 1024;
/// Most authors read from one record; a consortium paper's thousands are cut here.
const MAX_AUTHORS: usize = 200;
/// Most editors kept; they are written as one detail, which has a size limit.
const MAX_EDITORS: usize = 40;
/// Longest list of editors kept, in bytes of its JSON.
const MAX_EDITORS_BYTES: usize = 8 * 1024;
/// Most ISBNs read from one record.
const MAX_ISBNS: usize = 16;
/// Most targets of one relation read.
const MAX_RELATIONS: usize = 64;
/// Most identifiers taken from a record's relations.
const MAX_RELATED: usize = 4;
/// Most alternative titles looked through for one that reads.
const MAX_ALTERNATIVES: usize = 16;
/// Longest title kept, in bytes.
const MAX_TITLE_BYTES: usize = 1024;
/// Longest name of one person kept, in bytes.
const MAX_NAME_BYTES: usize = 256;
/// Longest publisher or container title kept, in bytes.
const MAX_DETAIL_BYTES: usize = 512;
/// Longest volume, issue or page range kept, in bytes.
const MAX_NUMBER_BYTES: usize = 64;
/// Longest type or language code kept, in bytes.
const MAX_TYPE_BYTES: usize = 64;

pub struct CrossrefProvider {
    client: Client,
    base: String,
    manners: Arc<Manners>,
    /// Crossref's "polite pool" takes a contact address as a `mailto` parameter. None is sent
    /// unless a caller supplies one with [`CrossrefProvider::with_mailto`].
    mailto: Option<String>,
}

impl CrossrefProvider {
    pub fn new(client: Client) -> Self {
        Self::with_base(client, DEFAULT_BASE)
    }

    pub fn with_base(client: Client, base: impl Into<String>) -> Self {
        CrossrefProvider {
            client,
            base: base.into().trim_end_matches('/').to_string(),
            manners: Arc::new(Manners::crossref()),
            mailto: None,
        }
    }

    pub fn with_manners(mut self, manners: Arc<Manners>) -> Self {
        self.manners = manners;
        self
    }

    pub fn with_mailto(mut self, mailto: Option<String>) -> Self {
        self.mailto = mailto;
        self
    }

    fn work_url(&self, doi: &str) -> Result<url::Url> {
        let mut url = url::Url::parse(&self.base).map_err(|e| EngineError::Provider {
            provider: ProviderId::Crossref,
            message: format!("base address: {e}"),
        })?;
        url.path_segments_mut()
            .map_err(|()| EngineError::Provider {
                provider: ProviderId::Crossref,
                message: "base address cannot take a path".into(),
            })?
            .pop_if_empty()
            .push("works")
            .push(doi);
        if let Some(mailto) = &self.mailto {
            url.query_pairs_mut().append_pair("mailto", mailto);
        }
        Ok(url)
    }

    /// Never carries the URL in an error: it holds the DOI asked about.
    async fn get(&self, url: url::Url) -> Result<reqwest::Response> {
        if self.manners.closed_for().is_some() {
            return Err(EngineError::Provider {
                provider: ProviderId::Crossref,
                message: "asked to wait; not asked again yet".into(),
            });
        }
        self.manners.turn(ProviderId::Crossref).await?;
        let resp = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
        {
            if let Some(after) = retry_after(resp.headers()) {
                self.manners.close_for(after);
            }
            return Err(EngineError::Provider {
                provider: ProviderId::Crossref,
                message: format!("HTTP {status}"),
            });
        }
        Ok(resp)
    }
}

#[derive(Deserialize, Debug)]
struct Envelope {
    message: Work,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Work {
    #[serde(rename = "DOI")]
    doi: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    title: Vec<String>,
    subtitle: Vec<String>,
    author: Vec<Person>,
    editor: Vec<Person>,
    #[serde(rename = "container-title")]
    container_title: Vec<String>,
    volume: Option<String>,
    issue: Option<String>,
    page: Option<String>,
    publisher: Option<String>,
    language: Option<String>,
    #[serde(rename = "abstract")]
    summary: Option<String>,
    issued: Option<DateParts>,
    #[serde(rename = "ISBN")]
    isbn: Vec<String>,
    relation: std::collections::BTreeMap<String, Relations>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Person {
    given: Option<String>,
    family: Option<String>,
    name: Option<String>,
}

impl Person {
    fn display(&self) -> Option<String> {
        let part = |p: &Option<String>| p.as_deref().and_then(|v| bounded(v, MAX_NAME_BYTES));
        let joined = match (part(&self.given), part(&self.family)) {
            (Some(g), Some(f)) => format!("{g} {f}"),
            (None, Some(f)) => f,
            (Some(g), None) => g,
            (None, None) => part(&self.name)?,
        };
        Some(joined)
    }

    fn csl(&self) -> Option<serde_json::Value> {
        let mut name = serde_json::Map::new();
        for (key, value) in [("family", &self.family), ("given", &self.given)] {
            if let Some(v) = value.as_deref().and_then(|v| bounded(v, MAX_NAME_BYTES)) {
                name.insert(key.to_string(), v.into());
            }
        }
        if name.is_empty()
            && let Some(n) = self
                .name
                .as_deref()
                .and_then(|v| bounded(v, MAX_NAME_BYTES))
        {
            name.insert("literal".to_string(), n.into());
        }
        (!name.is_empty()).then_some(serde_json::Value::Object(name))
    }
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct DateParts {
    #[serde(rename = "date-parts")]
    parts: Vec<Vec<Option<i64>>>,
}

/// A relation's targets; Crossref writes one or a list.
#[derive(Deserialize, Debug)]
#[serde(untagged)]
enum Relations {
    Many(Vec<Related>),
    One(Related),
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Related {
    #[serde(rename = "id-type")]
    id_type: Option<String>,
    id: Option<String>,
}

/// Relations that name the same work in another form, whose identifier is the item's too.
const SAME_WORK: [&str; 2] = ["has-preprint", "is-preprint-of"];

/// Record types that are a book's, whose ISBNs are the item's own; a chapter's ISBN is its
/// book's and is kept as a detail.
const BOOK_TYPES: [&str; 5] = [
    "book",
    "monograph",
    "edited-book",
    "reference-book",
    "book-set",
];

fn first(v: &[String], max: usize) -> Option<String> {
    v.iter()
        .take(MAX_ALTERNATIVES)
        .find_map(|s| bounded(s, max))
}

fn plain(s: Option<&str>, max: usize) -> Option<String> {
    bounded(s?, max)
}

/// An abstract in JATS markup as plain text: tags dropped, entities read, at most
/// [`MAX_ABSTRACT_BYTES`].
pub(crate) fn plain_abstract(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
        if out.len() > 2 * MAX_ABSTRACT_BYTES {
            break;
        }
    }
    let text = bounded(&crate::xmlscan::unescape(&out), 2 * MAX_ABSTRACT_BYTES)?;
    // JATS often heads the text with a title that is only the word itself.
    let text = match text.split_once(' ') {
        Some((head, rest)) if head.eq_ignore_ascii_case("abstract") => rest.to_string(),
        _ => text,
    };
    let text = bounded(&text, MAX_ABSTRACT_BYTES).unwrap_or_default();
    (!text.is_empty()).then_some(text)
}

/// The identifiers a record's relations name for another form of the same work, at most
/// [`MAX_RELATED`], none of them the record's own.
fn related_of(work: &Work, own: &[(String, String)]) -> Vec<(String, String)> {
    let mut related: Vec<(String, String)> = Vec::new();
    for name in SAME_WORK {
        let named: Vec<&Related> = match work.relation.get(name) {
            Some(Relations::Many(v)) => v.iter().take(MAX_RELATIONS).collect(),
            Some(Relations::One(r)) => vec![r],
            None => Vec::new(),
        };
        for r in named {
            if related.len() >= MAX_RELATED {
                break;
            }
            let Some(id) = r.id.as_deref() else { continue };
            let found = match r.id_type.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("arxiv") => identifiers::normalise_arxiv(id).map(|a| ("arxiv", a)),
                Some("doi") => identifiers::normalise_doi(id)
                    .and_then(|d| identifiers::implied("doi", &d).into_iter().next()),
                _ => None,
            };
            if let Some((scheme, value)) = found {
                let pair = (scheme.to_string(), value);
                if !own.contains(&pair) && !related.contains(&pair) {
                    related.push(pair);
                }
            }
        }
    }
    related
}

fn record_of(work: Work, asked: &str) -> ItemRecord {
    let doi = work
        .doi
        .as_deref()
        .and_then(identifiers::normalise_doi)
        .unwrap_or_else(|| asked.to_string());
    let raw_type = plain(work.kind.as_deref(), MAX_TYPE_BYTES);
    let is_book = raw_type
        .as_deref()
        .is_some_and(|t| BOOK_TYPES.contains(&t.to_ascii_lowercase().as_str()));
    let title =
        first(&work.title, MAX_TITLE_BYTES).map(|t| match first(&work.subtitle, MAX_TITLE_BYTES) {
            Some(sub) if !t.to_lowercase().contains(&sub.to_lowercase()) => {
                bounded(&format!("{t}: {sub}"), MAX_TITLE_BYTES).unwrap_or(t)
            }
            _ => t,
        });
    let year = work
        .issued
        .as_ref()
        .and_then(|d| d.parts.first())
        .and_then(|p| p.first().copied().flatten())
        .filter(|y| (1..=9999).contains(y));
    let isbns: Vec<String> = work
        .isbn
        .iter()
        .take(MAX_ISBNS)
        .filter_map(|i| normalize_isbn(i))
        .collect();
    let mut book = Book {
        title,
        authors: work
            .author
            .iter()
            .take(MAX_AUTHORS)
            .filter_map(Person::display)
            .collect(),
        publisher: plain(work.publisher.as_deref(), MAX_DETAIL_BYTES),
        publish_year: year,
        language: plain(work.language.as_deref(), MAX_TYPE_BYTES).map(|l| normalize_language(&l)),
        description: work.summary.as_deref().and_then(plain_abstract),
        kind: raw_type
            .as_deref()
            .and_then(crate::kinds::from_type)
            .map(str::to_string),
        ..Default::default()
    };
    let mut fields: Vec<(String, String)> = Vec::new();
    if is_book {
        book.isbn_13 = isbns.iter().find(|i| i.len() == 13).cloned();
        book.isbn_10 = isbns.iter().find(|i| i.len() == 10).cloned();
    } else if let Some(isbn) = isbns.first() {
        // CSL's `ISBN` of a chapter is its book's: the number a citation of the chapter gives.
        fields.push(("ISBN".into(), isbn.clone()));
    }
    for (name, value) in [
        (
            "container-title",
            first(&work.container_title, MAX_DETAIL_BYTES),
        ),
        ("volume", plain(work.volume.as_deref(), MAX_NUMBER_BYTES)),
        ("issue", plain(work.issue.as_deref(), MAX_NUMBER_BYTES)),
        ("page", plain(work.page.as_deref(), MAX_NUMBER_BYTES)),
        (
            "type",
            raw_type
                .as_deref()
                .and_then(crate::kinds::csl_type)
                .map(str::to_string),
        ),
        ("crossref-type", raw_type.clone()),
    ] {
        if let Some(value) = value {
            fields.push((name.into(), value));
        }
    }
    let mut editors: Vec<serde_json::Value> = Vec::new();
    let mut editors_bytes = 0;
    for editor in work.editor.iter().take(MAX_EDITORS).filter_map(Person::csl) {
        editors_bytes += editor.to_string().len() + 1;
        if editors_bytes > MAX_EDITORS_BYTES {
            break;
        }
        editors.push(editor);
    }
    if !editors.is_empty()
        && let Ok(text) = serde_json::to_string(&editors)
    {
        fields.push(("editor".into(), text));
    }

    let mut own: Vec<(String, String)> = vec![("doi".into(), doi.clone())];
    if asked != doi {
        own.push(("doi".into(), asked.to_string()));
    }
    let related = related_of(&work, &own);
    ItemRecord::of(
        ProviderId::Crossref,
        format!("doi:{doi}"),
        book,
        fields,
        own,
    )
    .with_related(related)
}

#[async_trait]
impl MetadataProvider for CrossrefProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Crossref
    }

    async fn search(&self, _req: &SearchRequest) -> Result<Vec<ProviderBook>> {
        Ok(Vec::new())
    }

    async fn by_isbn(&self, _isbn: &str) -> Result<Option<ProviderBook>> {
        Ok(None)
    }

    fn manners(&self) -> Option<&Manners> {
        Some(&self.manners)
    }

    async fn by_doi(&self, doi: &str) -> Result<Option<ItemRecord>> {
        let Some(doi) = identifiers::normalise_doi(doi) else {
            return Ok(None);
        };
        let resp = self.get(self.work_url(&doi)?).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        let text = body_capped(resp, MAX_WORK_BYTES, ProviderId::Crossref).await?;
        let envelope: Envelope =
            serde_json::from_str(&text).map_err(|e| EngineError::Provider {
                provider: ProviderId::Crossref,
                message: format!("work decode: {e}"),
            })?;
        let record = record_of(envelope.message, &doi);
        if record.book.title.is_none() {
            return Ok(None);
        }
        Ok(Some(record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn provider(server: &MockServer) -> CrossrefProvider {
        CrossrefProvider::with_base(Client::builder().no_proxy().build().unwrap(), server.uri())
            .with_manners(Arc::new(Manners::unlimited()))
    }

    /// The shape of a journal article as the REST API answers it, written by hand.
    const ARTICLE: &str = r#"{
      "status": "ok", "message-type": "work", "message-version": "1.0.0",
      "message": {
        "DOI": "10.5555/MIDDLEMARCH.1871", "type": "journal-article",
        "title": ["Provincial life in Middlemarch"], "subtitle": [],
        "author": [
          {"given": "Dorothea", "family": "Brooke", "sequence": "first", "affiliation": []},
          {"given": "Tertius", "family": "Lydgate", "sequence": "additional", "affiliation": []}
        ],
        "container-title": ["Journal of Provincial Studies"],
        "volume": "12", "issue": "3", "page": "45-67",
        "publisher": "Example Press", "language": "en",
        "abstract": "<jats:title>Abstract</jats:title><jats:p>A study of &amp; a town.</jats:p>",
        "issued": {"date-parts": [[1871, 12]]},
        "relation": {"has-preprint": [{"id-type": "doi", "id": "10.48550/arXiv.2401.00001", "asserted-by": "object"}]}
      }
    }"#;

    #[tokio::test]
    async fn a_journal_article_is_a_paper_with_its_details_and_identifiers() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/10.5555%2Fmiddlemarch.1871"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ARTICLE))
            .expect(1)
            .mount(&server)
            .await;
        let r = provider(&server)
            .by_doi("https://doi.org/10.5555/Middlemarch.1871")
            .await
            .unwrap()
            .expect("a record");
        assert_eq!(r.key, "doi:10.5555/middlemarch.1871");
        assert_eq!(
            r.book.title.as_deref(),
            Some("Provincial life in Middlemarch")
        );
        assert_eq!(r.book.authors, ["Dorothea Brooke", "Tertius Lydgate"]);
        assert_eq!(r.book.publish_year, Some(1871));
        assert_eq!(r.book.first_published, None);
        assert_eq!(r.book.kind.as_deref(), Some("paper"));
        assert_eq!(r.book.language.as_deref(), Some("en"));
        assert_eq!(r.book.description.as_deref(), Some("A study of & a town."));
        assert_eq!(r.book.isbn_13, None);
        assert_eq!(
            r.fields,
            [
                (
                    "container-title".to_string(),
                    "Journal of Provincial Studies".to_string()
                ),
                ("volume".into(), "12".into()),
                ("issue".into(), "3".into()),
                ("page".into(), "45-67".into()),
                ("type".into(), "article-journal".into()),
                ("crossref-type".into(), "journal-article".into()),
            ]
        );
        assert_eq!(
            r.identifiers,
            [("doi".to_string(), "10.5555/middlemarch.1871".to_string())]
        );
        assert_eq!(
            r.related,
            [("arxiv".to_string(), "2401.00001".to_string())],
            "named only by a relation"
        );
        assert!(r.claims.iter().all(|c| c.provider == ProviderId::Crossref));
        assert!(r.claims.iter().any(|c| c.field == "kind"));
    }

    #[test]
    fn a_book_chapter_keeps_its_books_isbn_as_a_detail() {
        let work: Work = serde_json::from_str(
            r#"{"DOI": "10.5555/chapter.7", "type": "book-chapter",
                "title": ["Old Leaves"], "container-title": ["Studies of Middlemarch"],
                "editor": [{"given": "Mary", "family": "Garth"}],
                "page": "101-120", "ISBN": ["978-1-900000-17-8"],
                "issued": {"date-parts": [[2001]]}}"#,
        )
        .unwrap();
        let r = record_of(work, "10.5555/chapter.7");
        assert_eq!(r.book.kind.as_deref(), Some("chapter"));
        assert_eq!(
            (r.book.isbn_10.clone(), r.book.isbn_13.clone()),
            (None, None)
        );
        assert!(r.fields.contains(&("ISBN".into(), "9781900000178".into())));
        assert!(r.fields.contains(&(
            "editor".into(),
            r#"[{"family":"Garth","given":"Mary"}]"#.into()
        )));
        assert!(
            r.fields
                .contains(&("container-title".into(), "Studies of Middlemarch".into()))
        );
    }

    #[test]
    fn a_monograph_carries_its_isbns_as_the_books() {
        let work: Work = serde_json::from_str(
            r#"{"DOI": "10.5555/monograph.1", "type": "monograph",
                "title": ["Middlemarch"], "subtitle": ["A Study of Provincial Life"],
                "author": [{"name": "The Middlemarch Society"}],
                "ISBN": ["1900000172", "9781900000178"],
                "issued": {"date-parts": [[2020, 1, 1]]}}"#,
        )
        .unwrap();
        let r = record_of(work, "10.5555/monograph.1");
        assert_eq!(r.book.kind.as_deref(), Some("book"));
        assert_eq!(
            r.book.title.as_deref(),
            Some("Middlemarch: A Study of Provincial Life")
        );
        assert_eq!(r.book.authors, ["The Middlemarch Society"]);
        assert_eq!(r.book.isbn_13.as_deref(), Some("9781900000178"));
        assert_eq!(r.book.isbn_10.as_deref(), Some("1900000172"));
        assert!(!r.fields.iter().any(|(f, _)| f == "ISBN"));
    }

    #[test]
    fn a_posted_preprint_is_a_paper_and_names_its_arxiv_id() {
        let work: Work = serde_json::from_str(
            r#"{"DOI": "10.5555/preprint.2", "type": "posted-content", "subtype": "preprint",
                "title": ["Notes towards Middlemarch"],
                "relation": {"is-preprint-of": {"id-type": "arxiv", "id": "arXiv:2401.00002v3"}},
                "issued": {"date-parts": [[2024, 1]]}}"#,
        )
        .unwrap();
        let r = record_of(work, "10.5555/preprint.2");
        assert_eq!(r.book.kind.as_deref(), Some("paper"));
        assert!(r.fields.contains(&("type".into(), "article".into())));
        assert!(
            r.fields
                .contains(&("crossref-type".into(), "posted-content".into()))
        );
        assert_eq!(
            r.identifiers,
            [("doi".to_string(), "10.5555/preprint.2".to_string())]
        );
        assert_eq!(r.related, [("arxiv".to_string(), "2401.00002".to_string())]);
    }

    /// A record is cut to what the library holds at the edge: a long abstract, thousands of
    /// authors, hundreds of relations, control characters.
    #[test]
    fn a_record_is_bounded_where_it_is_read() {
        let authors: Vec<serde_json::Value> = (0..10_000)
            .map(|i| serde_json::json!({"given": format!("Author\u{0}{i}"), "family": "Vincy"}))
            .collect();
        let relations: Vec<serde_json::Value> = (0..500)
            .map(|i| serde_json::json!({"id-type": "arxiv", "id": format!("2401.{:05}", i + 1)}))
            .collect();
        let work: Work = serde_json::from_value(serde_json::json!({
            "DOI": "10.5555/big.1", "type": "journal-article",
            "title": [format!("Middle\u{7}march {}", "t".repeat(50_000))],
            "abstract": format!("<jats:p>{}</jats:p>", "word ".repeat(100_000)),
            "author": authors,
            "editor": (0..1000)
                .map(|_| serde_json::json!({"family": "e".repeat(5000), "given": "g".repeat(5000)}))
                .collect::<Vec<_>>(),
            "page": "1".repeat(10_000),
            "relation": {"has-preprint": relations},
        }))
        .unwrap();
        let r = record_of(work, "10.5555/big.1");
        assert!(r.book.title.as_ref().unwrap().len() <= MAX_TITLE_BYTES);
        assert!(r.book.title.as_ref().unwrap().starts_with("Middle march"));
        assert!(r.book.description.as_ref().unwrap().len() <= MAX_ABSTRACT_BYTES);
        assert_eq!(r.book.authors.len(), MAX_AUTHORS);
        assert_eq!(r.book.authors[0], "Author 0 Vincy");
        assert_eq!(r.related.len(), MAX_RELATED);
        assert_eq!(r.identifiers.len(), 1);
        for (field, value) in &r.fields {
            assert!(value.len() <= 16 * 1024, "{field}: {}", value.len());
        }
        let page = r.fields.iter().find(|(f, _)| f == "page").unwrap();
        assert_eq!(page.1.len(), MAX_NUMBER_BYTES);
        let editors = r.fields.iter().find(|(f, _)| f == "editor").unwrap();
        assert!(editors.1.len() <= MAX_EDITORS_BYTES, "{}", editors.1.len());
    }

    #[tokio::test]
    async fn a_doi_crossref_does_not_know_is_no_record() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_body_string("Resource not found."))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            provider(&server)
                .by_doi("10.5555/nothing")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_429_or_503_closes_it_for_the_time_asked_and_no_doi_leaks() {
        for status in [429, 503] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(status).insert_header("Retry-After", "7"))
                .expect(1)
                .mount(&server)
                .await;
            let cr = provider(&server);
            let err = cr
                .by_doi("10.5555/private.doi")
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(&status.to_string()), "{err}");
            assert!(!err.contains("private") && !err.contains("works"), "{err}");
            let left = cr.manners().and_then(Manners::closed_for).expect("closed");
            assert!(left <= std::time::Duration::from_secs(7) && left.as_secs() >= 6);
            let again = cr
                .by_doi("10.5555/private.doi")
                .await
                .unwrap_err()
                .to_string();
            assert!(!again.contains("private"), "{again}");
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn a_body_that_is_not_a_work_is_a_provider_error_without_the_doi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"message\": [1, 2"))
            .mount(&server)
            .await;
        let err = provider(&server)
            .by_doi("10.5555/private.doi")
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EngineError::Provider {
                provider: ProviderId::Crossref,
                ..
            }
        ));
        assert!(!err.to_string().contains("private"), "{err}");
    }

    #[tokio::test]
    async fn a_failed_connection_carries_no_url() {
        let cr = CrossrefProvider::with_base(
            Client::builder().no_proxy().build().unwrap(),
            "http://127.0.0.1:9",
        );
        let err = cr
            .by_doi("10.5555/private.doi")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains("private") && !err.contains("127.0.0.1"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_contact_address_goes_only_where_one_was_given() {
        let server = MockServer::start().await;
        let cr = provider(&server);
        assert!(cr.work_url("10.5555/x").unwrap().query().is_none());
        let cr = cr.with_mailto(Some("reader@example.org".into()));
        assert_eq!(
            cr.work_url("10.5555/x").unwrap().query(),
            Some("mailto=reader%40example.org")
        );
    }
}
