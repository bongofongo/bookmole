//! A library hosted for a subscription: linking this device to the reader's account on the
//! hosted site, and fetching from that site the entitlement tokens the sync server takes.
//!
//! The site's flow is OAuth 2.0 device authorisation (RFC 8628). This device stores its
//! credentials first, then asks the site to start a link for the library's id and is given a
//! short code for the reader to type on the site, and a secret polling code kept in memory only.
//! It polls until the reader confirms or refuses; confirmed, the site gives a grant, once, which
//! is stored with the identity (in the keychain where there is one). The grant fetches a token,
//! which lives ten minutes and is used at once, never kept: to create the library, and to renew
//! it later. Every step can be repeated after a lost answer: the credentials and the grant are
//! stored before anything depends on them.
//!
//! The polling code, the grant and the token are never shown, logged or returned; errors and log
//! lines name the step only.

use std::fmt;
use std::time::Duration;

use fongo_sync_client::Transport;
use fongo_sync_client::protocol::LibraryId;
use serde::Deserialize;
use tokio::time::Instant;
use url::Url;
use zeroize::Zeroizing;

use super::devices::SyncStanding;
use super::http::{HttpTransport, Origin, builder, read_body};
use super::identity::{Grant, Hosted, Identity, Purpose, Registration, Stored};
use super::moving::{Joining, MoveAsked};
use super::session::{RecoveryCode, SyncError, engine_error, label};
use crate::Engine;
use crate::error::{EngineError, Result};

/// The hosted site, unless the caller names another.
pub const DEFAULT_SITE: &str = "https://bookmole.app";
/// The hosted sync server, unless the caller names another.
pub const DEFAULT_SERVER: &str = "https://sync.bookmole.app";

/// The site answers at most 4 KiB; anything much larger is not the site.
const SITE_LIMIT: usize = 16 << 10;
const SITE_TIMEOUT: Duration = Duration::from_secs(30);
/// What the site's `slow_down` adds to the polling interval, as RFC 8628 says.
const SLOW_DOWN: u64 = 5;
const TOKEN_TYPE: &str = "bookmole-grant";

/// A second of the site's pacing. Tests run its intervals in milliseconds.
pub(super) fn seconds(n: u64) -> Duration {
    #[cfg(test)]
    return Duration::from_millis(n);
    #[cfg(not(test))]
    Duration::from_secs(n)
}

/// What the reader needs to confirm a link on the site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedLinkStarted {
    /// The code to type on the site, like `BCDF-GHJK`. Show it.
    pub user_code: String,
    /// Where to type it: open it in the reader's browser, or show it.
    pub verification_uri: String,
    /// Seconds until the code expires.
    pub expires_in: u64,
}

/// Where a link stands after one poll of the site.
#[derive(Debug)]
#[non_exhaustive]
pub enum HostedLink {
    /// The reader has not answered yet: poll again.
    Pending,
    /// Confirmed, and the library is created on the hosted server (or already syncs there):
    /// the recovery code, to show the reader as after any create.
    Linked(RecoveryCode),
    /// The code expired before the reader confirmed it: start again.
    Expired,
    /// The reader said on the site that they did not start this: stop.
    Denied,
}

/// This device's link to a hosted site, for the sync status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedLinkStatus {
    /// The site's origin, `scheme://host[:port]`: a new link goes to it unless another is named.
    pub site: String,
    /// The origin of the sync server the link is for.
    pub server: String,
    /// The site's account page, where the reader manages the subscription, unlinks the library
    /// and revokes devices.
    pub account_page: String,
    /// Where the link stands; `None` when the system keychain holding the grant could not be
    /// read just now, so whether the reader confirmed it is not known: ask again.
    pub stage: Option<HostedLinkStage>,
    /// A remake through the site ([`Engine::start_hosted_remake`]) was started here and nothing
    /// carries it on: its link expired, or a restart forgot it, confirmed or not. Starting it
    /// again asks the reader to confirm it again, and makes the same library;
    /// [`Engine::abandon_hosted_link`] drops it.
    pub remake_waiting: bool,
}

/// Where this device's link to a hosted site stands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostedLinkStage {
    /// A code is waiting for the reader on the site: show it again, and keep polling.
    Waiting {
        user_code: String,
        verification_uri: String,
        /// When the code expires, in unix seconds.
        expires_at: i64,
    },
    /// The reader confirmed the link and this device holds the site's grant, but sync is not on
    /// yet: [`Engine::poll_hosted_link`] finishes it, also after a restart.
    Confirmed,
    /// Sync is on with the server the link was made for, and this device holds the site's
    /// grant: [`Engine::renew_hosted_library`] can work.
    Linked,
    /// This device holds no grant for the link it has: one was started here and not confirmed
    /// while this engine waited (the code expired, was refused, or was forgotten by a restart,
    /// since the polling secret lives in memory only), or the library moved to one made anew
    /// ([`Engine::follow_sync_library`]), which a link made for the old library does not cover.
    /// [`Engine::start_hosted_link`] links this device again, for the same library; a reader who
    /// confirmed an earlier code on the site chooses the subscription already paying for it.
    Unfinished,
    /// The site answered that it no longer accepts this device's grant
    /// ([`SyncError::LinkRevoked`]): the link was undone there. The grant is forgotten, also
    /// while the library syncs. [`Engine::start_hosted_link`] links the library again;
    /// [`Engine::abandon_hosted_link`] forgets the link.
    Revoked,
}

/// What abandoning a link left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedLinkAbandoned {
    /// Whether the reader had confirmed the link, as far as this device knows: it held the
    /// site's grant. The site keeps listing this device's grant, and the library stays paid for
    /// by the subscription chosen, until undone on the account page. False for a link confirmed
    /// on the site whose grant never reached this device, which the account page lists all the
    /// same.
    pub was_confirmed: bool,
    /// The account page of the site a link under way here was at: one dropped, or one this
    /// device never finished ([`HostedLinkStage::Unfinished`]), which the reader may have
    /// confirmed on the site. `None` when no link was under way, also for a library linked here
    /// ([`HostedLinkStage::Linked`]), which abandoning leaves as it was.
    pub account_page: Option<String>,
    /// Whether the link forgotten was one the site had stopped accepting
    /// ([`HostedLinkStage::Revoked`]), so nothing of it is left there to undo.
    pub revoked: bool,
}

