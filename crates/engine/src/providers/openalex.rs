//! OpenAlex, asked for one work by its DOI or arXiv id when the identifier's owner has no record
//! of it. It answers nothing else: a search finds nothing here.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::{Client, ClientBuilder};
use serde::{Deserialize, Deserializer};

use super::{
    ItemRecord, Manners, MetadataProvider, ProviderBook, ProviderId, SearchRequest, body_capped,
    bounded, normalize_language, retry_after,
};
use crate::book::Book;
use crate::error::{EngineError, Result};
use crate::identifiers;

const DEFAULT_BASE: &str = "https://api.openalex.org";

/// Largest answer read; a work with thousands of authors and references is a few megabytes.
const MAX_WORK_BYTES: usize = 8 * 1024 * 1024;
/// Longest abstract kept, in bytes; a longer one is cut at a word.
const MAX_ABSTRACT_BYTES: usize = 16 * 1024;
/// Most words of an abstract placed; a word at a later position is dropped.
const MAX_ABSTRACT_WORDS: usize = 4096;
/// Most distinct words read from an abstract's index.
const MAX_INDEX_WORDS: usize = 8192;
/// Most authors read from one record; a consortium paper's thousands are cut here.
const MAX_AUTHORS: usize = 200;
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
/// Longest OpenAlex work id kept as a record's key.
const MAX_WORK_ID_BYTES: usize = 32;
/// How long a 429 that does not say how long to wait closes the provider. Long enough that a
/// batch of lookups stops asking (one request a minute instead of ten a second) and short
/// enough that a limit per second has long cleared; what was asked waits as pending meanwhile.
const CLOSED_WITHOUT_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
/// Redirects followed, all within the API's own host.
const MAX_REDIRECTS: usize = 5;

pub struct OpenAlexProvider {
    client: Client,
    base: String,
    manners: Arc<Manners>,
}

/// What a work was asked by: its value goes in the address and becomes the record's own.
enum Asked<'a> {
    Doi(&'a str),
    Arxiv(&'a str),
}

impl Asked<'_> {
    fn scheme(&self) -> &'static str {
        match self {
            Asked::Doi(_) => "doi",
            Asked::Arxiv(_) => "arxiv",
        }
    }

    fn value(&self) -> &str {
        match self {
            Asked::Doi(v) | Asked::Arxiv(v) => v,
        }
    }
}

impl OpenAlexProvider {
    pub fn new() -> Result<Self> {
        Self::with_base(
            Client::builder().user_agent(concat!("bookmole/", env!("CARGO_PKG_VERSION"))),
            DEFAULT_BASE,
        )
    }

    /// Builds its own client from `client`: a redirect is followed only within the API's own
    /// scheme, host and port, and no request carries a `Referer`, which would name the work
    /// asked about to wherever it went.
    pub fn with_base(client: ClientBuilder, base: impl Into<String>) -> Result<Self> {
        let base = base.into().trim_end_matches('/').to_string();
        let home = url::Url::parse(&base).ok().map(|u| origin_of(&u));
        let redirects = reqwest::redirect::Policy::custom(move |attempt| {
            let home_again = home
                .as_ref()
                .is_some_and(|home| *home == origin_of(attempt.url()));
            if home_again && attempt.previous().len() <= MAX_REDIRECTS {
                attempt.follow()
            } else {
                attempt.stop()
            }
        });
        let client = client
            .redirect(redirects)
            .referer(false)
            .build()
            .map_err(reqwest::Error::without_url)?;
        Ok(OpenAlexProvider {
            client,
            base,
            manners: Arc::new(Manners::openalex()),
        })
    }

    pub fn with_manners(mut self, manners: Arc<Manners>) -> Self {
        self.manners = manners;
        self
    }

    fn work_url(&self, asked: &Asked<'_>) -> Result<url::Url> {
        let mut url = url::Url::parse(&self.base).map_err(|e| EngineError::Provider {
            provider: ProviderId::OpenAlex,
            message: format!("base address: {e}"),
        })?;
        url.path_segments_mut()
            .map_err(|()| EngineError::Provider {
                provider: ProviderId::OpenAlex,
                message: "base address cannot take a path".into(),
            })?
            .pop_if_empty()
            .push("works")
            .push(&format!("{}:{}", asked.scheme(), asked.value()));
        Ok(url)
    }

