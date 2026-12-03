//! arXiv's API, asked for one e-print by its id. It answers nothing else: a search finds nothing
//! here.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Client;

use super::{
    ItemRecord, Manners, MetadataProvider, ProviderBook, ProviderId, SearchRequest, body_capped,
    bounded, retry_after, year_of_date,
};
use crate::book::Book;
use crate::error::{EngineError, Result};
use crate::identifiers;
use crate::xmlscan;

const DEFAULT_BASE: &str = "https://export.arxiv.org";

/// Largest answer read; one entry is a few kilobytes.
const MAX_FEED_BYTES: usize = 1024 * 1024;
/// Most entries looked at in one answer; one is asked for.
const MAX_ENTRIES: usize = 4;
/// Most authors read from one entry.
const MAX_AUTHORS: usize = 200;
/// Longest abstract kept, in bytes.
const MAX_SUMMARY_BYTES: usize = 16 * 1024;
/// Longest title kept, in bytes.
const MAX_TITLE_BYTES: usize = 1024;
/// Longest author name kept, in bytes.
const MAX_NAME_BYTES: usize = 256;
/// Longest journal reference kept, in bytes.
const MAX_REFERENCE_BYTES: usize = 512;

pub struct ArxivProvider {
    client: Client,
    base: String,
    manners: Arc<Manners>,
}

impl ArxivProvider {
    pub fn new(client: Client) -> Self {
        Self::with_base(client, DEFAULT_BASE)
    }

    pub fn with_base(client: Client, base: impl Into<String>) -> Self {
        ArxivProvider {
            client,
            base: base.into().trim_end_matches('/').to_string(),
            manners: Arc::new(Manners::arxiv()),
        }
    }

    pub fn with_manners(mut self, manners: Arc<Manners>) -> Self {
        self.manners = manners;
        self
    }

    fn query_url(&self, id: &str) -> Result<url::Url> {
        let mut url = url::Url::parse(&format!("{}/api/query", self.base)).map_err(|e| {
            EngineError::Provider {
                provider: ProviderId::Arxiv,
                message: format!("base address: {e}"),
            }
        })?;
        url.query_pairs_mut()
            .append_pair("id_list", id)
            .append_pair("max_results", "1");
        Ok(url)
    }

    /// Never carries the URL in an error: it holds the id asked about.
    async fn get(&self, url: url::Url) -> Result<reqwest::Response> {
        if self.manners.closed_for().is_some() {
            return Err(EngineError::Provider {
                provider: ProviderId::Arxiv,
                message: "asked to wait; not asked again yet".into(),
            });
        }
        self.manners.turn(ProviderId::Arxiv).await?;
        let resp = self
            .client
            .get(url)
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
                provider: ProviderId::Arxiv,
                message: format!("HTTP {status}"),
            });
        }
        Ok(resp)
    }
}

/// The id an entry's `<id>` names (`http://arxiv.org/abs/2401.00001v2`), without its version.
fn entry_id(raw: &str) -> Option<String> {
    let rest = raw
        .trim()
        .split_once("arxiv.org/abs/")
        .map(|(_, rest)| rest)?;
    identifiers::normalise_arxiv(rest)
}

/// The record of the entry for `asked` in an Atom answer; `None` when the answer holds none, or
/// only an error entry.
pub(crate) fn record_of(feed: &str, asked: &str) -> Option<ItemRecord> {
    let entries = xmlscan::elements(feed, "entry", MAX_ENTRIES);
    let entry = entries.iter().find_map(|e| {
        let body = e.inner?;
        let id = xmlscan::elements(body, "id", 1).first()?.text();
        (entry_id(&id).as_deref() == Some(asked)).then_some(body)
    })?;
    let one = |name: &str| {
        xmlscan::elements(entry, name, 1)
            .first()
            .map(xmlscan::Element::text)
            .filter(|t| !t.is_empty())
    };
    let title = one("title").and_then(|t| bounded(&t, MAX_TITLE_BYTES))?;
    let published = one("published").and_then(|d| year_of_date(&d));
    let book = Book {
        title: Some(title),
        authors: xmlscan::elements(entry, "author", MAX_AUTHORS)
            .iter()
            .filter_map(|a| {
                let name = xmlscan::elements(a.inner?, "name", 1).first()?.text();
                bounded(&name, MAX_NAME_BYTES)
            })
            .collect(),
        publish_year: published,
        first_published: published,
        description: one("summary").and_then(|s| bounded(&s, MAX_SUMMARY_BYTES)),
        kind: Some("paper".into()),
        ..Default::default()
    };
    let mut fields: Vec<(String, String)> = crate::kinds::csl_type("preprint")
        .map(|t| ("type".to_string(), t.to_string()))
        .into_iter()
        .collect();
    // The reference its authors give to where it was published: free text no CSL variable names.
    if let Some(reference) = one("arxiv:journal_ref").and_then(|r| bounded(&r, MAX_REFERENCE_BYTES))
    {
        fields.push(("arxiv-journal-ref".into(), reference));
    }
    let ids = vec![("arxiv".to_string(), asked.to_string())];
    let related: Vec<(String, String)> = one("arxiv:doi")
        .and_then(|d| identifiers::normalise_doi(&d))
        .map(|doi| ("doi".to_string(), doi))
        .into_iter()
        .collect();
    Some(
        ItemRecord::of(
            ProviderId::Arxiv,
            format!("arxiv:{asked}"),
            book,
            fields,
            ids,
        )
        .with_related(related),
    )
}