/// The file, beside the identity file, naming the site that answered it no longer accepts this
/// device's grant and a digest of that grant, until a link starts or is stored again, is
/// abandoned or left. The identity file has no room for it. It stands only while no grant is
/// stored here or the one stored is the grant it names.
pub(super) const REVOKED: &str = "sync-link-revoked";

/// What [`REVOKED`] holds.
struct RevokedMark {
    site: String,
    grant: String,
}

impl RevokedMark {
    fn new(site: &Origin, grant: &Grant) -> RevokedMark {
        RevokedMark {
            site: site.as_str().to_owned(),
            grant: digest(grant),
        }
    }

    /// Whether this stands for the link to `site` holding `grant`.
    fn stands(&self, site: &Origin, grant: Option<&Grant>) -> bool {
        self.site == site.as_str() && grant.is_none_or(|g| digest(g) == self.grant)
    }
}

pub(super) fn digest(grant: &Grant) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(grant.expose().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The site's account page.
fn account_page(site: &Origin) -> String {
    format!("{}/account", site.as_str())
}

/// Unix seconds `after` from now.
fn unix_after(after: Duration) -> i64 {
    let at = std::time::SystemTime::now() + after;
    at.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// A link being confirmed. In memory only: a restart forgets it, and the reader starts again.
pub(crate) struct PendingLink {
    site: Origin,
    server: Origin,
    library: LibraryId,
    /// For a link to a library this one moves to ([`Engine::start_hosted_remake`]), whose
    /// credentials are kept apart from the identity until the move: the library the caller saw
    /// this one sync with. Only such a link finishes a remake, and only from that library.
    moving_from: Option<LibraryId>,
    device_code: Zeroizing<String>,
    user_code: String,
    verification_uri: String,
    expires_at: i64,
    interval: Duration,
    next: Instant,
    expires: Instant,
    /// A grant the site gave that could not be stored yet; the next poll stores it rather than
    /// ask the site, which gives it only once.
    granted: Option<Grant>,
    /// The grant is stored, and the link kept until the remake it is `moving_from` is made.
    grant_stored: bool,
}

#[cfg(test)]
impl PendingLink {
    pub(super) fn interval(&self) -> Duration {
        self.interval
    }
}

/// What the status shows of a link being confirmed, kept apart so the status never waits on a
/// poll in progress.
#[derive(Debug, Clone)]
pub(crate) struct LinkShown {
    site: Origin,
    server: Origin,
    library: LibraryId,
    user_code: String,
    verification_uri: String,
    expires_at: i64,
}

impl PendingLink {
    /// A code still waiting for the reader, or a grant the site gave and that is not stored yet.
    fn under_way(&self) -> bool {
        self.granted.is_some() || Instant::now() < self.expires
    }

    fn shown(&self) -> LinkShown {
        LinkShown {
            site: self.site.clone(),
            server: self.server.clone(),
            library: self.library,
            user_code: self.user_code.clone(),
            verification_uri: self.verification_uri.clone(),
            expires_at: self.expires_at,
        }
    }
}

impl fmt::Debug for PendingLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLink")
            .field("site", &self.site)
            .field("server", &self.server)
            .field("library", &self.library)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

/// A device's name as the site takes it: 1 to 64 characters after trimming, with no control,
/// format, private-use, unassigned or surrogate code points and no line or paragraph separator.
fn site_label(device_label: &str) -> Result<String> {
    use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
    let label = label(device_label)?;
    let refused = label.chars().any(|c| {
        matches!(
            c.general_category(),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::PrivateUse
                | GeneralCategory::Unassigned
                | GeneralCategory::Surrogate
                | GeneralCategory::LineSeparator
                | GeneralCategory::ParagraphSeparator
        )
    });
    if refused {
        return Err(EngineError::InvalidInput(
            "a device label for the site holds no invisible or unassigned characters".into(),
        ));
    }
    Ok(label)
}

/// The site's endpoints, by name, for log lines.
#[derive(Debug, Clone, Copy)]
enum Endpoint {
    Start,
    Poll,
    Entitlement,
}

impl Endpoint {
    fn path(self) -> &'static str {
        match self {
            Endpoint::Start => "/api/link/start",
            Endpoint::Poll => "/api/link/poll",
            Endpoint::Entitlement => "/api/entitlement",
        }
    }
}

struct Reply {
    status: u16,
    retry_after: Option<u64>,
    body: Zeroizing<Vec<u8>>,
}

impl Reply {
    /// The site's name for a refusal, if it gave one this version can show.
    fn code(&self) -> Option<String> {
        #[derive(Deserialize)]
        struct Refusal {
            error: String,
        }
        let code = serde_json::from_slice::<Refusal>(&self.body).ok()?.error;
        let shown = !code.is_empty()
            && code.len() <= 40
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        shown.then_some(code)
    }

    fn json<T: for<'de> Deserialize<'de>>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|_| {
            tracing::debug!("the site's answer was not what this version reads");
            SyncError::SiteUnavailable.into()
        })
    }

    /// What a refusal the step does not handle itself means to the reader.
    fn refusal(&self) -> EngineError {
        let code = self.code();
        match (self.status, code.as_deref()) {
            (429, _) => SyncError::SiteBusy {
                retry_after: self.retry_after.unwrap_or(60),
            },
            (503, Some("busy")) => SyncError::SiteBusy {
                retry_after: self.retry_after.unwrap_or(1),
            },
            (401, _) => SyncError::LinkRevoked,
            (500.., _) => SyncError::SiteUnavailable,
            (status, code) => SyncError::SiteRefused {
                code: code.map_or_else(|| format!("status {status}"), str::to_owned),
            },
        }
        .into()
    }
}

/// Text the site sends that this device keeps or shows: printable ASCII, of a sane length.
fn plain(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && text.bytes().all(|b| b.is_ascii_graphic())
}

/// The hosted site, over HTTPS (or HTTP on this computer or a private network).
pub(crate) struct Site {
    client: reqwest::Client,
    origin: Origin,
}

struct Started {
    device_code: Zeroizing<String>,
    shown: HostedLinkStarted,
    interval: u64,
}

enum Polled {
    Pending,
    SlowDown,
    Busy(u64),
    Granted(Grant),
    Denied,
    Expired,
    Lost,
}

