pub mod arxiv;
pub mod crossref;
pub mod googlebooks;
pub mod openalex;
pub mod openlibrary;

use async_trait::async_trait;

use crate::book::Book;
use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProviderId {
    OpenLibrary,
    GoogleBooks,
    /// The registration agency of most scholarly DOIs; answers a DOI only.
    Crossref,
    /// The preprint server; answers an arXiv id only.
    Arxiv,
    /// An open index of scholarly works; asked a DOI or an arXiv id only when its owner has no
    /// record of it.
    OpenAlex,
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ProviderId {
    /// Every provider this build knows, in the order a search lists them.
    pub const ALL: [ProviderId; 5] = [
        ProviderId::OpenLibrary,
        ProviderId::GoogleBooks,
        ProviderId::Crossref,
        ProviderId::Arxiv,
        ProviderId::OpenAlex,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ProviderId::OpenLibrary => "openlibrary",
            ProviderId::GoogleBooks => "googlebooks",
            ProviderId::Crossref => "crossref",
            ProviderId::Arxiv => "arxiv",
            ProviderId::OpenAlex => "openalex",
        }
    }

    /// Whether a search or an ISBN lookup asks it. A provider that answers only an identifier of
    /// its own is left out of both, so a search never lists it and its state never shows there.
    pub fn searches_books(self) -> bool {
        match self {
            ProviderId::OpenLibrary | ProviderId::GoogleBooks => true,
            ProviderId::Crossref | ProviderId::Arxiv | ProviderId::OpenAlex => false,
        }
    }

    /// Inverse of [`ProviderId::as_str`]; `None` for a word from a newer build.
    pub fn parse(word: &str) -> Option<ProviderId> {
        Self::ALL.into_iter().find(|p| p.as_str() == word)
    }

    pub fn defaults(self) -> &'static ProviderDefaults {
        PROVIDER_DEFAULTS
            .iter()
            .find(|d| d.id == self)
            .expect("every provider has a row in PROVIDER_DEFAULTS")
    }
}

