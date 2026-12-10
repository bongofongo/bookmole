//! OpenAlex, asked for one work by its DOI or arXiv id when the identifier's owner has no record
//! of it. It answers nothing else: a search finds nothing here.

use std::marker::PhantomData;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::{Client, ClientBuilder};
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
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
/// The least a 429 closes the provider for, whatever its `Retry-After` says (`0` included): a
/// 429 asks for fewer requests, and asking again at once would not be fewer.
const LEAST_CLOSED_BY_429: std::time::Duration = std::time::Duration::from_secs(5);
/// How long a 429 that does not say how long to wait closes the provider. Long enough that a
/// batch of lookups stops asking (one request a minute instead of ten a second) and short
/// enough that a limit per second has long cleared; what was asked waits as pending meanwhile.
const CLOSED_WITHOUT_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
/// Redirects followed, all within the API's own host.
const MAX_REDIRECTS: usize = 5;
/// The one header that names the program; nothing in a request names the reader.
const USER_AGENT: &str = concat!("bookmole/", env!("CARGO_PKG_VERSION"));

/// The scheme, host and port of an address.
type Origin = (String, Option<String>, Option<u16>);

pub struct OpenAlexProvider {
    client: Client,
    base: String,
    /// Where a redirect may be followed: the API's own origin.
    home: Option<Origin>,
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
        Self::at(DEFAULT_BASE)
    }

    /// The provider exactly as [`OpenAlexProvider::new`] makes it, asking `base` instead of the
    /// API: the same client, headers and redirect rule. A loopback `base` is asked directly,
    /// past any proxy the environment names.
    pub fn at(base: impl Into<String>) -> Result<Self> {
        let base = base.into();
        let client = direct_to_loopback(Client::builder().user_agent(USER_AGENT), &base);
        Self::with_base(client, base)
    }

    /// Builds its own client from `client`. It follows no redirect itself: [`Self::get`] follows
    /// one only within the API's own scheme, host and port, each as a request of its own. No
    /// request carries a `Referer`, which would name the work asked about to wherever it went.
    pub fn with_base(client: ClientBuilder, base: impl Into<String>) -> Result<Self> {
        let base = base.into().trim_end_matches('/').to_string();
        let home = url::Url::parse(&base).ok().map(|u| origin_of(&u));
        let client = client
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .build()
            .map_err(reqwest::Error::without_url)?;
        Ok(OpenAlexProvider {
            client,
            base,
            home,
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

    /// Never carries the URL in an error: it holds the identifier asked about. A redirect within
    /// the API is followed, at most [`MAX_REDIRECTS`] times, and each request it makes takes a
    /// turn of its own, so following one never asks faster than the provider's rate.
    async fn get(&self, mut url: url::Url) -> Result<reqwest::Response> {
        let failed = |message: String| EngineError::Provider {
            provider: ProviderId::OpenAlex,
            message,
        };
        let mut followed = 0;
        loop {
            if self.manners.closed_for().is_some() {
                return Err(failed("asked to wait; not asked again yet".into()));
            }
            self.manners.turn(ProviderId::OpenAlex).await?;
            let resp = self
                .client
                .get(url.clone())
                .header(reqwest::header::ACCEPT, "application/json")
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;
            let status = resp.status();
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            {
                let too_many = status == reqwest::StatusCode::TOO_MANY_REQUESTS;
                match retry_after(resp.headers()) {
                    Some(after) if too_many => {
                        self.manners.close_for(after.max(LEAST_CLOSED_BY_429))
                    }
                    Some(after) => self.manners.close_for(after),
                    None if too_many => self.manners.close_for(CLOSED_WITHOUT_RETRY_AFTER),
                    None => {}
                }
                return Err(failed(format!("HTTP {status}")));
            }
            if !status.is_redirection() {
                return Ok(resp);
            }
            let next = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|l| l.to_str().ok())
                .and_then(|l| url.join(l).ok());
            let Some(next) = next else {
                return Err(failed(format!(
                    "HTTP {status}: a redirect that names nowhere to go; not followed"
                )));
            };
            if self.home.as_ref() != Some(&origin_of(&next)) {
                return Err(failed(format!(
                    "HTTP {status}: sent away from the API; not followed"
                )));
            }
            if followed == MAX_REDIRECTS {
                return Err(failed(format!(
                    "HTTP {status}: redirected more than {MAX_REDIRECTS} times within the API; \
                     not followed further"
                )));
            }
            followed += 1;
            url = next;
        }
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
        let work = decode(&text).map_err(malformed)?;
        let record = record_of(work, &asked);
        if record.book.title.is_none() {
            return Err(malformed("the work has no title".into()));
        }
        Ok(Some(record))
    }
}

/// The work an answer is, read straight from its text: no field is held whole in between, so
/// what a field of the wrong shape or a long list costs is skipping it. An answer that is not an
/// object, or not JSON, or that names one field twice, is no work.
fn decode(text: &str) -> std::result::Result<Work, String> {
    if !text.trim_start().starts_with('{') {
        return Err("the answer is not a work".into());
    }
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// `client` with no proxy where `base` is this computer's own address, which no proxy stands
/// before; with the proxies it had otherwise.
fn direct_to_loopback(client: ClientBuilder, base: &str) -> ClientBuilder {
    if is_loopback(base) {
        client.no_proxy()
    } else {
        client
    }
}

fn is_loopback(base: &str) -> bool {
    url::Url::parse(base).is_ok_and(|u| match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    })
}

/// The scheme, host and port of an address: a redirect is followed only to the API's own.
fn origin_of(url: &url::Url) -> Origin {
    (
        url.scheme().to_string(),
        url.host_str().map(str::to_string),
        url.port_or_known_default(),
    )
}

/// A value of one shape a work's fields take. Read as [`lenient`] reads it: a value of another
/// shape is skipped as it is read, keeping nothing of it, so one field of an unexpected shape (a
/// year as text, a volume as a number) costs that field and no memory, and the record is kept.
trait Shape: Sized {
    fn from_str(_: &str) -> Option<Self> {
        None
    }

    fn from_i64(_: i64) -> Option<Self> {
        None
    }

    fn from_map<'de, A: MapAccess<'de>>(map: A) -> std::result::Result<Option<Self>, A::Error> {
        skip_map(map).map(|()| None)
    }

    fn from_seq<'de, A: SeqAccess<'de>>(seq: A) -> std::result::Result<Option<Self>, A::Error> {
        skip_seq(seq).map(|()| None)
    }
}

fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> std::result::Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> std::result::Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

impl Shape for String {
    fn from_str(s: &str) -> Option<Self> {
        Some(s.to_owned())
    }
}

impl Shape for i64 {
    fn from_i64(n: i64) -> Option<Self> {
        Some(n)
    }
}

/// An object read field by field, each field lenient in its turn.
macro_rules! object_shape {
    ($($t:ty),*) => {$(
        impl Shape for $t {
            fn from_map<'de, A: MapAccess<'de>>(
                map: A,
            ) -> std::result::Result<Option<Self>, A::Error> {
                Self::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
            }
        }
    )*};
}

object_shape!(Authorship, Author, Location, Venue, Biblio);

/// Reads one value as `T` where it has `T`'s shape, else skips it ([`Shape`]).
struct Lenient<T>(PhantomData<T>);

impl<T> Lenient<T> {
    fn new() -> Self {
        Lenient(PhantomData)
    }
}

impl<'de, T: Shape> Visitor<'de> for Lenient<T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any value")
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_i64<E: de::Error>(self, n: i64) -> std::result::Result<Self::Value, E> {
        Ok(T::from_i64(n))
    }

    fn visit_u64<E: de::Error>(self, n: u64) -> std::result::Result<Self::Value, E> {
        Ok(i64::try_from(n).ok().and_then(T::from_i64))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_str<E: de::Error>(self, s: &str) -> std::result::Result<Self::Value, E> {
        Ok(T::from_str(s))
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> std::result::Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> {
        T::from_seq(seq)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> {
        T::from_map(map)
    }
}

impl<'de, T: Shape> DeserializeSeed<'de> for Lenient<T> {
    type Value = Option<T>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}

/// A field read as its type where it is one, else left out ([`Shape`]).
fn lenient<'de, D: Deserializer<'de>, T: Shape>(d: D) -> std::result::Result<Option<T>, D::Error> {
    d.deserialize_any(Lenient::<T>::new())
}

/// The first [`MAX_AUTHORS`] authorships that are objects; the rest of the list is skipped as it
/// is read, as is anything in it that is not one, and anything not a list is none.
struct Authorships(Vec<Authorship>);

impl Shape for Authorships {
    fn from_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> std::result::Result<Option<Self>, A::Error> {
        let mut kept = Vec::new();
        while kept.len() < MAX_AUTHORS {
            match seq.next_element_seed(Lenient::<Authorship>::new())? {
                Some(Some(a)) => kept.push(a),
                Some(None) => {}
                None => return Ok(Some(Authorships(kept))),
            }
        }
        skip_seq(seq)?;
        Ok(Some(Authorships(kept)))
    }
}

fn authorships<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Vec<Authorship>, D::Error> {
    Ok(d.deserialize_any(Lenient::<Authorships>::new())?
        .map_or_else(Vec::new, |a| a.0))
}

/// An abstract as OpenAlex indexes it, each word with the positions it stands at, placed as it
/// is read: the first [`MAX_INDEX_WORDS`] words, the first [`MAX_ABSTRACT_WORDS`] positions of
/// each, and only positions below [`MAX_ABSTRACT_WORDS`]; whatever lies beyond is skipped as it
/// is read. A position that is not a whole number, or a word not given a list, makes the index
/// of a shape it is not read in, and it is left out.
#[derive(Debug, Default)]
struct Placed {
    /// The words placed, each once.
    words: Vec<String>,
    /// For each position, the word placed there last.
    at: Vec<Option<usize>>,
}

impl Shape for Placed {
    fn from_map<'de, A: MapAccess<'de>>(mut map: A) -> std::result::Result<Option<Self>, A::Error> {
        let mut placed = Placed::default();
        let (mut read, mut odd) = (0usize, false);
        loop {
            if read >= MAX_INDEX_WORDS {
                skip_map(map)?;
                break;
            }
            let Some(word) = map.next_key::<String>()? else {
                break;
            };
            read += 1;
            let positions = Positions {
                placed: &mut placed.at,
                word: placed.words.len(),
                odd: &mut odd,
            };
            if map.next_value_seed(positions)? {
                placed.words.push(word);
            }
        }
        Ok((!odd).then_some(placed))
    }
}

/// One word's positions, placed in `placed` as they are read; whether any was.
struct Positions<'a> {
    placed: &'a mut Vec<Option<usize>>,
    word: usize,
    odd: &'a mut bool,
}

impl<'de> DeserializeSeed<'de> for Positions<'_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<bool, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Positions<'_> {
    type Value = bool;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a list of positions")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<bool, A::Error> {
        let mut used = false;
        for _ in 0..MAX_ABSTRACT_WORDS {
            match seq.next_element_seed(Lenient::<i64>::new())? {
                Some(Some(p)) => {
                    let Some(p) = usize::try_from(p).ok().filter(|p| *p < MAX_ABSTRACT_WORDS)
                    else {
                        continue;
                    };
                    if self.placed.len() <= p {
                        self.placed.resize(p + 1, None);
                    }
                    self.placed[p] = Some(self.word);
                    used = true;
                }
                Some(None) => *self.odd = true,
                None => return Ok(used),
            }
        }
        skip_seq(seq)?;
        Ok(used)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<bool, A::Error> {
        *self.odd = true;
        skip_map(map).map(|()| false)
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<bool, E> {
        *self.odd = true;
        Ok(false)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<bool, E> {
        *self.odd = true;
        Ok(false)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<bool, E> {
        *self.odd = true;
        Ok(false)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<bool, E> {
        *self.odd = true;
        Ok(false)
    }

    fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<bool, E> {
        *self.odd = true;
        Ok(false)
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<bool, E> {
        *self.odd = true;
        Ok(false)
    }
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
    #[serde(deserialize_with = "authorships")]
    authorships: Vec<Authorship>,
    #[serde(deserialize_with = "lenient")]
    primary_location: Option<Location>,
    #[serde(deserialize_with = "lenient")]
    biblio: Option<Biblio>,
    #[serde(deserialize_with = "lenient")]
    abstract_inverted_index: Option<Placed>,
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

/// An abstract from the words placed at their positions ([`Placed`]), at most
/// [`MAX_ABSTRACT_BYTES`].
fn abstract_of(placed: &Placed) -> Option<String> {
    let mut text = String::new();
    for word in placed
        .at
        .iter()
        .flatten()
        .filter_map(|&w| placed.words.get(w))
    {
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

    /// The index an answer gives, read as a work's is.
    fn index(json: &str) -> Option<Placed> {
        decode(&format!(r#"{{"abstract_inverted_index": {json}}}"#))
            .unwrap()
            .abstract_inverted_index
    }

    #[test]
    fn an_abstract_is_bounded_where_it_is_read() {
        let positions: Vec<String> = (0..20_000).map(|i| i.to_string()).collect();
        let placed = index(&format!(
            r#"{{"far": [-1, {}, {MAX_ABSTRACT_WORDS}], "word": [{}]}}"#,
            i64::MAX,
            positions.join(",")
        ))
        .unwrap();
        assert!(placed.at.len() <= MAX_ABSTRACT_WORDS);
        let text = abstract_of(&placed).unwrap();
        assert!(!text.contains("far"));
        assert!(text.len() <= MAX_ABSTRACT_BYTES, "{}", text.len());
        assert_eq!(abstract_of(&index("{}").unwrap()), None);

        let many: Vec<String> = (0..MAX_INDEX_WORDS + 10)
            .map(|i| format!(r#""w{i:06}": [{i}]"#))
            .collect();
        let placed = index(&format!("{{{}}}", many.join(","))).unwrap();
        assert!(placed.words.len() <= MAX_INDEX_WORDS);
        let text = abstract_of(&placed).unwrap();
        assert!(text.len() <= MAX_ABSTRACT_BYTES);
    }

    /// A position that is not a whole number, or a word given something other than a list,
    /// leaves the whole index out, as one field of the wrong shape.
    #[test]
    fn an_index_of_another_shape_is_left_out() {
        for odd in [
            r#"{"A": [0.5], "study": [1]}"#,
            r#"{"A": [0], "study": 1}"#,
            r#"{"A": "0"}"#,
            r#"{"A": null}"#,
            r#"{"A": {"0": 1}}"#,
            r#"{"A": ["0"]}"#,
        ] {
            assert!(index(odd).is_none(), "{odd}");
        }
        for not_an_index in ["[[0]]", r#""A study""#, "7", "null"] {
            assert!(index(not_an_index).is_none(), "{not_an_index}");
        }
        let placed = index(r#"{"A": [0], "study": [1, 1]}"#).unwrap();
        assert_eq!(abstract_of(&placed).as_deref(), Some("A study"));
    }

    /// The first authorships that are objects are kept, to [`MAX_AUTHORS`]; anything else in
    /// the list is passed over, and a list of something else is none.
    #[test]
    fn authorships_are_read_to_a_bound() {
        let mut list: Vec<String> = vec!["7".into(), "[1, 2]".into(), "null".into()];
        list.extend((0..MAX_AUTHORS + 50).map(|i| format!(r#"{{"raw_author_name": "A{i}"}}"#)));
        let work = decode(&format!(r#"{{"authorships": [{}]}}"#, list.join(","))).unwrap();
        assert_eq!(work.authorships.len(), MAX_AUTHORS);
        assert_eq!(work.authorships[0].raw_author_name.as_deref(), Some("A0"));
        for odd in [r#""Dorothea Brooke""#, "{}", "3"] {
            let work = decode(&format!(r#"{{"authorships": {odd}}}"#)).unwrap();
            assert!(work.authorships.is_empty(), "{odd}");
        }
    }

    /// What is not a single object is no work: no other shape is read as one, and an object that
    /// names one field twice says two things about it.
    #[test]
    fn only_one_object_naming_each_field_once_is_a_work() {
        for not_a_work in ["[]", "null", r#""work""#, "  7", "", "{", "{} {}"] {
            assert!(decode(not_a_work).is_err(), "{not_a_work:?}");
        }
        let twice = r#"{"title": "Middlemarch", "title": "Provincial life"}"#;
        assert!(decode(twice).is_err());
        let work = decode(" \n {\"title\": \"Middlemarch\", \"unknown\": [[{}]]}").unwrap();
        assert_eq!(work.title.as_deref(), Some("Middlemarch"));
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

    /// A 429 closes it for five seconds at least, whatever its `Retry-After` says.
    #[tokio::test]
    async fn a_429_closes_it_for_five_seconds_at_least() {
        for after in ["0", "2"] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", after))
                .expect(1)
                .mount(&server)
                .await;
            let p = provider(&server);
            assert!(p.by_doi("10.5555/a").await.is_err());
            let closed = p.manners().unwrap().closed_for().expect("closed");
            assert!(
                closed > std::time::Duration::from_secs(4) && closed <= LEAST_CLOSED_BY_429,
                "Retry-After {after}: {closed:?}"
            );
            assert!(
                p.by_doi("10.5555/b").await.is_err(),
                "not asked while closed"
            );
        }
    }

    /// A redirect that keeps coming back within the API is followed five times and then said
    /// as that, not as one sent elsewhere.
    #[tokio::test]
    async fn a_redirect_loop_within_the_api_stops_and_says_so() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", format!("{}/works/W1", server.uri()).as_str()),
            )
            .mount(&server)
            .await;
        let e = provider(&server)
            .by_doi("10.5555/round")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("redirected more than 5 times"), "{e}");
        assert!(!e.contains("sent away") && !e.contains("10.5555"), "{e}");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            MAX_REDIRECTS + 1
        );
    }

    /// Each request a redirect makes takes a turn of its own: two turns are spent on a lookup
    /// redirected once, and a lookup whose redirects want more turns than are free stops at
    /// the turn it cannot have, without asking.
    #[tokio::test]
    async fn each_redirect_followed_takes_a_turn() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Fonce"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", format!("{}/works/W1", server.uri()).as_str()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/works/doi:10.5555%2Ftwice"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", format!("{}/works/W2", server.uri()).as_str()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/works/W2"))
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
        // Two turns at once, and another only after a long while.
        let two_turns = || {
            OpenAlexProvider::with_base(Client::builder().no_proxy(), server.uri())
                .unwrap()
                .with_manners(Arc::new(Manners::new(0.001, 2)))
        };

        let p = two_turns();
        assert!(p.by_doi("10.5555/once").await.unwrap().is_some());
        assert!(
            p.manners().unwrap().wait_before_turn() > std::time::Duration::from_secs(1),
            "a redirect followed took no turn"
        );

        let p = two_turns();
        let e =
            crate::providers::with_patience(std::time::Duration::ZERO, p.by_doi("10.5555/twice"))
                .await
                .unwrap_err()
                .to_string();
        assert!(e.contains("turn is not free"), "{e}");
        let asked: Vec<String> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| r.url.path().to_string())
            .collect();
        assert_eq!(
            asked,
            [
                "/works/doi:10.5555%2Fonce",
                "/works/W1",
                "/works/doi:10.5555%2Ftwice",
                "/works/W2"
            ]
        );
    }

    /// What a request carries, made by the provider exactly as the library makes it: the
    /// address of the work and three headers, `accept`, `user-agent` and `host`; no query, and
    /// nothing that names the reader or where the question came from.
    #[tokio::test]
    async fn a_request_carries_the_work_asked_for_and_three_headers_only() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let heard = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = conn.read(&mut buf).await.unwrap();
                assert!(n > 0, "the request ended early");
                request.extend_from_slice(&buf[..n]);
            }
            conn.write_all(
                b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
            String::from_utf8(request).unwrap()
        });
        let p = OpenAlexProvider::at(format!("http://{at}")).unwrap();
        assert!(
            p.by_doi("10.5555/middlemarch.1871")
                .await
                .unwrap()
                .is_none()
        );
        let request = heard.await.unwrap();

        let mut lines = request.split("\r\n");
        assert_eq!(
            lines.next(),
            Some("GET /works/doi:10.5555%2Fmiddlemarch.1871 HTTP/1.1")
        );
        let mut headers: Vec<(String, String)> = lines
            .filter(|l| !l.is_empty())
            .map(|l| {
                let (name, value) = l.split_once(':').expect("a header");
                (name.to_ascii_lowercase(), value.trim().to_string())
            })
            .collect();
        headers.sort();
        assert_eq!(
            headers,
            [
                ("accept".to_string(), "application/json".to_string()),
                ("host".into(), at.to_string()),
                ("user-agent".into(), USER_AGENT.to_string()),
            ]
        );
        assert!(USER_AGENT.starts_with("bookmole/"));
        let lower = request.to_ascii_lowercase();
        for never in ["?", "mailto", "referer", "@"] {
            assert!(!lower.contains(never), "{never:?} in {request:?}");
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

    /// A provider pointed at this computer asks it directly, past a proxy the client was given;
    /// pointed anywhere else, it keeps the proxy.
    #[tokio::test]
    async fn a_loopback_base_is_asked_past_a_proxy_and_no_other_is() {
        for base in [
            "http://127.0.0.1:8080",
            "http://[::1]:80/",
            "http://LOCALHOST:1",
        ] {
            assert!(is_loopback(base), "{base}");
        }
        for base in [
            DEFAULT_BASE,
            "http://127.0.0.1.example.org",
            "not an address",
        ] {
            assert!(!is_loopback(base), "{base}");
        }

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        // A proxy nothing listens at: a request through it fails.
        let nothing = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", nothing.local_addr().unwrap());
        drop(nothing);
        let proxied = || Client::builder().proxy(reqwest::Proxy::all(&proxy).unwrap());

        let direct = direct_to_loopback(proxied(), &server.uri())
            .build()
            .unwrap();
        let answer = direct.get(server.uri()).send().await;
        assert!(answer.is_ok_and(|r| r.status().is_success()));
        let kept = direct_to_loopback(proxied(), DEFAULT_BASE).build().unwrap();
        assert!(
            kept.get(server.uri()).send().await.is_err(),
            "asked past the proxy"
        );
    }
}