impl Site {
    pub(crate) fn new(origin: Origin) -> Result<Site> {
        origin.require_secure()?;
        let client = origin
            .client(builder(SITE_TIMEOUT, SITE_TIMEOUT, SITE_TIMEOUT))
            .build()?;
        Ok(Site { client, origin })
    }

    async fn post(
        &self,
        endpoint: Endpoint,
        body: Option<Zeroizing<Vec<u8>>>,
        grant: Option<&Grant>,
    ) -> Result<Reply> {
        let mut request = self
            .client
            .post(format!("{}{}", self.origin.as_str(), endpoint.path()));
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_vec());
        }
        if let Some(grant) = grant {
            request = request.bearer_auth(grant.expose());
        }
        let response = request.send().await.map_err(|e| {
            tracing::debug!(
                ?endpoint,
                timeout = e.is_timeout(),
                "the site did not answer"
            );
            EngineError::from(SyncError::SiteUnavailable)
        })?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|s| s.min(3600));
        let body = read_body(response, SITE_LIMIT).await.map_err(|failure| {
            tracing::debug!(?endpoint, status, %failure, "the site's answer was not read");
            EngineError::from(SyncError::SiteUnavailable)
        })?;
        if status != 200 {
            tracing::debug!(?endpoint, status, "the site refused a request");
        }
        Ok(Reply {
            status,
            retry_after,
            body: Zeroizing::new(body),
        })
    }

    async fn start(&self, library: LibraryId, label: &str) -> Result<Started> {
        #[derive(Deserialize)]
        struct Answer {
            device_code: String,
            user_code: String,
            verification_uri: String,
            expires_in: u64,
            interval: Option<u64>,
        }
        let body = serde_json::to_vec(&serde_json::json!({
            "library_id": library.to_hex(),
            "label": label,
        }))?;
        let reply = self
            .post(Endpoint::Start, Some(Zeroizing::new(body)), None)
            .await?;
        if reply.status != 200 {
            return Err(reply.refusal());
        }
        let answer: Answer = reply.json()?;
        let user_code_ok = !answer.user_code.is_empty()
            && answer.user_code.len() <= 16
            && answer
                .user_code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !plain(&answer.device_code, 512) || !user_code_ok || !self.ours(&answer.verification_uri)
        {
            tracing::debug!("the site's link answer was not what this version reads");
            return Err(SyncError::SiteUnavailable.into());
        }
        Ok(Started {
            device_code: Zeroizing::new(answer.device_code),
            shown: HostedLinkStarted {
                user_code: answer.user_code,
                verification_uri: answer.verification_uri,
                expires_in: answer.expires_in.clamp(1, 3600),
            },
            interval: answer.interval.unwrap_or(5).clamp(1, 60),
        })
    }

    /// Whether `uri` is a page of this site: a frontend opens it in the reader's browser.
    fn ours(&self, uri: &str) -> bool {
        Url::parse(uri).is_ok_and(|url| url.origin().ascii_serialization() == self.origin.as_str())
    }

    async fn poll(&self, device_code: &str, library: LibraryId) -> Result<Polled> {
        #[derive(Deserialize)]
        struct Answer {
            grant: String,
            library_id: String,
            token_type: String,
        }
        let body = serde_json::to_vec(&serde_json::json!({ "device_code": device_code }))?;
        let reply = self
            .post(Endpoint::Poll, Some(Zeroizing::new(body)), None)
            .await?;
        if reply.status == 200 {
            let answer: Answer = reply.json()?;
            if answer.token_type != TOKEN_TYPE
                || !plain(&answer.grant, 512)
                || LibraryId::from_hex(&answer.library_id) != Some(library)
            {
                tracing::debug!("the site's grant was not one this version takes");
                return Err(SyncError::SiteUnavailable.into());
            }
            return Ok(Polled::Granted(Grant::new(answer.grant)));
        }
        Ok(match (reply.status, reply.code().as_deref()) {
            (400, Some("authorization_pending")) => Polled::Pending,
            (400, Some("slow_down")) => Polled::SlowDown,
            (400, Some("access_denied")) => Polled::Denied,
            (400, Some("expired_token")) => Polled::Expired,
            (400, Some("invalid_grant")) => Polled::Lost,
            (429, _) => Polled::Busy(reply.retry_after.unwrap_or(60)),
            _ => return Err(reply.refusal()),
        })
    }

    /// A fresh token for `library`. Use it at once: it lives ten minutes.
    async fn token(&self, grant: &Grant, library: LibraryId) -> Result<Zeroizing<String>> {
        #[derive(Deserialize)]
        struct Answer {
            token: String,
            library_id: String,
        }
        let reply = self.post(Endpoint::Entitlement, None, Some(grant)).await?;
        if reply.status != 200 {
            return Err(reply.refusal());
        }
        let answer: Answer = reply.json()?;
        let token = Zeroizing::new(answer.token);
        if !plain(&token, 4096) || LibraryId::from_hex(&answer.library_id) != Some(library) {
            tracing::debug!("the site's token was not one this version takes");
            return Err(SyncError::SiteUnavailable.into());
        }
        Ok(token)
    }
}

impl Engine {
    /// Starts linking this library to a subscription on the hosted site at `site` (default
    /// [`DEFAULT_SITE`]), for the hosted sync server at `server` (default [`DEFAULT_SERVER`]).
    /// Show the reader [`HostedLinkStarted::user_code`] and open, or show,
    /// [`HostedLinkStarted::verification_uri`]; then call [`Engine::poll_hosted_link`] until it
    /// answers anything but [`HostedLink::Pending`].
    ///
    /// The library's credentials are stored first, so starting again, after a lost answer or an
    /// expired code, links the same library id. A library that already syncs with `server` is
    /// linked as it is, as when the site no longer accepts its earlier link
    /// ([`SyncError::LinkRevoked`]); one that syncs with any other server, the default included
    /// when `server` is `None`, is [`SyncError::AlreadyOn`].
    ///
    /// With no `site` named, the link goes to the site this library was last linked at for
    /// `server`, or else to [`DEFAULT_SITE`] when `server` is the one it hosts; for any other
    /// server it is [`SyncError::SiteNeeded`], since a site does not say which server it hosts.
    /// [`SyncError::LinkUnderWay`] while a code is waiting for the reader or a confirmed link's
    /// grant is held and sync is not on yet: [`Engine::poll_hosted_link`] carries it on, and
    /// [`Engine::abandon_hosted_link`] drops it.
    pub async fn start_hosted_link(
        &self,
        device_label: &str,
        site: Option<&str>,
        server: Option<&str>,
    ) -> Result<HostedLinkStarted> {
        let site = site.map(Origin::parse_site).transpose()?;
        self.start_hosted_link_at(device_label, site, server).await
    }