#[async_trait]
impl MetadataProvider for ArxivProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Arxiv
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

    async fn by_arxiv(&self, arxiv: &str) -> Result<Option<ItemRecord>> {
        let Some(id) = identifiers::normalise_arxiv(arxiv) else {
            return Ok(None);
        };
        let resp = self.get(self.query_url(&id)?).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        let feed = body_capped(resp, MAX_FEED_BYTES, ProviderId::Arxiv).await?;
        if !feed.contains("<feed") {
            return Err(EngineError::Provider {
                provider: ProviderId::Arxiv,
                message: "the answer is not a feed".into(),
            });
        }
        Ok(record_of(&feed, &id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn provider(server: &MockServer) -> ArxivProvider {
        ArxivProvider::with_base(Client::builder().no_proxy().build().unwrap(), server.uri())
            .with_manners(Arc::new(Manners::unlimited()))
    }

    fn feed(entry: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <link href="http://arxiv.org/api/query?id_list=x" rel="self" type="application/atom+xml"/>
  <title type="html">ArXiv Query: id_list=x</title>
  <id>http://arxiv.org/api/x</id>
  <updated>2024-01-02T00:00:00-05:00</updated>
  <opensearch:totalResults xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/">1</opensearch:totalResults>
  {entry}
</feed>"#
        )
    }

    const ENTRY: &str = r#"<entry>
    <id>http://arxiv.org/abs/2401.00001v2</id>
    <updated>2024-02-05T10:00:00Z</updated>
    <published>2024-01-01T10:00:00Z</published>
    <title>Provincial Life in
      Middlemarch</title>
    <summary>  A study of &amp; a town.
    </summary>
    <author><name>Dorothea Brooke</name></author>
    <author><name>Tertius Lydgate</name><arxiv:affiliation xmlns:arxiv="http://arxiv.org/schemas/atom">Middlemarch Infirmary</arxiv:affiliation></author>
    DOI_HERE
    <link href="http://arxiv.org/abs/2401.00001v2" rel="alternate" type="text/html"/>
    <link title="pdf" href="http://arxiv.org/pdf/2401.00001v2" rel="related" type="application/pdf"/>
    <arxiv:primary_category xmlns:arxiv="http://arxiv.org/schemas/atom" term="cs.CL" scheme="http://arxiv.org/schemas/atom"/>
    <category term="cs.CL" scheme="http://arxiv.org/schemas/atom"/>
  </entry>"#;

    const PUBLISHED: &str = r#"<arxiv:doi xmlns:arxiv="http://arxiv.org/schemas/atom">10.5555/Middlemarch.1871</arxiv:doi>
    <link title="doi" href="http://dx.doi.org/10.5555/Middlemarch.1871" rel="related"/>
    <arxiv:journal_ref xmlns:arxiv="http://arxiv.org/schemas/atom">J. Prov. Stud. 12 (1871) 45-67</arxiv:journal_ref>"#;

    #[tokio::test]
    async fn an_e_print_is_a_paper_by_its_authors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/query"))
            .and(query_param("id_list", "2401.00001"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(feed(&ENTRY.replace("DOI_HERE", ""))),
            )
            .expect(1)
            .mount(&server)
            .await;
        let r = provider(&server)
            .by_arxiv("arXiv:2401.00001v2")
            .await
            .unwrap()
            .expect("a record");
        assert_eq!(r.key, "arxiv:2401.00001");
        assert_eq!(
            r.book.title.as_deref(),
            Some("Provincial Life in Middlemarch")
        );
        assert_eq!(r.book.authors, ["Dorothea Brooke", "Tertius Lydgate"]);
        assert_eq!(r.book.description.as_deref(), Some("A study of & a town."));
        assert_eq!(
            (r.book.publish_year, r.book.first_published),
            (Some(2024), Some(2024))
        );
        assert_eq!(r.book.kind.as_deref(), Some("paper"));
        assert_eq!(
            r.identifiers,
            [("arxiv".to_string(), "2401.00001".to_string())]
        );
        assert!(r.related.is_empty());
        assert_eq!(r.fields, [("type".to_string(), "article".to_string())]);
    }

    #[test]
    fn an_e_print_published_since_names_its_doi_too() {
        let r = record_of(&feed(&ENTRY.replace("DOI_HERE", PUBLISHED)), "2401.00001").unwrap();
        assert_eq!(
            r.identifiers,
            [("arxiv".to_string(), "2401.00001".to_string())]
        );
        assert_eq!(
            r.related,
            [("doi".to_string(), "10.5555/middlemarch.1871".to_string())],
            "its authors' word, not arXiv's own identifier"
        );
        assert!(r.fields.contains(&(
            "arxiv-journal-ref".into(),
            "J. Prov. Stud. 12 (1871) 45-67".into()
        )));
    }

    #[test]
    fn an_entry_is_bounded_where_it_is_read() {
        let authors: String = (0..10_000)
            .map(|i| format!("<author><name>Author\u{1}{i}</name></author>"))
            .collect();
        let entry = format!(
            "<entry><id>http://arxiv.org/abs/2401.00001</id><title>{}</title>\
             <summary>{}</summary>{authors}\
             <arxiv:journal_ref>{}</arxiv:journal_ref></entry>",
            "t".repeat(50_000),
            "word ".repeat(100_000),
            "r".repeat(50_000)
        );
        let r = record_of(&feed(&entry), "2401.00001").unwrap();
        assert!(r.book.title.unwrap().len() <= MAX_TITLE_BYTES);
        assert!(r.book.description.unwrap().len() <= MAX_SUMMARY_BYTES);
        assert_eq!(r.book.authors.len(), MAX_AUTHORS);
        assert_eq!(r.book.authors[0], "Author 0");
        for (_, value) in &r.fields {
            assert!(value.len() <= MAX_REFERENCE_BYTES);
        }
    }

    #[test]
    fn an_answer_about_another_id_or_an_error_entry_is_no_record() {
        let other = feed(&ENTRY.replace("DOI_HERE", ""));
        assert!(record_of(&other, "2401.00009").is_none());
        let error = feed(
            r#"<entry><id>http://arxiv.org/api/errors#incorrect_id_format_for_2401.9</id>
               <title>Error</title><summary>incorrect id format for 2401.9</summary></entry>"#,
        );
        assert!(record_of(&error, "2401.00001").is_none());
        assert!(record_of(&feed(""), "2401.00001").is_none());
    }

    #[tokio::test]
    async fn an_empty_feed_or_a_404_is_no_record() {
        for (status, body) in [(200, feed("")), (404, String::new())] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(status).set_body_string(body))
                .mount(&server)
                .await;
            assert!(
                provider(&server)
                    .by_arxiv("2401.00001")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn a_429_or_503_closes_it_for_the_time_asked_and_no_id_leaks() {
        for status in [429, 503] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(status).insert_header("Retry-After", "30"))
                .expect(1)
                .mount(&server)
                .await;
            let ax = provider(&server);
            let err = ax.by_arxiv("2401.00077").await.unwrap_err().to_string();
            assert!(err.contains(&status.to_string()), "{err}");
            assert!(
                !err.contains("2401.00077") && !err.contains("query"),
                "{err}"
            );
            assert!(ax.manners().and_then(Manners::closed_for).is_some());
            assert!(ax.by_arxiv("2401.00077").await.is_err());
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn a_body_that_is_not_a_feed_is_a_provider_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>busy</html>"))
            .mount(&server)
            .await;
        let err = provider(&server).by_arxiv("2401.00077").await.unwrap_err();
        assert!(matches!(
            err,
            EngineError::Provider {
                provider: ProviderId::Arxiv,
                ..
            }
        ));
        assert!(!err.to_string().contains("2401.00077"));
    }

    #[tokio::test]
    async fn an_answer_larger_than_the_cap_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(format!("<feed>{}</feed>", " ".repeat(MAX_FEED_BYTES + 1))),
            )
            .mount(&server)
            .await;
        assert!(provider(&server).by_arxiv("2401.00077").await.is_err());
    }
}
