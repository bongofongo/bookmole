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

/// A link being confirmed. In memory only: a restart forgets it, and the reader starts again.
pub(crate) struct PendingLink {
    site: Origin,
    server: Origin,
    library: LibraryId,
    device_code: Zeroizing<String>,
    interval: Duration,
    next: Instant,
    expires: Instant,
    /// A grant the site gave that could not be stored yet; the next poll stores it rather than
    /// ask the site, which gives it only once.
    granted: Option<Grant>,
}

#[cfg(test)]
impl PendingLink {
    pub(super) fn interval(&self) -> Duration {
        self.interval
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
    pub async fn start_hosted_link(
        &self,
        device_label: &str,
        site: Option<&str>,
        server: Option<&str>,
    ) -> Result<HostedLinkStarted> {
        let site = Site::new(Origin::parse_site(site.unwrap_or(DEFAULT_SITE))?)?;
        self.start_hosted_link_at(device_label, site, server).await
    }

    async fn start_hosted_link_at(
        &self,
        device_label: &str,
        site: Site,
        server: Option<&str>,
    ) -> Result<HostedLinkStarted> {
        self.refuse_in_memory()?;
        let device_label = site_label(device_label)?;
        let server = Origin::parse(server.unwrap_or(DEFAULT_SERVER))?;
        server.require_secure()?;
        let mut link = self.sync.link.lock().await;
        let library = {
            let _held = self.sync.held.lock().await;
            let _lock = self.sync_lock()?;
            let identity = if self.sync_installed().await? {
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
                Identity {
                    hosted: Some(hosted_at(identity.hosted.clone(), &site.origin, &server)),
                    ..*identity
                }
            } else {
                let (credentials, hosted) = match self.unfinished(&server, Purpose::Create).await? {
                    Some(stored) => stored,
                    None => (
                        fongo_sync_client::Credentials::for_new_library().map_err(engine_error)?,
                        None,
                    ),
                };
                Identity {
                    hosted: Some(hosted_at(hosted, &site.origin, &server)),
                    origin: server.clone(),
                    device_label: device_label.clone(),
                    credentials,
                    purpose: Purpose::Create,
                    registration: Registration::Pending,
                    format: 0,
                }
            };
            self.identities().write(&identity).await?;
            identity.credentials.library_id()
        };
        let started = site.start(library, &device_label).await?;
        let now = Instant::now();
        *link = Some(PendingLink {
            site: site.origin,
            server,
            library,
            device_code: started.device_code,
            interval: seconds(started.interval),
            next: now + seconds(started.interval),
            expires: now + seconds(started.shown.expires_in),
            granted: None,
        });
        Ok(started.shown)
    }

    /// Asks the site once whether the reader confirmed the link [`Engine::start_hosted_link`]
    /// began, first waiting out the interval the site asked for, so a frontend may call it in a
    /// loop. Confirmed, it stores the site's grant, fetches a token with it and creates the
    /// library on the hosted server, answering [`HostedLink::Linked`] with the recovery code.
    ///
    /// Safe to repeat after any failure: a failure while polling keeps the link, and one after
    /// the grant is stored (creating, say) is finished by calling this again, also after a
    /// restart. [`SyncError::NotLinked`] when no link was started and no grant is stored;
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
        let (site, server, library) = (
            pending.site.clone(),
            pending.server.clone(),
            pending.library,
        );
        if let Some(grant) = pending.granted.clone() {
            match self.store_grant(site, server, library, grant).await {
                Err(EngineError::Sync(SyncError::LinkLost)) => {
                    *link = None;
                    return Err(SyncError::LinkLost.into());
                }
                stored => stored?,
            }
        }
        *link = None;
        drop(link);
        self.finish_hosted_link(transport).await
    }

    /// Whether the site gave this engine a grant that could not be stored yet, as when the
    /// keychain was locked or the data directory refused a write. It lives in memory only and the
    /// site never gives it again, so a frontend keeps calling [`Engine::poll_hosted_link`],
    /// which stores it, rather than give up or exit.
    pub async fn hosted_grant_waiting(&self) -> bool {
        self.sync
            .link
            .lock()
            .await
            .as_ref()
            .is_some_and(|l| l.granted.is_some())
    }

    /// Stores the grant with the identity it was given for, under the sync lock.
    async fn store_grant(
        &self,
        site: Origin,
        server: Origin,
        library: LibraryId,
        grant: Grant,
    ) -> Result<()> {
        let _held = self.sync.held.lock().await;
        let _lock = self.sync_lock()?;
        let mut identity = match self.identities().read().await? {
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
        self.identities().write(&identity).await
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
        let token = Site::new(site)?
            .token(&grant, identity.credentials.library_id())
            .await?;
        let transport = transport(identity.origin.clone())?;
        let code = self
            .create_entitled_via(
                identity.origin.clone(),
                &identity.device_label,
                Some(&token),
                &transport,
            )
            .await?;
        Ok(HostedLink::Linked(code))
    }

    /// Renews the library through its link to the hosted site: fetches a token with the stored
    /// grant and presents it to the sync server at once, answering the library's standing after
    /// it. The site pushes renewals to the server itself; this is for when the reader wants it
    /// now. [`SyncError::NotLinked`] when this device holds no link (renew with a token
    /// instead, or link it); [`SyncError::LinkRevoked`] when the site no longer accepts it.
    pub async fn renew_hosted_library(&self) -> Result<SyncStanding> {
        self.renew_hosted_library_with(HttpTransport::new).await
    }

    pub(crate) async fn renew_hosted_library_with<T: Transport>(
        &self,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<SyncStanding> {
        let identity = self.syncing().await?;
        let Some(Hosted {
            site,
            grant: Some(grant),
            ..
        }) = linked(&identity)
        else {
            return Err(SyncError::NotLinked.into());
        };
        let token = Site::new(site)?
            .token(&grant, identity.credentials.library_id())
            .await?;
        let transport = transport(identity.origin.clone())?;
        self.present_sync_entitlement_via(&identity, &token, &transport)
            .await
    }
}

/// The hosted part of an identity being linked at `site` for `server`: a grant from that site
/// for that server is kept until a new one replaces it.
fn hosted_at(stored: Option<Hosted>, site: &Origin, server: &Origin) -> Hosted {
    Hosted {
        site: site.clone(),
        server: server.clone(),
        grant: stored
            .filter(|h| h.site == *site && h.server == *server)
            .and_then(|h| h.grant),
    }
}

/// The identity's link, if it was made for the server the library syncs with: a token goes to
/// no other.
fn linked(identity: &Identity) -> Option<Hosted> {
    identity
        .hosted
        .clone()
        .filter(|h| h.server == identity.origin)
}