    async fn start_hosted_link_at(
        &self,
        device_label: &str,
        named: Option<Origin>,
        server: Option<&str>,
    ) -> Result<HostedLinkStarted> {
        self.refuse_in_memory()?;
        let device_label = site_label(device_label)?;
        let server = Origin::parse(server.unwrap_or(DEFAULT_SERVER))?;
        server.require_secure()?;
        if let Some(named) = &named {
            named.require_secure()?;
        }
        let mut link = self.sync.link.lock().await;
        if link.as_ref().is_some_and(PendingLink::under_way) {
            return Err(SyncError::LinkUnderWay.into());
        }
        *self
            .sync
            .link_shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let (site, library) = {
            let _held = self.sync.held.lock().await;
            let _lock = self.sync_lock()?;
            if self.sync_installed().await? {
                let identity = match self.identities().read().await? {
                    Stored::Found(identity) => identity,
                    Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
                    Stored::Missing | Stored::Unreadable => {
                        return Err(SyncError::NeedsCredentials.into());
                    }
                };
                if server != identity.origin {
                    return Err(SyncError::AlreadyOn.into());
                }
                let stored = linked(&identity).map(|h| h.site);
                let site = Site::new(site_for(named, stored, &server)?)?;
                (site, identity.credentials.library_id())
            } else {
                if Box::pin(self.grant_stored()).await? {
                    return Err(SyncError::LinkUnderWay.into());
                }
                let (credentials, hosted) = match self.unfinished(&server, Purpose::Create).await? {
                    Some(stored) => stored,
                    None => (
                        fongo_sync_client::Credentials::for_new_library().map_err(engine_error)?,
                        None,
                    ),
                };
                let stored = hosted.filter(|h| h.server == server);
                let site = Site::new(site_for(named, stored.map(|h| h.site), &server)?)?;
                let identity = Identity {
                    hosted: Some(Hosted {
                        site: site.origin.clone(),
                        server: server.clone(),
                        grant: None,
                    }),
                    origin: server.clone(),
                    device_label: device_label.clone(),
                    credentials,
                    purpose: Purpose::Create,
                    registration: Registration::Pending,
                    format: 0,
                };
                self.identities().write(&identity).await?;
                (site, identity.credentials.library_id())
            }
        };
        self.begin_link(&mut link, site, server, library, &device_label, None)
            .await
    }