const DAY: std::time::Duration = std::time::Duration::from_secs(86_400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderDefaults {
    pub id: ProviderId,
    /// On when the reader has said nothing (no `provider_settings` row); a keyed provider is on only
    /// once it has a key.
    pub on_by_default: bool,
    pub needs_key: bool,
    /// How long a record may be kept. `None`: never, because its terms allow no durable copy.
    pub kept_for: Option<std::time::Duration>,
}

pub const PROVIDER_DEFAULTS: &[ProviderDefaults] = &[
    ProviderDefaults {
        id: ProviderId::OpenLibrary,
        on_by_default: true,
        needs_key: false,
        kept_for: Some(std::time::Duration::from_secs(180 * DAY.as_secs())),
    },
    ProviderDefaults {
        id: ProviderId::GoogleBooks,
        // On once a key is set: without one it is not built, and keyless Google answers 429 to every call.
        on_by_default: true,
        needs_key: true,
        kept_for: None,
    },
    ProviderDefaults {
        id: ProviderId::Crossref,
        on_by_default: true,
        needs_key: false,
        kept_for: Some(std::time::Duration::from_secs(180 * DAY.as_secs())),
    },
    ProviderDefaults {
        id: ProviderId::Arxiv,
        on_by_default: true,
        needs_key: false,
        kept_for: Some(std::time::Duration::from_secs(180 * DAY.as_secs())),
    },
    ProviderDefaults {
        id: ProviderId::OpenAlex,
        on_by_default: true,
        needs_key: false,
        kept_for: Some(std::time::Duration::from_secs(180 * DAY.as_secs())),
    },
];

/// The reader's choice where made, else the default. A keyed provider is never built without a
/// key, whatever this says ([`ProviderAvailability::NoKey`]).
pub fn provider_enabled(id: ProviderId, chosen: Option<bool>) -> bool {
    chosen.unwrap_or(id.defaults().on_by_default)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAvailability {
    Ready,
    Off,
    NoKey,
}

pub fn availability(id: ProviderId, chosen: Option<bool>, has_key: bool) -> ProviderAvailability {
    if !provider_enabled(id, chosen) {
        ProviderAvailability::Off
    } else if id.defaults().needs_key && !has_key {
        ProviderAvailability::NoKey
    } else {
        ProviderAvailability::Ready
    }
}

impl From<ProviderId> for crate::storage::Source {
    /// An exhaustive `match`, not a string from `Display`: a new provider must be a compile error here,
    /// not a source `field_provenance` silently fails to recognise.
    fn from(id: ProviderId) -> Self {
        match id {
            ProviderId::OpenLibrary => crate::storage::Source::OpenLibrary,
            ProviderId::GoogleBooks => crate::storage::Source::GoogleBooks,
            ProviderId::Crossref => crate::storage::Source::Crossref,
            ProviderId::Arxiv => crate::storage::Source::Arxiv,
            ProviderId::OpenAlex => crate::storage::Source::OpenAlex,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchRequest {
    pub query: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub publisher: Option<String>,
    /// Neither API has a translator field; providers map it to their closest contributor facility.
    pub translator: Option<String>,
    pub language: Option<String>,
    pub year: Option<i64>,
    pub isbn: Option<String>,
    pub limit: u32,
}

impl SearchRequest {
    pub fn is_empty(&self) -> bool {
        self.query.is_none()
            && self.title.is_none()
            && self.author.is_none()
            && self.publisher.is_none()
            && self.translator.is_none()
            && self.isbn.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct ProviderBook {
    pub book: Book,
    pub provider: ProviderId,
    pub position: usize,
}

/// One provider's record of one item, found by an identifier: the book's columns, the details
/// beyond them, and every identifier the record names.
#[derive(Debug, Clone)]
pub struct ItemRecord {
    pub provider: ProviderId,
    /// The record's identity at its provider (`doi:…`, `arxiv:…`, `isbn:…`).
    pub key: String,
    /// The book's columns; ISBNs only where the record is a book's.
    pub book: Book,
    /// Which provider supplied each field of `book`.
    pub claims: Vec<crate::search::FieldClaim>,
    /// Details by CSL variable name: `container-title`, `volume`, `page`, `editor`, ...
    pub fields: Vec<(String, String)>,
    /// The record's own identifiers (the one it was found by, and those of the same record),
    /// as `(scheme, value)` normalised by their scheme; ISBNs are `book`'s.
    pub identifiers: Vec<(String, String)>,
    /// Identifiers the record names for another form of the same work (a preprint's published
    /// DOI): only the record says so, so they make two items one only where their titles agree.
    pub related: Vec<(String, String)>,
}

impl ItemRecord {
    /// A record whose every field said is `provider`'s.
    pub fn of(
        provider: ProviderId,
        key: String,
        book: Book,
        fields: Vec<(String, String)>,
        identifiers: Vec<(String, String)>,
    ) -> Self {
        let claims = crate::storage::fields_said(&book)
            .into_iter()
            .map(|field| crate::search::FieldClaim {
                field: field.to_string(),
                provider,
            })
            .collect();
        ItemRecord {
            provider,
            key,
            book,
            claims,
            fields,
            identifiers,
            related: Vec::new(),
        }
    }

    pub fn with_related(mut self, related: Vec<(String, String)>) -> Self {
        self.related = related;
        self
    }

    /// The identifier the record's key names, normalised, where it is of a scheme kept beside
    /// the book's ISBNs.
    pub fn key_identifier(&self) -> Option<(String, String)> {
        let (scheme, value) = self.key.split_once(':')?;
        crate::identifiers::normalise(scheme, value).map(|v| (scheme.to_owned(), v))
    }

    /// Refuses a record whose own identifiers are not one record's: more than one of a scheme,
    /// or not the one its key names. Its own identifiers join the books holding them, so a
    /// record naming two would make two items one.
    pub fn check_own_identifiers(&self) -> Result<()> {
        let refuse = |why: String| Err(crate::error::EngineError::InvalidInput(why));
        let mut seen = std::collections::BTreeSet::new();
        for (scheme, _) in &self.identifiers {
            if !seen.insert(scheme.as_str()) {
                return refuse(format!(
                    "a record names one identifier of each scheme as its own; it names more than one {scheme}"
                ));
            }
        }
        if let Some((scheme, value)) = self.key_identifier() {
            let own = |(s, v): &(String, String)| {
                *s == scheme && crate::identifiers::normalise(s, v).as_deref() == Some(&value)
            };
            if !self.identifiers.iter().any(own) {
                return refuse(format!(
                    "a record's own identifiers include its key's; {scheme} {value} is not among them"
                ));
            }
        }
        Ok(())
    }

    /// Keeps as the record's own at most one identifier of each scheme, the key's where the
    /// key names one; the rest are kept as its relations, which join only where titles agree.
    pub(crate) fn hold_own_identifiers_to_one(&mut self) {
        let key = self.key_identifier();
        let mut own: Vec<(String, String)> = Vec::new();
        let mut rest = Vec::new();
        for (scheme, value) in std::mem::take(&mut self.identifiers) {
            let is_key = key.as_ref().is_some_and(|(ks, kv)| {
                *ks == scheme
                    && crate::identifiers::normalise(&scheme, &value).as_deref()
                        == Some(kv.as_str())
            });
            let taken = key.as_ref().is_some_and(|(ks, _)| *ks == scheme) && !is_key
                || own.iter().any(|(s, _)| *s == scheme);
            if taken {
                rest.push((scheme, value));
            } else {
                own.push((scheme, value));
            }
        }
        self.identifiers = own;
        self.related.extend(rest);
    }
}

/// The source an identifier named only in a provider's relations is linked as.
pub fn relation_source(provider: ProviderId) -> String {
    format!("{}{RELATION_SUFFIX}", provider.as_str())
}

/// What ends the source of an identifier named only in a provider's relations.
pub const RELATION_SUFFIX: &str = "-relation";

/// Text from a provider as one line: control characters and runs of space become one space,
/// and at most `max` bytes are kept, cut at a character. `None` when nothing is left.
pub(crate) fn bounded(text: &str, max: usize) -> Option<String> {
    let mut out = String::new();
    for word in text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
    {
        if out.len() >= max {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.len() > max {
        let mut end = max;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.truncate(out.trim_end().len());
    }
    (!out.is_empty()).then_some(out)
}

/// What a provider says about the work a result stands for. Read by ranking; never written to a
/// book.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkFacts {
    pub edition_count: Option<u32>,
    /// Other titles the work answers to: the matched edition's title and titles with subtitles, so a
    /// translated title can find the work.
    pub also_titled: Vec<String>,
    pub series: Option<String>,
    pub series_position: Option<f64>,
    pub languages: Vec<String>,
    /// The author asked for (folded) when the provider returned this work: its own word that the work
    /// is theirs, which matters when it files the name differently.
    pub found_by_author: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderWork {
    pub found: ProviderBook,
    pub facts: WorkFacts,
    /// The records this result may be kept as. Empty for a provider whose records are never kept, and
    /// for a result not read off a response.
    pub kept: Vec<KeptRecord>,
}

impl ProviderWork {
    pub fn bare(found: ProviderBook) -> Self {
        ProviderWork {
            found,
            facts: WorkFacts::default(),
            kept: Vec::new(),
        }
    }

    pub fn work_key(&self) -> Option<&str> {
        match self.found.provider {
            ProviderId::OpenLibrary => self
                .found
                .book
                .openlibrary_key
                .as_deref()
                .filter(|k| k.starts_with("/works/")),
            ProviderId::GoogleBooks
            | ProviderId::Crossref
            | ProviderId::Arxiv
            | ProviderId::OpenAlex => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    Work,
    Edition,
}

impl RecordKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RecordKind::Work => "work",
            RecordKind::Edition => "edition",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordForm {
    Doc,
    /// The engine's reading of an answer assembled from several requests, where no one response exists.
    Book,
}

impl RecordForm {
    pub fn as_str(self) -> &'static str {
        match self {
            RecordForm::Doc => "doc",
            RecordForm::Book => "book",
        }
    }

    pub fn parse(word: &str) -> Option<RecordForm> {
        match word {
            "doc" => Some(RecordForm::Doc),
            "book" => Some(RecordForm::Book),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeptRecord {
    pub key: String,
    pub kind: RecordKind,
    pub form: RecordForm,
    /// For the offline index only.
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub body: String,
}

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    fn id(&self) -> ProviderId;
    async fn search(&self, req: &SearchRequest) -> Result<Vec<ProviderBook>>;
    async fn by_isbn(&self, isbn: &str) -> Result<Option<ProviderBook>>;

    /// The record a DOI names, normalised as `identifiers` normalises it; `None` when this provider
    /// does not know it.
    async fn by_doi(&self, _doi: &str) -> Result<Option<ItemRecord>> {
        Ok(None)
    }

    /// The record an arXiv id names, normalised and without a version; `None` when this provider
    /// does not know it.
    async fn by_arxiv(&self, _arxiv: &str) -> Result<Option<ItemRecord>> {
        Ok(None)
    }

    async fn search_works(&self, req: &SearchRequest) -> Result<Vec<ProviderWork>> {
        Ok(self
            .search(req)
            .await?
            .into_iter()
            .map(ProviderWork::bare)
            .collect())
    }

    /// The provider's rate limit and closed state, if it keeps one; the fan-out reports a closed
    /// provider as a state rather than asking again.
    fn manners(&self) -> Option<&Manners> {
        None
    }
}

pub const MAX_CLOSED: std::time::Duration = std::time::Duration::from_secs(10 * 60);

tokio::task_local! {
    static PATIENCE: std::time::Duration;
}

/// Runs `call` with every provider it asks waiting at most `patience` for its turn
/// ([`Manners::turn`]); one whose turn is further off fails at once.
pub async fn with_patience<T>(
    patience: std::time::Duration,
    call: impl std::future::Future<Output = T>,
) -> T {
    PATIENCE.scope(patience, call).await
}

/// What a provider says when its turn was further off than the task's patience, and it was not
/// asked: no attempt, which a caller may tell from one that failed.
pub(crate) const TURN_NOT_FREE: &str = "its turn is not free yet; asked later";

/// A provider's rate limit and *closed until* state. A token bucket: `burst` requests at once,
/// tokens return at `per_second`, and a request without one waits inside the caller's search
/// budget. A 429 or 503 with `Retry-After` closes it (capped at [`MAX_CLOSED`]) instead of being
/// retried in a loop.
#[derive(Debug)]
pub struct Manners {
    per_second: f64,
    burst: f64,
    state: std::sync::Mutex<MannersState>,
}

#[derive(Debug)]
struct MannersState {
    tokens: f64,
    refilled: Option<tokio::time::Instant>,
    closed_until: Option<tokio::time::Instant>,
}

impl Manners {
    /// A `per_second` that is not positive and finite means no limit.
    pub fn new(per_second: f64, burst: u32) -> Self {
        let burst = f64::from(burst.max(1));
        Manners {
            per_second,
            burst,
            state: std::sync::Mutex::new(MannersState {
                tokens: burst,
                refilled: None,
                closed_until: None,
            }),
        }
    }

    /// No rate limit, but a `Retry-After` still closes it; for providers pointed at a test server.
    pub fn unlimited() -> Self {
        Self::new(f64::INFINITY, 1)
    }

    /// One request a second, its published anonymous rate, with a burst of three so an ISBN lookup's
    /// requests are not serialised.
    pub fn open_library() -> Self {
        Self::new(1.0, 3)
    }

    pub fn google_books() -> Self {
        Self::new(2.0, 4)
    }

    /// Five lookups a second, one at a time: Crossref's published limit for a single DOI in its
    /// public pool.
    pub fn crossref() -> Self {
        Self::new(5.0, 1)
    }

    /// One request every three seconds: arXiv's published limit for its API.
    pub fn arxiv() -> Self {
        Self::new(1.0 / 3.0, 1)
    }

    /// Ten requests a second, one at a time: OpenAlex's published limit without a key.
    pub fn openalex() -> Self {
        Self::new(10.0, 1)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MannersState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn limited(&self) -> bool {
        self.per_second.is_finite() && self.per_second > 0.0
    }

    /// How long a request made now would wait for its turn; zero when one is free. Takes no
    /// turn.
    pub fn wait_before_turn(&self) -> std::time::Duration {
        if !self.limited() {
            return std::time::Duration::ZERO;
        }
        let s = self.lock();
        let mut tokens = s.tokens;
        if let Some(last) = s.refilled {
            let gained = tokio::time::Instant::now()
                .duration_since(last)
                .as_secs_f64()
                * self.per_second;
            tokens = (tokens + gained).min(self.burst);
        }
        if tokens >= 1.0 {
            std::time::Duration::ZERO
        } else {
            std::time::Duration::from_secs_f64((1.0 - tokens) / self.per_second)
        }
    }

    pub async fn wait_turn(&self) {
        self.take_turn(None).await;
    }

    /// Takes a turn as [`Manners::wait_turn`] does, unless it is further off than the patience
    /// [`with_patience`] set for this task: then none is taken, and the provider is not asked.
    pub async fn turn(&self, provider: ProviderId) -> Result<()> {
        if self.take_turn(PATIENCE.try_with(|p| *p).ok()).await {
            Ok(())
        } else {
            Err(crate::error::EngineError::Provider {
                provider,
                message: TURN_NOT_FREE.into(),
            })
        }
    }

    /// Whether a turn was taken. Each look takes the turn when it is free, so two callers never
    /// both count on one.
    async fn take_turn(&self, patience: Option<std::time::Duration>) -> bool {
        if !self.limited() {
            return true;
        }
        let started = tokio::time::Instant::now();
        loop {
            let wait = {
                let mut s = self.lock();
                let now = tokio::time::Instant::now();
                if let Some(last) = s.refilled {
                    let gained = now.duration_since(last).as_secs_f64() * self.per_second;
                    s.tokens = (s.tokens + gained).min(self.burst);
                }
                s.refilled = Some(now);
                if s.tokens >= 1.0 {
                    s.tokens -= 1.0;
                    return true;
                }
                std::time::Duration::from_secs_f64((1.0 - s.tokens) / self.per_second)
            };
            if patience.is_some_and(|p| started.elapsed() + wait > p) {
                return false;
            }
            // Rounding can leave the wait at zero, which a paused clock never passes.
            tokio::time::sleep(wait.max(std::time::Duration::from_millis(1))).await;
        }
    }

    /// Capped at [`MAX_CLOSED`]; a shorter later answer does not shorten a longer one in force.
    pub fn close_for(&self, after: std::time::Duration) {
        let until = tokio::time::Instant::now() + after.min(MAX_CLOSED);
        let mut s = self.lock();
        if s.closed_until.is_none_or(|was| was < until) {
            s.closed_until = Some(until);
        }
    }

    pub fn closed_for(&self) -> Option<std::time::Duration> {
        let mut s = self.lock();
        let now = tokio::time::Instant::now();
        match s.closed_until {
            Some(until) if until > now => Some(until - now),
            Some(_) => {
                s.closed_until = None;
                None
            }
            None => None,
        }
    }
}

/// A response's body as text, refused once it passes `cap` bytes; errors carry no URL.
pub(crate) async fn body_capped(
    mut resp: reqwest::Response,
    cap: usize,
    provider: ProviderId,
) -> Result<String> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? {
        if body.len() + chunk.len() > cap {
            return Err(crate::error::EngineError::Provider {
                provider,
                message: "the answer is larger than any record".into(),
            });
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| crate::error::EngineError::Provider {
        provider,
        message: "the answer is not text".into(),
    })
}

pub fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<std::time::Duration> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(std::time::Duration::from_secs(secs));
    }
    let at =
        time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc2822).ok()?;
    let left = at - time::OffsetDateTime::now_utc();
    Some(if left.is_positive() {
        std::time::Duration::from_secs(left.whole_seconds().unsigned_abs())
    } else {
        std::time::Duration::ZERO
    })
}

/// Trims, drops empties, and dedups case-insensitively keeping the first spelling. Shape only,
/// never vocabulary, and no cap: providers' subject vocabularies differ, and truncating would be
/// silent.
pub fn normalize_subjects<I, S>(raw: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = Vec::new();
    for s in raw {
        let t = s.as_ref().split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            continue;
        }
        if !out.iter().any(|kept| kept.eq_ignore_ascii_case(&t)) {
            out.push(t);
        }
    }
    out
}

/// OpenLibrary speaks MARC 3-letter codes, Google BCP-47 2-letter; stores 2-letter where known.
pub fn normalize_language(raw: &str) -> String {
    let l = raw.trim().to_lowercase();
    match l.as_str() {
        "eng" => "en",
        "fre" | "fra" => "fr",
        "ger" | "deu" => "de",
        "spa" => "es",
        "ita" => "it",
        "por" => "pt",
        "rus" => "ru",
        "jpn" => "ja",
        "chi" | "zho" => "zh",
        "kor" => "ko",
        "ara" => "ar",
        "dut" | "nld" => "nl",
        "swe" => "sv",
        "nor" => "no",
        "dan" => "da",
        "fin" => "fi",
        "pol" => "pl",
        "tur" => "tr",
        "heb" => "he",
        "lat" => "la",
        "grc" | "gre" | "ell" => "el",
        other => other,
    }
    .to_string()
}

pub fn to_marc_language(raw: &str) -> String {
    let l = raw.trim().to_lowercase();
    match l.as_str() {
        "en" => "eng",
        "fr" => "fre",
        "de" => "ger",
        "es" => "spa",
        "it" => "ita",
        "pt" => "por",
        "ru" => "rus",
        "ja" => "jpn",
        "zh" => "chi",
        "ko" => "kor",
        "ar" => "ara",
        "nl" => "dut",
        "sv" => "swe",
        "no" => "nor",
        "da" => "dan",
        "fi" => "fin",
        "pl" => "pol",
        "tr" => "tur",
        "he" => "heb",
        "la" => "lat",
        "el" => "gre",
        other => other,
    }
    .to_string()
}

pub fn year_of_date(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i - start == 4 {
                return s[start..i].parse().ok();
            }
        } else {
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(s, v)| ((*s).to_owned(), (*v).to_owned()))
            .collect()
    }

    /// A record's own identifiers are one record's: one of each scheme, the key's among them. A
    /// client's record naming more is refused; a provider's keeps the rest as relations.
    #[test]
    fn a_record_owns_one_identifier_of_each_scheme_and_its_key_s() {
        let record = |key: &str, own: &[(&str, &str)]| {
            ItemRecord::of(
                ProviderId::Crossref,
                key.into(),
                Book::default(),
                Vec::new(),
                ids(own),
            )
        };
        let two = record(
            "doi:10.5555/a",
            &[("doi", "10.5555/a"), ("doi", "10.5555/b")],
        );
        assert!(two.check_own_identifiers().is_err());
        let other = record("doi:10.5555/a", &[("doi", "10.5555/b")]);
        assert!(other.check_own_identifiers().is_err());
        let fine = record(
            "doi:10.5555/A",
            &[("doi", "10.5555/a"), ("arxiv", "2401.00001")],
        );
        assert!(fine.check_own_identifiers().is_ok());
        assert!(
            record("isbn:9780141439549", &[])
                .check_own_identifiers()
                .is_ok()
        );

        let mut held = record(
            "doi:10.5555/a",
            &[
                ("doi", "10.5555/b"),
                ("doi", "10.5555/a"),
                ("arxiv", "2401.00001"),
            ],
        )
        .with_related(ids(&[("doi", "10.5555/c")]));
        held.hold_own_identifiers_to_one();
        assert_eq!(
            held.identifiers,
            ids(&[("doi", "10.5555/a"), ("arxiv", "2401.00001")])
        );
        assert_eq!(
            held.related,
            ids(&[("doi", "10.5555/c"), ("doi", "10.5555/b")])
        );
        assert!(held.check_own_identifiers().is_ok());
    }

    #[test]
    fn year_extraction() {
        assert_eq!(year_of_date("Aug 25, 2017"), Some(2017));
        assert_eq!(year_of_date("2017-08-25"), Some(2017));
        assert_eq!(year_of_date("2017"), Some(2017));
        assert_eq!(year_of_date("25th"), None);
        assert_eq!(year_of_date(""), None);
    }

    #[tokio::test(start_paused = true)]
    async fn the_bucket_lets_a_burst_through_and_then_keeps_the_rate() {
        let m = Manners::new(1.0, 3);
        let start = tokio::time::Instant::now();
        for _ in 0..3 {
            m.wait_turn().await;
        }
        assert_eq!(
            start.elapsed(),
            std::time::Duration::ZERO,
            "the burst waited"
        );
        m.wait_turn().await;
        let waited = start.elapsed();
        assert!(
            waited >= std::time::Duration::from_millis(999)
                && waited <= std::time::Duration::from_millis(1001),
            "{waited:?}"
        );
        for _ in 0..10 {
            m.wait_turn().await;
        }
        let total = start.elapsed().as_secs_f64();
        assert!((total - 11.0).abs() < 0.01, "{total}");
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        let idle = tokio::time::Instant::now();
        for _ in 0..3 {
            m.wait_turn().await;
        }
        assert_eq!(idle.elapsed(), std::time::Duration::ZERO);
        m.wait_turn().await;
        assert!(idle.elapsed() >= std::time::Duration::from_millis(999));
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_before_a_turn_is_said_without_taking_one() {
        let m = Manners::arxiv();
        assert_eq!(m.wait_before_turn(), std::time::Duration::ZERO);
        assert_eq!(
            m.wait_before_turn(),
            std::time::Duration::ZERO,
            "nothing taken"
        );
        m.wait_turn().await;
        let left = m.wait_before_turn();
        assert!(left > std::time::Duration::from_secs(2), "{left:?}");
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert_eq!(m.wait_before_turn(), std::time::Duration::ZERO);
        assert_eq!(
            Manners::unlimited().wait_before_turn(),
            std::time::Duration::ZERO
        );
    }

    /// Two callers that find one free turn do not both count on it: the second, bounded by its
    /// patience, is refused at once rather than waiting out the provider's interval.
    #[tokio::test(start_paused = true)]
    async fn a_patient_turn_is_taken_or_refused_within_its_patience() {
        let m = Manners::arxiv();
        let patience = std::time::Duration::from_millis(250);
        let start = tokio::time::Instant::now();
        let (a, b) = tokio::join!(
            with_patience(patience, m.turn(ProviderId::Arxiv)),
            with_patience(patience, m.turn(ProviderId::Arxiv)),
        );
        assert_eq!(
            [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
            1,
            "one turn, one taker"
        );
        assert_eq!(start.elapsed(), std::time::Duration::ZERO);
        tokio::time::sleep(std::time::Duration::from_millis(2900)).await;
        let near = tokio::time::Instant::now();
        with_patience(patience, m.turn(ProviderId::Arxiv))
            .await
            .unwrap();
        assert!(near.elapsed() <= patience, "{:?}", near.elapsed());
        m.turn(ProviderId::Arxiv).await.unwrap();
        assert!(near.elapsed() >= std::time::Duration::from_secs(2));
    }

    #[test]
    fn provider_text_is_one_bounded_line() {
        assert_eq!(bounded("  a\u{0}b\n\tc  ", 64).as_deref(), Some("a b c"));
        assert_eq!(bounded("\u{7}\u{1b} ", 64), None);
        assert_eq!(bounded("Middlemarch", 6).as_deref(), Some("Middle"));
        assert_eq!(bounded("é".repeat(10).as_str(), 5).as_deref(), Some("éé"));
        assert_eq!(
            bounded(&"word ".repeat(100_000), 32).map(|s| s.len()),
            Some(32)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unlimited_never_waits() {
        let m = Manners::unlimited();
        let start = tokio::time::Instant::now();
        for _ in 0..100 {
            m.wait_turn().await;
        }
        assert_eq!(start.elapsed(), std::time::Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_closes_for_its_time_capped() {
        let m = Manners::open_library();
        assert_eq!(m.closed_for(), None);
        m.close_for(std::time::Duration::from_secs(30));
        assert_eq!(m.closed_for(), Some(std::time::Duration::from_secs(30)));
        m.close_for(std::time::Duration::from_secs(5));
        assert_eq!(m.closed_for(), Some(std::time::Duration::from_secs(30)));
        tokio::time::sleep(std::time::Duration::from_secs(31)).await;
        assert_eq!(m.closed_for(), None);

        m.close_for(std::time::Duration::from_secs(86_400));
        assert_eq!(m.closed_for(), Some(MAX_CLOSED));
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
        let mut h = HeaderMap::new();
        assert_eq!(retry_after(&h), None);
        h.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(retry_after(&h), Some(std::time::Duration::from_secs(120)));
        h.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(retry_after(&h), Some(std::time::Duration::ZERO));
        h.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(retry_after(&h), None);
    }

    #[test]
    fn language_roundtrip() {
        assert_eq!(normalize_language("eng"), "en");
        assert_eq!(normalize_language("EN"), "en");
        assert_eq!(to_marc_language("en"), "eng");
        assert_eq!(normalize_language("xyz"), "xyz");
    }
}