    /// Never carries the URL in an error: it holds the identifier asked about.
    async fn get(&self, url: url::Url) -> Result<reqwest::Response> {
        if self.manners.closed_for().is_some() {
            return Err(EngineError::Provider {
                provider: ProviderId::OpenAlex,
                message: "asked to wait; not asked again yet".into(),
            });
        }
        self.manners.turn(ProviderId::OpenAlex).await?;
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
            match retry_after(resp.headers()) {
                Some(after) => self.manners.close_for(after),
                None if status == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                    self.manners.close_for(CLOSED_WITHOUT_RETRY_AFTER);
                }
                None => {}
            }
            return Err(EngineError::Provider {
                provider: ProviderId::OpenAlex,
                message: format!("HTTP {status}"),
            });
        }
        if status.is_redirection() {
            return Err(EngineError::Provider {
                provider: ProviderId::OpenAlex,
                message: format!("HTTP {status}: sent away from the API; not followed"),
            });
        }
        Ok(resp)
    }

    /// `Ok(None)` only where OpenAlex says it has no such work (404). An answer that is not a
    /// work, or a work with no title, is an error, so the identifier is asked again later
    /// rather than taken as unknown for good.
    async fn work(&self, asked: Asked<'_>) -> Result<Option<ItemRecord>> {
        let resp = self.get(self.work_url(&asked)?).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        let text = body_capped(resp, MAX_WORK_BYTES, ProviderId::OpenAlex).await?;
        let malformed = |why: String| EngineError::Provider {
            provider: ProviderId::OpenAlex,
            message: format!("work decode: {why}"),
        };
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| malformed(e.to_string()))?;
        if !value.is_object() {
            return Err(malformed("the answer is not a work".into()));
        }
        let work = Work::deserialize(value).map_err(|e| malformed(e.to_string()))?;
        let record = record_of(work, &asked);
        if record.book.title.is_none() {
            return Err(malformed("the work has no title".into()));
        }
        Ok(Some(record))
    }
}

/// The scheme, host and port of an address: a redirect is followed only to the API's own.
fn origin_of(url: &url::Url) -> (String, Option<String>, Option<u16>) {
    (
        url.scheme().to_string(),
        url.host_str().map(str::to_string),
        url.port_or_known_default(),
    )
}