    /// Asks the site for a code for `library` and keeps the link under way.
    async fn begin_link(
        &self,
        link: &mut Option<PendingLink>,
        site: Site,
        server: Origin,
        library: LibraryId,
        device_label: &str,
        moving_from: Option<LibraryId>,
    ) -> Result<HostedLinkStarted> {
        let started = site.start(library, device_label).await?;
        self.forget_revoked_site()?;
        let now = Instant::now();
        let pending = PendingLink {
            site: site.origin,
            server,
            library,
            moving_from,
            device_code: started.device_code,
            user_code: started.shown.user_code.clone(),
            verification_uri: started.shown.verification_uri.clone(),
            expires_at: unix_after(seconds(started.shown.expires_in)),
            interval: seconds(started.interval),
            next: now + seconds(started.interval),
            expires: now + seconds(started.shown.expires_in),
            granted: None,
            grant_stored: false,
        };
        *self
            .sync
            .link_shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pending.shown());
        *link = Some(pending);
        Ok(started.shown)
    }

    /// Starts making this hosted library anew through its site, for a library its server deleted
    /// or that its devices leave for another: a new library is linked to a subscription the reader
    /// confirms on the site, as [`Engine::start_hosted_link`] links one, and once the reader
    /// confirms, [`Engine::poll_hosted_link`] creates it on the hosted server with a token for it
    /// and moves this library to it, as [`Engine::remake_sync_library`] does, answering
    /// [`HostedLink::Linked`] with the new library's recovery code. The other devices follow it
    /// with [`Engine::follow_sync_library`]. A link's tokens are for the library it was made for,
    /// so the old link cannot make the new library.
    ///
    /// `library` is the library the caller saw this one sync with, as there. The new library's
    /// credentials are stored first, so starting again, after an expired code or a failure,
    /// links and makes the same library. With no `site` named, the link goes to the site this
    /// library is linked at. Once confirmed, the link stays under way until the library is made
    /// or the link abandoned, and only a poll of it makes the library: not a poll with no link
    /// under way, nor a link started later for this library. It moves this library only while
    /// it syncs with `library`, else [`SyncError::LibraryChanged`]. [`SyncError::NotLinked`]
    /// when this library has no link to a site for the server it syncs with: remake it with a
    /// token instead.
    pub async fn start_hosted_remake(
        &self,
        device_label: &str,
        site: Option<&str>,
        library: &str,
    ) -> Result<HostedLinkStarted> {
        self.refuse_in_memory()?;
        let device_label = site_label(device_label)?;
        let named = site.map(Origin::parse_site).transpose()?;
        if let Some(named) = &named {
            named.require_secure()?;
        }
        let seen = LibraryId::from_hex(library).ok_or_else(|| {
            EngineError::InvalidInput("a library id is 32 hexadecimal digits".into())
        })?;
        let mut link = self.sync.link.lock().await;
        if link.as_ref().is_some_and(PendingLink::under_way) {
            return Err(SyncError::LinkUnderWay.into());
        }
        *self
            .sync
            .link_shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let (site, server, library) = {
            let _held = self.sync.held.lock().await;
            let _lock = self.sync_lock()?;
            if !self.sync_installed().await? {
                return Err(SyncError::Off.into());
            }
            let current = match self.identities().read().await? {
                Stored::Found(identity) => identity,
                Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
                Stored::Missing | Stored::Unreadable => {
                    return Err(SyncError::NeedsCredentials.into());
                }
            };
            if current.credentials.library_id() != seen {
                return Err(SyncError::LibraryChanged.into());
            }
            let Some(hosted) = linked(&current) else {
                return Err(SyncError::NotLinked.into());
            };
            let server = current.origin.clone();
            let site = Site::new(site_for(named, Some(hosted.site), &server)?)?;
            let next = self.next_identities();
            let stored = match next.read().await? {
                Stored::Found(stored)
                    if stored.origin == server && stored.purpose == Purpose::Create =>
                {
                    Some(stored)
                }
                Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
                _ => None,
            };
            let hosted = Some(Hosted {
                site: site.origin.clone(),
                server: server.clone(),
                grant: None,
            });
            let library = match stored {
                Some(stored)
                    if stored
                        .hosted
                        .as_ref()
                        .is_some_and(|h| h.site == site.origin) =>
                {
                    stored.credentials.library_id()
                }
                Some(mut stored) => {
                    stored.hosted = hosted;
                    next.write(&stored).await?;
                    stored.credentials.library_id()
                }
                None => {
                    if self.next_create_sent()? {
                        return Err(SyncError::RemakeUnfinished.into());
                    }
                    self.drop_next().await?;
                    let identity = Identity {
                        hosted,
                        origin: server.clone(),
                        device_label: device_label.clone(),
                        credentials: fongo_sync_client::Credentials::for_new_library()
                            .map_err(engine_error)?,
                        purpose: Purpose::Create,
                        registration: Registration::Pending,
                        format: 0,
                    };
                    next.write(&identity).await?;
                    identity.credentials.library_id()
                }
            };
            (site, server, library)
        };
        self.begin_link(&mut link, site, server, library, &device_label, Some(seen))
            .await
    }

    /// Asks the site once whether the reader confirmed the link [`Engine::start_hosted_link`]
    /// began, first waiting out the interval the site asked for, so a frontend may call it in a
    /// loop. Confirmed, it stores the site's grant, fetches a token with it and creates the
    /// library on the hosted server, answering [`HostedLink::Linked`] with the recovery code.
    ///
    /// Safe to repeat after any failure: a failure while polling keeps the link, and one after
    /// the grant is stored (creating, say) is finished by calling this again, also after a
    /// restart. A remake ([`Engine::start_hosted_remake`]) is finished only by its own link under
    /// way in this engine, which is kept until the library is made: after a restart, start it
    /// again. [`SyncError::NotLinked`] when no link was started and no grant is stored;
    /// [`SyncError::LinkLost`] when the site no longer knows the link.
    pub async fn poll_hosted_link(&self) -> Result<HostedLink> {
        self.poll_hosted_link_with(HttpTransport::new).await
    }

    pub(crate) async fn poll_hosted_link_with<T: Transport>(
        &self,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<HostedLink> {
        let mut link = self.sync.link.lock().await;
        let Some(pending) = link.as_mut() else {
            drop(link);
            return self.finish_hosted_link(transport).await;
        };
        if pending.granted.is_none() {
            if Instant::now() >= pending.expires {
                *link = None;
                return Ok(HostedLink::Expired);
            }
            tokio::time::sleep_until(pending.next.min(pending.expires)).await;
            if Instant::now() >= pending.expires {
                *link = None;
                return Ok(HostedLink::Expired);
            }
            let site = Site::new(pending.site.clone())?;
            let polled = site.poll(&pending.device_code, pending.library).await;
            pending.next = Instant::now() + pending.interval;
            match polled? {
                Polled::Pending => return Ok(HostedLink::Pending),
                Polled::SlowDown => {
                    pending.interval += seconds(SLOW_DOWN);
                    pending.next = Instant::now() + pending.interval;
                    return Ok(HostedLink::Pending);
                }
                Polled::Busy(retry_after) => {
                    pending.next = Instant::now() + pending.interval.max(seconds(retry_after));
                    return Ok(HostedLink::Pending);
                }
                Polled::Denied => {
                    *link = None;
                    return Ok(HostedLink::Denied);
                }
                Polled::Expired => {
                    *link = None;
                    return Ok(HostedLink::Expired);
                }
                Polled::Lost => {
                    *link = None;
                    return Err(SyncError::LinkLost.into());
                }
                Polled::Granted(grant) => pending.granted = Some(grant),
            }
        }
        let (site, server, library, moving_from) = (
            pending.site.clone(),
            pending.server.clone(),
            pending.library,
            pending.moving_from,
        );
        if let Some(grant) = pending.granted.clone().filter(|_| !pending.grant_stored) {
            match self
                .store_grant(site, server, library, grant, moving_from.is_some())
                .await
            {
                Err(EngineError::Sync(SyncError::LinkLost)) => {
                    *link = None;
                    return Err(SyncError::LinkLost.into());
                }
                stored => stored?,
            }
            pending.grant_stored = true;
        }
        if let Some(seen) = moving_from {
            // Kept, with its grant, until the library is made: a poll after a failure tries
            // again, and nothing else finishes a remake.
            let finished = self.finish_hosted_remake(library, seen, transport).await;
            if matches!(
                finished,
                Ok(_)
                    | Err(EngineError::Sync(
                        SyncError::LinkLost | SyncError::LibraryChanged
                    ))
            ) {
                *link = None;
            }
            return finished;
        }
        *link = None;
        drop(link);
        self.finish_hosted_link(transport).await
    }

    /// Whether the site gave this engine a grant that could not be stored yet, as when the
    /// keychain was locked or the data directory refused a write; not a remake's grant stored and
    /// waiting for its library to be made. It lives in memory only and the site never gives it
    /// again, so a frontend keeps calling [`Engine::poll_hosted_link`], which stores it, rather
    /// than give up or exit.
    pub async fn hosted_grant_waiting(&self) -> bool {
        self.sync
            .link
            .lock()
            .await
            .as_ref()
            .is_some_and(|l| l.granted.is_some() && !l.grant_stored)
    }

    /// This device's link to a hosted site, if it has one or one is under way: the site, its
    /// account page, and where the link stands. `None` when nothing was linked here. Never waits
    /// for a poll in progress, and never reads the system keychain: whether a grant is stored is
    /// marked in the identity file beside the secrets, and a revocation the site answered stands
    /// while [`REVOKED`] names the site.
    pub async fn hosted_link_status(&self) -> Result<Option<HostedLinkStatus>> {
        let header = match self.identities().peek()? {
            Stored::Found(header) => header,
            _ => return Ok(None),
        };
        let status = |site: &Origin, server: &Origin, stage, remake_waiting| {
            Some(HostedLinkStatus {
                site: site.as_str().to_owned(),
                server: server.as_str().to_owned(),
                account_page: account_page(site),
                stage,
                remake_waiting,
            })
        };
        let waiting = |shown: &LinkShown| HostedLinkStage::Waiting {
            user_code: shown.user_code.clone(),
            verification_uri: shown.verification_uri.clone(),
            expires_at: shown.expires_at,
        };
        let pending = match self.sync.link.try_lock() {
            Ok(link) => link.as_ref().and_then(|l| {
                let stage = if l.granted.is_some() {
                    Some(HostedLinkStage::Confirmed)
                } else if Instant::now() < l.expires {
                    Some(waiting(&l.shown()))
                } else {
                    None
                };
                stage.map(|stage| (l.shown(), stage))
            }),
            Err(_) => self
                .sync
                .link_shown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .filter(|shown| unix_after(Duration::ZERO) < shown.expires_at)
                .map(|shown| (shown.clone(), waiting(shown))),
        };
        // A link for a library this one moves to shows as this library's.
        let (moving_to, remaking) = match self.next_identities().peek() {
            Ok(Stored::Found(next)) => (Some(next.library), next.hosted.is_some()),
            _ => (None, false),
        };
        if let Some((shown, stage)) = pending.filter(|(shown, _)| {
            shown.library == header.library || Some(shown.library) == moving_to
        }) {
            return Ok(status(&shown.site, &shown.server, Some(stage), false));
        }
        let Some((site, server)) = header.hosted.as_ref().filter(|(_, s)| *s == header.origin)
        else {
            return Ok(None);
        };
        let installed = self.sync_installed().await?;
        // A mark naming the site stands here whatever grant is stored: telling which is stored
        // would read the keychain. One beside a grant stored since goes at the next sync or open.
        let revoked = self.revoked_mark()?.is_some_and(|m| m.stands(site, None));
        let stage = if revoked {
            Some(HostedLinkStage::Revoked)
        } else {
            header.grant_stored.map(|stored| match (stored, installed) {
                (true, true) => HostedLinkStage::Linked,
                (true, false) => HostedLinkStage::Confirmed,
                (false, _) => HostedLinkStage::Unfinished,
            })
        };
        Ok(status(site, server, stage, remaking))
    }

    /// The name this device gave the site when its link was started, for a status shown while
    /// sync is off: the link under way knows it before the library has a device. `None` when
    /// this device has no link and none is stored. Reads no secret.
    pub fn hosted_link_device_label(&self) -> Result<Option<String>> {
        Ok(match self.identities().peek()? {
            Stored::Found(header) if header.hosted.is_some() => Some(header.device_label),
            _ => None,
        })
    }

    /// Drops a link under way: the code waiting for the reader, and a grant held in memory.
    /// While sync is off it also forgets the credentials the link stored for the library, with
    /// any grant stored with them, so the next link is for a new library id. Nothing is sent to
    /// the site, which has no way to be told: a link the reader confirmed stays listed there,
    /// and the library stays paid for by the subscription they chose, until they undo it on the
    /// account page ([`HostedLinkAbandoned::was_confirmed`]). While sync is on, a link that
    /// holds no grant, or one the site revoked, is forgotten and the library kept; a link that
    /// works is kept, and a remake under way ([`Engine::start_hosted_remake`]) comes to nothing:
    /// its new library's credentials go unless a create went out with them, which leaves them,
    /// for the same library the next time, and forgets its grant. [`SyncError::KeychainUnavailable`] when the keychain holding the stored secrets
    /// cannot be asked to remove them: nothing was changed.
    pub async fn abandon_hosted_link(&self) -> Result<HostedLinkAbandoned> {
        let mut link = self.sync.link.lock().await;
        let _finishing = self.sync.finishing.lock().await;
        let _held = self.sync.held.lock().await;
        let _lock = self.sync_lock()?;
        let mut stored = None;
        let mut kept = None;
        let installed = self.sync_installed().await?;
        let mut revoked = false;
        let remade = if installed {
            self.abandon_remake().await?
        } else {
            None
        };
        match self.identities().peek()? {
            Stored::Newer if !installed => return Err(SyncError::SchemaMismatch.into()),
            Stored::Found(header)
                if !installed
                    && header.registration == Registration::Pending
                    && header.hosted.is_some() =>
            {
                let grant_stored = Box::pin(self.grant_stored()).await?;
                if let Some((site, _)) = &header.hosted {
                    revoked = self.revocation_stands(site, header.grant_stored).await?;
                }
                self.identities().remove_whole().await?;
                stored = header
                    .hosted
                    .map(|(site, _)| (site, grant_stored && !revoked));
            }
            Stored::Found(header) if installed && header.hosted.is_some() => {
                if let Some((site, _)) = &header.hosted {
                    revoked = self.revocation_stands(site, header.grant_stored).await?;
                }
                if revoked || !Box::pin(self.grant_stored()).await? {
                    let Stored::Found(mut identity) = self.identities().read().await? else {
                        return Err(SyncError::NeedsCredentials.into());
                    };
                    kept = identity.hosted.take().map(|h| h.site);
                    self.identities().write(&identity).await?;
                }
            }
            Stored::Found(header) if !installed => {
                kept = header.hosted.map(|(site, _)| site);
            }
            _ => {}
        }
        self.forget_revoked_site()?;
        let pending = link.take();
        *self
            .sync
            .link_shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let was_confirmed = pending.as_ref().is_some_and(|l| l.granted.is_some())
            || stored.as_ref().is_some_and(|(_, grant)| *grant)
            || remade.is_some();
        let site = pending
            .map(|l| l.site)
            .or(stored.map(|(site, _)| site))
            .or(remade)
            .or(kept);
        Ok(HostedLinkAbandoned {
            was_confirmed,
            account_page: site.as_ref().map(account_page),
            revoked,
        })
    }

    /// Drops what a remake under way stored, so that nothing more comes of it: credentials no
    /// create went out with go with their keychain item; ones a create went out with stay, since
    /// the library it made may exist, for the same library the next time, without a grant, so
    /// no later poll makes it. Answers the site of a remake the site confirmed.
    async fn abandon_remake(&self) -> Result<Option<Origin>> {
        let next = self.next_identities();
        let mut stored = match next.read().await? {
            Stored::Found(stored) if stored.purpose == Purpose::Create => stored,
            _ => return Ok(None),
        };
        let confirmed = stored
            .hosted
            .as_ref()
            .filter(|h| h.grant.is_some())
            .map(|h| h.site.clone());
        if !self.next_create_sent()? {
            self.drop_next().await?;
        } else if let Some(hosted) = stored.hosted.as_mut()
            && hosted.grant.take().is_some()
        {
            next.write(&stored).await?;
        }
        Ok(confirmed)
    }

    fn revoked_mark(&self) -> Result<Option<RevokedMark>> {
        match std::fs::read_to_string(self.data_dir().join(REVOKED)) {
            Ok(text) => Ok(text.split_once('\n').map(|(site, grant)| RevokedMark {
                site: site.to_owned(),
                grant: grant.trim_end().to_owned(),
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn forget_revoked_site(&self) -> Result<()> {
        match std::fs::remove_file(self.data_dir().join(REVOKED)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Whether the link to `site` stored here is one the site revoked: [`REVOKED`] names the site
    /// and no grant is stored, or the one it names. Reads the keychain only where a grant may be
    /// stored beside the mark.
    async fn revocation_stands(&self, site: &Origin, grant_stored: Option<bool>) -> Result<bool> {
        let Some(mark) = self.revoked_mark()? else {
            return Ok(false);
        };
        if grant_stored == Some(false) {
            return Ok(mark.stands(site, None));
        }
        Ok(match self.identities().read().await? {
            Stored::Found(identity) => mark.stands(
                site,
                identity.hosted.as_ref().and_then(|h| h.grant.as_ref()),
            ),
            _ => mark.stands(site, None),
        })
    }

    /// Records that `site` no longer accepts `grant`, and forgets that grant, under the sync
    /// lock and only while it is the grant stored here: a link stored since, by this engine or
    /// another, is left as it is. While another engine holds the lock the mark is written without
    /// it, beside the grant, and this engine's next open or sync forgets the grant; a link
    /// another engine stores between the two is marked revoked until then.
    pub(super) async fn revoked(&self, site: &Origin, grant: &Grant) -> Result<()> {
        let mark = RevokedMark::new(site, grant);
        let _held = self.sync.held.lock().await;
        let lock = match self.sync_lock() {
            Ok(lock) => Some(lock),
            Err(EngineError::Sync(SyncError::Busy)) => None,
            Err(e) => return Err(e),
        };
        let Stored::Found(mut identity) = self.identities().read().await? else {
            return Ok(());
        };
        let Some(hosted) = identity.hosted.as_mut().filter(|h| {
            h.grant
                .as_ref()
                .is_some_and(|g| g.expose() == grant.expose())
        }) else {
            return Ok(());
        };
        if lock.is_none() {
            return self.write_revoked_mark(&mark);
        }
        // The mark first: a stop between the two leaves it beside the grant it names, which the
        // next open or sync forgets.
        self.write_revoked_mark(&mark)?;
        hosted.grant = None;
        self.identities().write(&identity).await
    }

    fn write_revoked_mark(&self, mark: &RevokedMark) -> Result<()> {
        std::fs::create_dir_all(self.data_dir())?;
        std::fs::write(
            self.data_dir().join(REVOKED),
            format!("{}\n{}\n", mark.site, mark.grant),
        )?;
        Ok(())
    }

    /// Forgets the grant a site revoked while another engine held the sync lock, when the
    /// library opens and no other engine holds it. Best effort: the next sync forgets it too.
    pub(crate) async fn forget_grant_revoked_at_open(&self) {
        if !matches!(self.revoked_mark(), Ok(Some(_))) {
            return;
        }
        let Ok(_held) = self.sync.held.try_lock() else {
            return;
        };
        let Ok(_lock) = self.sync_lock() else {
            return;
        };
        let forgotten = match self.identities().read().await {
            Ok(Stored::Found(mut identity)) => self.forget_grant_revoked(&mut identity).await,
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = forgotten {
            tracing::warn!(error = %error, "could not forget a grant the site revoked");
        }
    }

    /// Forgets the grant [`REVOKED`] names, if it is the one stored; a mark beside another grant,
    /// stored since, is dropped. Called holding the sync lock.
    pub(super) async fn forget_grant_revoked(&self, identity: &mut Identity) -> Result<()> {
        let Some(mark) = self.revoked_mark()? else {
            return Ok(());
        };
        let Some(hosted) = identity
            .hosted
            .as_mut()
            .filter(|h| h.site.as_str() == mark.site)
        else {
            return Ok(());
        };
        match &hosted.grant {
            Some(grant) if mark.stands(&hosted.site, Some(grant)) => {
                hosted.grant = None;
                self.identities().write(identity).await
            }
            Some(_) => self.forget_revoked_site(),
            None => Ok(()),
        }
    }

    /// Whether the identity stored here holds a hosted site's grant. Reads the keychain only
    /// for a file written without that mark.
    async fn grant_stored(&self) -> Result<bool> {
        Ok(match self.identities().peek()? {
            // The mark is written after the keychain item, so a stop between the two leaves it
            // saying no grant while the item holds one: only "yes" is trusted without a read.
            Stored::Found(header) if header.grant_stored == Some(true) => true,
            Stored::Found(_) => matches!(
                self.identities().read().await?,
                Stored::Found(identity)
                    if identity.hosted.as_ref().is_some_and(|h| h.grant.is_some())
            ),
            _ => false,
        })
    }

    /// [`SyncError::LinkUnderWay`] while a link is under way in this engine, or a confirmed
    /// link's grant is stored, whatever server it is for: a create or join while sync is off
    /// would replace it. Asked under the sync lock.
    pub(super) async fn refuse_link_under_way(&self) -> Result<()> {
        let in_memory = match self.sync.link.try_lock() {
            Ok(link) => link.as_ref().is_some_and(PendingLink::under_way),
            Err(_) => true,
        };
        if in_memory || self.grant_stored().await? {
            return Err(SyncError::LinkUnderWay.into());
        }
        Ok(())
    }

    /// Stores the grant with the identity it was given for, under the sync lock: the stored
    /// identity of the library moved to, for a link `moving` there.
    async fn store_grant(
        &self,
        site: Origin,
        server: Origin,
        library: LibraryId,
        grant: Grant,
        moving: bool,
    ) -> Result<()> {
        let _held = self.sync.held.lock().await;
        let _lock = self.sync_lock()?;
        let store = if moving {
            self.next_identities()
        } else {
            // Before the grant: a stop between the two leaves no mark naming a grant that works.
            self.forget_revoked_site()?;
            self.identities()
        };
        let mut identity = match store.read().await? {
            Stored::Found(identity)
                if identity.credentials.library_id() == library && identity.origin == server =>
            {
                identity
            }
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            _ => return Err(SyncError::LinkLost.into()),
        };
        identity.hosted = Some(Hosted {
            site,
            server,
            grant: Some(grant),
        });
        store.write(&identity).await
    }

    /// Creates the library a stored grant linked, with a token fetched now; or answers its
    /// recovery code where it already syncs.
    async fn finish_hosted_link<T: Transport>(
        &self,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<HostedLink> {
        // One finish at a time, so a second poll waits and then finds the library created.
        let _finishing = self.sync.finishing.lock().await;
        let identity = match self.identities().read().await? {
            Stored::Found(identity) => identity,
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            Stored::Missing | Stored::Unreadable => return Err(SyncError::NotLinked.into()),
        };
        let Some(Hosted {
            site,
            grant: Some(grant),
            ..
        }) = linked(&identity)
        else {
            return Err(SyncError::NotLinked.into());
        };
        if self.sync_installed().await? {
            return Ok(HostedLink::Linked(self.sync_recovery_code().await?));
        }
        if identity.purpose != Purpose::Create {
            return Err(SyncError::NotLinked.into());
        }
        let token = match Site::new(site.clone())?
            .token(&grant, identity.credentials.library_id())
            .await
        {
            Err(EngineError::Sync(SyncError::LinkRevoked)) => {
                self.revoked(&site, &grant).await?;
                return Err(SyncError::LinkRevoked.into());
            }
            token => token?,
        };
        let transport = transport(identity.origin.clone())?;
        let code = self
            .create_via(
                identity.origin.clone(),
                &identity.device_label,
                Some(&token),
                &transport,
                true,
            )
            .await?;
        Ok(HostedLink::Linked(code))
    }

    /// Creates `library`, which the remake under way linked, with a token fetched now with the
    /// grant stored with its credentials, and moves this library to it from `seen`, the library
    /// the caller saw when it started the remake. The caller holds the link under way.
    async fn finish_hosted_remake<T: Transport>(
        &self,
        library: LibraryId,
        seen: LibraryId,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<HostedLink> {
        let _finishing = self.sync.finishing.lock().await;
        if self.library_here() == Some(library.to_hex()) {
            return Ok(HostedLink::Linked(self.sync_recovery_code().await?));
        }
        let next = match self.next_identities().read().await? {
            Stored::Found(next)
                if next.credentials.library_id() == library && next.purpose == Purpose::Create =>
            {
                next
            }
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            _ => return Err(SyncError::LinkLost.into()),
        };
        let Some(Hosted {
            site,
            grant: Some(grant),
            ..
        }) = linked(&next)
        else {
            return Err(SyncError::LinkLost.into());
        };
        let token = Site::new(site)?.token(&grant, library).await?;
        let transport = transport(next.origin.clone())?;
        let seen = seen.to_hex();
        let asked = MoveAsked {
            origin: next.origin.clone(),
            device_label: &next.device_label,
            seen: &seen,
            joining: Joining::Made {
                entitlement: Some(&token),
            },
        };
        let code = Box::pin(self.move_via(asked, &transport)).await?;
        Ok(HostedLink::Linked(code))
    }

    /// Renews the library through its link to the hosted site: fetches a token with the stored
    /// grant and presents it to the sync server at once, answering the library's standing after
    /// it. The site pushes renewals to the server itself; this is for when the reader wants it
    /// now. [`SyncError::NotLinked`] when this device holds no link (renew with a token
    /// instead, or link it); [`SyncError::LinkRevoked`] when the site no longer accepts it,
    /// after which the status says [`HostedLinkStage::Revoked`] and the grant is forgotten, at
    /// once or, while another engine holds the sync lock, when the library next opens or syncs.
    /// A link the site revoked answers [`SyncError::LinkRevoked`] again without asking the site,
    /// until it is made again or abandoned.
    pub async fn renew_hosted_library(&self) -> Result<SyncStanding> {
        self.renew_hosted_library_with(HttpTransport::new).await
    }

    pub(crate) async fn renew_hosted_library_with<T: Transport>(
        &self,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<SyncStanding> {
        let identity = self.syncing().await?;
        if let (Some(mark), Some(hosted)) = (self.revoked_mark()?, &identity.hosted)
            && mark.stands(&hosted.site, hosted.grant.as_ref())
        {
            return Err(SyncError::LinkRevoked.into());
        }
        let Some(Hosted {
            site,
            grant: Some(grant),
            ..
        }) = linked(&identity)
        else {
            return Err(SyncError::NotLinked.into());
        };
        let token = match Site::new(site.clone())?
            .token(&grant, identity.credentials.library_id())
            .await
        {
            Err(EngineError::Sync(SyncError::LinkRevoked)) => {
                self.revoked(&site, &grant).await?;
                return Err(SyncError::LinkRevoked.into());
            }
            token => token?,
        };
        let transport = transport(identity.origin.clone())?;
        self.present_sync_entitlement_via(&identity, &token, &transport)
            .await
    }
}

/// The site a link for `server` goes to: the one named, else the one stored, else the default
/// site for the server it hosts. No site says which server it hosts, so no other pairing is
/// assumed.
fn site_for(named: Option<Origin>, stored: Option<Origin>, server: &Origin) -> Result<Origin> {
    let default_site = Origin::parse_site(DEFAULT_SITE)?;
    let hosts_default = *server == Origin::parse(DEFAULT_SERVER)?;
    match named.or(stored) {
        Some(site) if site != default_site || hosts_default => Ok(site),
        None if hosts_default => Ok(default_site),
        _ => Err(SyncError::SiteNeeded.into()),
    }
}

/// The identity's link, if it was made for the server the library syncs with: a token goes to
/// no other.
pub(super) fn linked(identity: &Identity) -> Option<Hosted> {
    identity
        .hosted
        .clone()
        .filter(|h| h.server == identity.origin)
}