/// A field read as its type where it is one, else left out: one field of an unexpected shape
/// (a year as text, a volume as a number) costs that field, not the record.
fn lenient<'de, D, T>(d: D) -> std::result::Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// A list read item by item as [`lenient`] reads a field; `null` or anything not a list is
/// none.
fn lenient_list<'de, D, T>(d: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect(),
        _ => Vec::new(),
    })
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Work {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    doi: Option<String>,
    #[serde(deserialize_with = "lenient")]
    title: Option<String>,
    #[serde(deserialize_with = "lenient")]
    display_name: Option<String>,
    #[serde(deserialize_with = "lenient")]
    publication_year: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    language: Option<String>,
    #[serde(rename = "type", deserialize_with = "lenient")]
    kind: Option<String>,
    #[serde(deserialize_with = "lenient_list")]
    authorships: Vec<Authorship>,
    #[serde(deserialize_with = "lenient")]
    primary_location: Option<Location>,
    #[serde(deserialize_with = "lenient")]
    biblio: Option<Biblio>,
    #[serde(deserialize_with = "lenient")]
    abstract_inverted_index: Option<BTreeMap<String, Vec<i64>>>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Authorship {
    #[serde(deserialize_with = "lenient")]
    author: Option<Author>,
    #[serde(deserialize_with = "lenient")]
    raw_author_name: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Author {
    #[serde(deserialize_with = "lenient")]
    display_name: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Location {
    #[serde(deserialize_with = "lenient")]
    source: Option<Venue>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Venue {
    #[serde(deserialize_with = "lenient")]
    display_name: Option<String>,
    #[serde(deserialize_with = "lenient")]
    host_organization_name: Option<String>,
    #[serde(rename = "type", deserialize_with = "lenient")]
    kind: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(default)]
struct Biblio {
    #[serde(deserialize_with = "lenient")]
    volume: Option<String>,
    #[serde(deserialize_with = "lenient")]
    issue: Option<String>,
    #[serde(deserialize_with = "lenient")]
    first_page: Option<String>,
    #[serde(deserialize_with = "lenient")]
    last_page: Option<String>,
}

/// Venues a work is published in, whose name is its container title. A repository (arXiv, a
/// university's) holds a copy and is not one.
const PUBLISHING_VENUES: [&str; 3] = ["journal", "conference", "book series"];

fn plain(s: Option<&str>, max: usize) -> Option<String> {
    bounded(s?, max)
}

/// An abstract from OpenAlex's index of each word's positions, at most [`MAX_ABSTRACT_BYTES`].
fn abstract_of(index: &BTreeMap<String, Vec<i64>>) -> Option<String> {
    let mut placed: Vec<Option<&str>> = Vec::new();
    for (word, positions) in index.iter().take(MAX_INDEX_WORDS) {
        for &p in positions.iter().take(MAX_ABSTRACT_WORDS) {
            let Some(p) = usize::try_from(p).ok().filter(|p| *p < MAX_ABSTRACT_WORDS) else {
                continue;
            };
            if placed.len() <= p {
                placed.resize(p + 1, None);
            }
            if let Some(slot) = placed.get_mut(p) {
                *slot = Some(word.as_str());
            }
        }
    }
    let mut text = String::new();
    for word in placed.into_iter().flatten() {
        if text.len() > MAX_ABSTRACT_BYTES {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(word);
    }
    bounded(&text, MAX_ABSTRACT_BYTES)
}

/// The kind and CSL type of an OpenAlex work type. An article's CSL type is its venue's: a
/// journal's or a conference's.
fn types_of(
    kind: Option<&str>,
    venue: Option<&str>,
) -> (Option<&'static str>, Option<&'static str>) {
    let Some(t) = plain(kind, MAX_TYPE_BYTES).map(|t| t.to_ascii_lowercase()) else {
        return (None, None);
    };
    let in_venue = match venue {
        Some("journal") => Some("article-journal"),
        Some("conference") => Some("paper-conference"),
        _ => None,
    };
    match t.as_str() {
        "article" | "review" | "data-paper" | "software-paper" => (Some("paper"), in_venue),
        "letter" | "editorial" => (None, in_venue),
        "conference-paper" => (Some("paper"), Some("paper-conference")),
        "preprint" => (Some("paper"), Some("article")),
        "book" | "book-chapter" | "dissertation" | "report" | "dataset" | "standard"
        | "reference-entry" | "peer-review" => {
            (crate::kinds::from_type(&t), crate::kinds::csl_type(&t))
        }
        _ => (None, None),
    }
}

/// The work's id at OpenAlex (`W` and digits), from the address it is given as.
fn work_id(id: Option<&str>) -> Option<String> {
    let id = id?.trim().rsplit('/').next()?;
    let digits = id.strip_prefix(['W', 'w'])?;
    (id.len() <= MAX_WORK_ID_BYTES
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("W{digits}"))
}

fn record_of(work: Work, asked: &Asked<'_>) -> ItemRecord {
    let title = plain(work.title.as_deref(), MAX_TITLE_BYTES)
        .or_else(|| plain(work.display_name.as_deref(), MAX_TITLE_BYTES));
    let venue = work
        .primary_location
        .as_ref()
        .and_then(|l| l.source.as_ref());
    let venue_kind = venue
        .and_then(|v| plain(v.kind.as_deref(), MAX_TYPE_BYTES))
        .map(|k| k.to_ascii_lowercase());
    let published_in = venue.filter(|_| {
        venue_kind
            .as_deref()
            .is_some_and(|k| PUBLISHING_VENUES.contains(&k))
    });
    let (kind, csl) = types_of(work.kind.as_deref(), venue_kind.as_deref());
    let book = Book {
        title,
        authors: work
            .authorships
            .iter()
            .take(MAX_AUTHORS)
            .filter_map(|a| {
                plain(
                    a.author.as_ref().and_then(|p| p.display_name.as_deref()),
                    MAX_NAME_BYTES,
                )
                .or_else(|| plain(a.raw_author_name.as_deref(), MAX_NAME_BYTES))
            })
            .collect(),
        publisher: published_in
            .and_then(|v| plain(v.host_organization_name.as_deref(), MAX_DETAIL_BYTES)),
        publish_year: work.publication_year.filter(|y| (1..=9999).contains(y)),
        language: plain(work.language.as_deref(), MAX_TYPE_BYTES).map(|l| normalize_language(&l)),
        description: work.abstract_inverted_index.as_ref().and_then(abstract_of),
        kind: kind.map(str::to_string),
        ..Default::default()
    };

    let biblio = work.biblio.as_ref();
    let number = |f: fn(&Biblio) -> Option<&String>| {
        plain(biblio.and_then(f).map(String::as_str), MAX_NUMBER_BYTES)
    };
    let page = match (
        number(|b| b.first_page.as_ref()),
        number(|b| b.last_page.as_ref()),
    ) {
        (Some(first), Some(last)) if first != last => Some(format!("{first}-{last}")),
        (Some(first), _) => Some(first),
        (None, _) => None,
    };
    let mut fields: Vec<(String, String)> = Vec::new();
    for (name, value) in [
        (
            "container-title",
            published_in.and_then(|v| plain(v.display_name.as_deref(), MAX_DETAIL_BYTES)),
        ),
        ("volume", number(|b| b.volume.as_ref())),
        ("issue", number(|b| b.issue.as_ref())),
        ("page", page),
        ("type", csl.map(str::to_string)),
    ] {
        if let Some(value) = value {
            fields.push((name.into(), value));
        }
    }

    let own = vec![(asked.scheme().to_string(), asked.value().to_string())];
    // OpenAlex makes a preprint and its published version one work under one DOI: a DOI other
    // than the one asked names another form of the work, not this record.
    let mut related: Vec<(String, String)> = Vec::new();
    if let Some(doi) = work.doi.as_deref().and_then(identifiers::normalise_doi) {
        let mut named = vec![("doi".to_string(), doi.clone())];
        named.extend(
            identifiers::implied("doi", &doi)
                .into_iter()
                .map(|(s, v)| (s.to_string(), v)),
        );
        if !named.iter().any(|n| own.contains(n)) {
            related.push(("doi".into(), doi));
        }
    }
    let key = match work_id(work.id.as_deref()) {
        Some(id) => format!("openalex:{id}"),
        None => format!("{}:{}", asked.scheme(), asked.value()),
    };
    ItemRecord::of(ProviderId::OpenAlex, key, book, fields, own).with_related(related)
}

#[async_trait]
impl MetadataProvider for OpenAlexProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAlex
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
        self.work(Asked::Doi(&doi)).await
    }

    async fn by_arxiv(&self, arxiv: &str) -> Result<Option<ItemRecord>> {
        let Some(id) = identifiers::normalise_arxiv(arxiv) else {
            return Ok(None);
        };
        self.work(Asked::Arxiv(&id)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn provider(server: &MockServer) -> OpenAlexProvider {
        OpenAlexProvider::with_base(Client::builder().no_proxy(), server.uri())
            .unwrap()
            .with_manners(Arc::new(Manners::unlimited()))
    }

    /// The shape of a journal article as the API answers it, written by hand and cut to what is
    /// read, with one field it does not read.
    const ARTICLE: &str = r#"{
      "id": "https://openalex.org/W2741809807",
      "doi": "https://doi.org/10.5555/MIDDLEMARCH.1871",
      "title": "Provincial life in Middlemarch",
      "display_name": "Provincial life in Middlemarch",
      "publication_year": 1871,
      "language": "en",
      "type": "article",
      "authorships": [
        {"author_position": "first", "author": {"id": "https://openalex.org/A1", "display_name": "Dorothea Brooke"}, "raw_author_name": "D. Brooke"},
        {"author_position": "last", "author": {"id": null, "display_name": null}, "raw_author_name": "Tertius Lydgate"}
      ],
      "primary_location": {
        "is_oa": true,
        "source": {"display_name": "Journal of Provincial Studies", "host_organization_name": "Example Press", "type": "journal"}
      },
      "biblio": {"volume": "12", "issue": "3", "first_page": "45", "last_page": "67"},
      "abstract_inverted_index": {"A": [0], "study": [1], "of": [2, 6], "a": [3], "town": [4], "and": [5], "its": [7], "doctor.": [8], "town.": []},
      "referenced_works": ["https://openalex.org/W1"]
    }"#;

    #[tokio::test]
    async fn a_journal_article_is_a_paper_with_its_details_and_its_abstract() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Fmiddlemarch.1871"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ARTICLE))
            .expect(1)
            .mount(&server)
            .await;
        let r = provider(&server)
            .by_doi("https://doi.org/10.5555/MIDDLEMARCH.1871")
            .await
            .unwrap()
            .expect("a record");
        assert_eq!(r.provider, ProviderId::OpenAlex);
        assert_eq!(r.key, "openalex:W2741809807");
        assert_eq!(
            r.book.title.as_deref(),
            Some("Provincial life in Middlemarch")
        );
        assert_eq!(r.book.authors, ["Dorothea Brooke", "Tertius Lydgate"]);
        assert_eq!(r.book.publisher.as_deref(), Some("Example Press"));
        assert_eq!(r.book.publish_year, Some(1871));
        assert_eq!(r.book.language.as_deref(), Some("en"));
        assert_eq!(r.book.kind.as_deref(), Some("paper"));
        assert_eq!(
            r.book.description.as_deref(),
            Some("A study of a town and of its doctor.")
        );
        let field = |n: &str| {
            r.fields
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
        assert_eq!(
            r.identifiers,
            [("doi".to_string(), "10.5555/middlemarch.1871".to_string())]
        );
        assert!(r.related.is_empty(), "{:?}", r.related);
        assert!(r.claims.iter().all(|c| c.provider == ProviderId::OpenAlex));
    }

    #[tokio::test]
    async fn an_arxiv_id_is_asked_as_one_and_the_published_doi_is_only_related() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/arxiv:2401.00001"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"id": "https://openalex.org/W7", "doi": "https://doi.org/10.5555/published",
                    "title": "Provincial life in Middlemarch", "type": "preprint",
                    "primary_location": {"source": {"display_name": "arXiv (Cornell University)",
                      "host_organization_name": "Cornell University", "type": "repository"}},
                    "authorships": null, "biblio": null, "abstract_inverted_index": null}"#,
            ))
            .mount(&server)
            .await;
        let r = provider(&server)
            .by_arxiv("arXiv:2401.00001v2")
            .await
            .unwrap()
            .expect("a record");
        assert_eq!(r.key, "openalex:W7");
        assert_eq!(
            r.identifiers,
            [("arxiv".to_string(), "2401.00001".to_string())]
        );
        assert_eq!(
            r.related,
            [("doi".to_string(), "10.5555/published".to_string())]
        );
        assert_eq!(r.book.kind.as_deref(), Some("paper"));
        assert_eq!(r.book.publisher, None, "a repository publishes nothing");
        assert!(
            !r.fields.iter().any(|(k, _)| k == "container-title"),
            "{:?}",
            r.fields
        );
        assert!(r.fields.contains(&("type".into(), "article".into())));
        assert!(r.book.authors.is_empty());
    }

    #[test]
    fn each_type_is_a_kind_and_a_csl_type_and_an_article_s_is_its_venue_s() {
        for (t, venue, want) in [
            (
                "article",
                Some("journal"),
                (Some("paper"), Some("article-journal")),
            ),
            (
                "article",
                Some("conference"),
                (Some("paper"), Some("paper-conference")),
            ),
            ("article", Some("repository"), (Some("paper"), None)),
            (
                "Review",
                Some("journal"),
                (Some("paper"), Some("article-journal")),
            ),
            ("letter", Some("journal"), (None, Some("article-journal"))),
            (
                "conference-paper",
                None,
                (Some("paper"), Some("paper-conference")),
            ),
            (
                "preprint",
                Some("repository"),
                (Some("paper"), Some("article")),
            ),
            ("book", None, (Some("book"), Some("book"))),
            ("book-chapter", None, (Some("chapter"), Some("chapter"))),
            ("dissertation", None, (Some("thesis"), Some("thesis"))),
            ("report", None, (Some("report"), Some("report"))),
            ("dataset", None, (None, Some("dataset"))),
            ("peer-review", None, (None, Some("review"))),
            ("paratext", Some("journal"), (None, None)),
            ("posted-content", None, (None, None)),
            ("", None, (None, None)),
        ] {
            assert_eq!(types_of(Some(t), venue), want, "{t} in {venue:?}");
        }
        assert_eq!(types_of(None, Some("journal")), (None, None));
    }

    #[test]
    fn an_abstract_is_bounded_where_it_is_read() {
        let mut index: BTreeMap<String, Vec<i64>> = BTreeMap::new();
        index.insert("far".into(), vec![-1, i64::MAX, MAX_ABSTRACT_WORDS as i64]);
        index.insert("word".into(), (0..20_000).collect());
        let text = abstract_of(&index).unwrap();
        assert!(!text.contains("far"));
        assert!(text.len() <= MAX_ABSTRACT_BYTES, "{}", text.len());
        assert_eq!(abstract_of(&BTreeMap::new()), None);

        let many: BTreeMap<String, Vec<i64>> = (0..MAX_INDEX_WORDS as i64 + 10)
            .map(|i| (format!("w{i:06}"), vec![i]))
            .collect();
        let text = abstract_of(&many).unwrap();
        assert!(text.len() <= MAX_ABSTRACT_BYTES);
    }

    #[test]
    fn a_work_id_is_its_letter_and_digits_or_nothing() {
        assert_eq!(
            work_id(Some("https://openalex.org/W2741809807")).as_deref(),
            Some("W2741809807")
        );
        assert_eq!(work_id(Some("w12")).as_deref(), Some("W12"));
        for bad in [
            "",
            "W",
            "A123",
            "W12x",
            "https://openalex.org/",
            &"W1".repeat(20),
        ] {
            assert_eq!(work_id(Some(bad)), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_record_with_no_id_is_kept_under_what_it_was_asked_by() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Fa"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"display_name": "Middlemarch"}"#),
            )
            .mount(&server)
            .await;
        let r = provider(&server)
            .by_doi("10.5555/a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.key, "doi:10.5555/a");
        assert_eq!(r.book.title.as_deref(), Some("Middlemarch"));
    }

    #[tokio::test]
    async fn only_a_work_it_says_it_does_not_know_is_no_record() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let p = provider(&server);
        assert!(p.by_doi("10.5555/unknown").await.unwrap().is_none());
        assert!(p.by_arxiv("2401.99999").await.unwrap().is_none());
        assert!(p.by_doi("not a doi").await.unwrap().is_none());
    }

    /// An answer that is not a work, or a work with no title, says nothing about whether
    /// OpenAlex knows the identifier: it is a failure, asked again later, never "no record".
    #[tokio::test]
    async fn an_answer_that_is_not_a_titled_work_is_a_failure_not_no_record() {
        for body in [
            "[]",
            "null",
            r#""a work""#,
            r#"{"id": "https://openalex.org/W1", "title": null}"#,
            r#"{"title": "   ", "display_name": null}"#,
            r#"{"title": 5}"#,
            "{}",
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;
            let e = provider(&server).by_doi("10.5555/odd").await.unwrap_err();
            assert!(
                matches!(
                    &e,
                    EngineError::Provider {
                        provider: ProviderId::OpenAlex,
                        ..
                    }
                ),
                "{body}: {e:?}"
            );
            assert!(!e.to_string().contains("10.5555"), "{e}");
        }
    }

    /// One field of a shape OpenAlex does not usually write costs that field, not the record.
    #[tokio::test]
    async fn a_field_of_the_wrong_shape_is_left_out_and_the_rest_kept() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"title": "Provincial life in Middlemarch", "publication_year": "1871",
                    "language": 7, "type": "article",
                    "authorships": [{"author": {"display_name": "Dorothea Brooke"}}, "Lydgate",
                                    {"author": "Casaubon", "raw_author_name": "E. Casaubon"},
                                    {"author": {"display_name": 3}, "raw_author_name": "T. Lydgate"}],
                    "primary_location": {"source": {"display_name": "Journal of Provincial Studies",
                                                    "type": "journal", "host_organization_name": ["x"]}},
                    "biblio": {"volume": 12, "issue": "3", "first_page": "45", "last_page": 67.5},
                    "abstract_inverted_index": {"A": [0.0], "study": [1]}}"#,
            ))
            .mount(&server)
            .await;
        let r = provider(&server)
            .by_doi("10.5555/odd")
            .await
            .unwrap()
            .expect("a record");
        assert_eq!(
            r.book.title.as_deref(),
            Some("Provincial life in Middlemarch")
        );
        assert_eq!(r.book.publish_year, None);
        assert_eq!(r.book.language, None);
        assert_eq!(r.book.kind.as_deref(), Some("paper"));
        assert_eq!(
            r.book.authors,
            ["Dorothea Brooke", "E. Casaubon", "T. Lydgate"]
        );
        assert_eq!(r.book.publisher, None);
        assert_eq!(r.book.description, None);
        assert_eq!(
            r.fields,
            [
                (
                    "container-title".to_string(),
                    "Journal of Provincial Studies".to_string()
                ),
                ("issue".into(), "3".into()),
                ("page".into(), "45".into()),
                ("type".into(), "article-journal".into()),
            ]
        );
    }

    #[tokio::test]
    async fn a_429_that_says_no_time_closes_it_for_a_minute() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .expect(1)
            .mount(&server)
            .await;
        let p = provider(&server);
        assert!(p.by_doi("10.5555/a").await.is_err());
        let closed = p.manners().unwrap().closed_for().expect("closed");
        assert!(
            closed > std::time::Duration::from_secs(55) && closed <= CLOSED_WITHOUT_RETRY_AFTER,
            "{closed:?}"
        );
        assert!(
            p.by_doi("10.5555/b").await.is_err(),
            "not asked while closed"
        );
    }

    /// A redirect within the API is followed; one to anywhere else is not, and no request names
    /// the work asked about in a `Referer`.
    #[tokio::test]
    async fn a_redirect_is_followed_only_within_the_api_and_sends_no_referer() {
        let server = MockServer::start().await;
        let elsewhere = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Fmerged"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", format!("{}/works/W1", server.uri()).as_str()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/works/W1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"title": "Moved"}"#))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Faway"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/works/W2", elsewhere.uri()).as_str()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"title": "Away"}"#))
            .mount(&elsewhere)
            .await;

        let p = provider(&server);
        let moved = p.by_doi("10.5555/merged").await.unwrap().unwrap();
        assert_eq!(moved.book.title.as_deref(), Some("Moved"));
        let e = p.by_doi("10.5555/away").await.unwrap_err().to_string();
        assert!(!e.contains("10.5555") && !e.contains("127.0.0.1"), "{e}");
        assert!(
            elsewhere.received_requests().await.unwrap().is_empty(),
            "a redirect off the API was followed"
        );
        for req in server.received_requests().await.unwrap() {
            assert!(
                !req.headers.contains_key("referer"),
                "{} carried {:?}",
                req.url,
                req.headers.get("referer")
            );
        }
    }

    #[tokio::test]
    async fn a_429_closes_it_for_the_time_asked_and_no_identifier_leaks() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "30"))
            .expect(1)
            .mount(&server)
            .await;
        let p = provider(&server);
        let e = p.by_doi("10.5555/secret").await.unwrap_err().to_string();
        assert!(e.contains("429"), "{e}");
        assert!(!e.contains("secret"), "{e}");
        assert!(p.manners().unwrap().closed_for().is_some());
        let again = p.by_arxiv("2401.00001").await.unwrap_err().to_string();
        assert!(!again.contains("2401"), "{again}");
    }

    #[tokio::test]
    async fn a_body_that_is_not_a_work_or_too_large_is_a_provider_error_without_the_identifier() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Fgarbled"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Fhuge"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(" ".repeat(MAX_WORK_BYTES + 1)),
            )
            .mount(&server)
            .await;
        let p = provider(&server);
        for doi in ["10.5555/garbled", "10.5555/huge"] {
            let e = p.by_doi(doi).await.unwrap_err();
            assert!(
                matches!(
                    &e,
                    EngineError::Provider {
                        provider: ProviderId::OpenAlex,
                        ..
                    }
                ),
                "{e:?}"
            );
            assert!(!e.to_string().contains("10.5555"), "{e}");
        }
    }

    #[tokio::test]
    async fn a_failed_connection_carries_no_url() {
        let p = OpenAlexProvider::with_base(Client::builder().no_proxy(), "http://127.0.0.1:9")
            .unwrap()
            .with_manners(Arc::new(Manners::unlimited()));
        let e = p.by_doi("10.5555/secret").await.unwrap_err().to_string();
        assert!(!e.contains("secret") && !e.contains("127.0.0.1"), "{e}");
    }
}
