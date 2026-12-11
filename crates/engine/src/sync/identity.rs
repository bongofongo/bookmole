//! Who this device is in a synced library: the library's credentials, the server's address and,
//! for a hosted library, the site it was linked through and the grant that site gave. They are
//! kept out of the database, so a copy of it carries no secret: the secrets in the system
//! keychain where there is one, everything else in one file in the data directory.
//!
//! The file, `sync-identity`, is binary: the four bytes `BMSI` and a format byte. Format 3, the
//! one written, follows it with a byte saying what the credentials were made for (1 to create a
//! library, 2 to join one), one saying how the server registered them (0 not yet known to be
//! registered, 1 registered with the device's wrap key and membership proof, 2 registered
//! without them) and one saying where the secrets are (0 in this file, 1 in the keychain); then
//! the server's origin, this device's label, the hosted site's origin and the server that site
//! linked the library for (both empty for none), each as a big-endian `u16` length and UTF-8
//! bytes; then the library's id and this device's id, 16
//! bytes each. Secrets in the file follow as the grant (a `u16` length and its bytes, empty for
//! none) and [`Credentials::to_bytes`] to the end. Secrets in the keychain are one item, named
//! by the two ids, holding `BMSK`, a format byte 1, the grant and the credentials as above.
//!
//! Formats 2 and 1, read only, have the purpose and registration bytes (2) or neither (1), then
//! the origin and the label, then the credentials to the end: format 1's 85 bytes hold no wrap
//! secret.
//!
//! The file is written to a temporary file beside it, synced, and renamed over it, and is
//! readable by its owner only on Unix (0600); elsewhere it takes the directory's default
//! permissions. A keychain item is written, and read back, before the file that names it, so a
//! stop between the two leaves the file as it was, which still reads.
//!
//! The item is named by the library and the device, so two copies of one data directory name
//! one item: leaving the library in one copy removes it, and the other then needs credentials
//! (leaving there, and joining again with the recovery code, puts it right). An item removed
//! from the keychain behind the app's back is noticed only when the secret is next needed: the
//! status still says the library syncs, and the next sync fails as needing credentials.
//!
//! The credentials are stored before the server is asked to register them, so a create or join
//! whose answer was lost is repeated with the same credentials, which registers nothing twice.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fongo_sync_client::Credentials;
use fongo_sync_client::protocol::{DeviceId, LibraryId};
use zeroize::Zeroizing;

use super::http::Origin;
use super::keychain::{Keychain, KeychainError};
use super::session::SyncError;
use crate::error::Result;

pub(crate) const FILE_NAME: &str = "sync-identity";
/// The identity of a library this one is moving to, kept beside the current one until the move
/// commits ([`super::moving`]); same format.
pub(crate) const NEXT_FILE_NAME: &str = "sync-identity-next";
/// Beside the identity: the keychain items of secrets this device no longer uses whose removal
/// the keychain refused, one name a line, each tried again until the keychain takes it; and the
/// item a write is putting in the keychain, which a keychain that does not answer in time may
/// still store after the secrets went to the file.
pub(crate) const LEFT_FILE_NAME: &str = "sync-keychain-left";

const MAGIC: &[u8; 4] = b"BMSI";
const FORMAT: u8 = 3;
const SECRETS_MAGIC: &[u8; 4] = b"BMSK";
const SECRETS_FORMAT: u8 = 1;
const TEMPORARY: &str = ".sync-identity-";

pub(crate) struct Identity {
    pub(crate) origin: Origin,
    pub(crate) device_label: String,
    pub(crate) credentials: Credentials,
    pub(crate) purpose: Purpose,
    pub(crate) registration: Registration,
    /// The site a hosted library was linked through; `None` for a library made otherwise.
    pub(crate) hosted: Option<Hosted>,
    /// The format the file was read in; [`Identities::write`] always writes the current one.
    pub(crate) format: u8,
}

/// What the credentials were made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Not recorded: a file of format 1.
    Unknown,
    Create,
    Join,
}

impl Identity {
    /// Whether the file was written in an earlier format, which a write brings up to date.
    pub(crate) fn of_earlier_format(&self) -> bool {
        self.format < FORMAT
    }
}

/// What the server is known to have registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Registration {
    /// Stored before the server was asked, and not yet known to be registered.
    Pending,
    /// Registered with this device's wrap key and membership proof, so a change of the library's
    /// secret can be sent to it.
    Member,
    /// Registered, but the server lists no wrap key or membership proof of this device's: it has
    /// to join again when the library's secret is changed.
    NotMember,
}

/// The hosted site a library was linked through.
#[derive(Debug, Clone)]
pub(crate) struct Hosted {
    pub(crate) site: Origin,
    /// The sync server the link was made for: the grant's tokens go to it and nowhere else.
    pub(crate) server: Origin,
    /// What the site gave this device for this library once the reader confirmed the link: the
    /// credential it takes for entitlement tokens. `None` until then.
    pub(crate) grant: Option<Grant>,
}

/// A hosted site's grant. Never shown, logged or sent anywhere but its site.
#[derive(Clone)]
pub(crate) struct Grant(Zeroizing<String>);

impl Grant {
    pub(crate) fn new(grant: String) -> Grant {
        Grant(Zeroizing::new(grant))
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Grant(..)")
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("origin", &self.origin)
            .field("device_label", &self.device_label)
            .field("credentials", &self.credentials)
            .field("purpose", &self.purpose)
            .field("registration", &self.registration)
            .field("hosted", &self.hosted)
            .finish()
    }
}

/// What the file says without the secrets, which needs no keychain.
#[derive(Debug)]
pub(crate) struct Header {
    pub(crate) origin: Origin,
    pub(crate) device_label: String,
    pub(crate) registration: Registration,
    pub(crate) library: LibraryId,
    pub(crate) device: DeviceId,
    /// The hosted site and the server it linked the library for.
    pub(crate) hosted: Option<(Origin, Origin)>,
    /// Whether the secrets are in the keychain rather than the file.
    pub(crate) in_keychain: bool,
    /// Whether a hosted site's grant is stored with the secrets, known without reading them;
    /// `None` for secrets in the keychain written by a build that did not record it.
    pub(crate) grant_stored: Option<bool>,
}

/// What the data directory holds.
#[derive(Debug)]
pub(crate) enum Stored<T> {
    Missing,
    /// A file that is not one this version wrote, or one whose secrets are gone from the
    /// keychain; its contents are never shown.
    Unreadable,
    /// A file of a later format, written by a newer version of the app.
    Newer,
    Found(T),
}

/// Where a file's secrets are.
enum Secrets {
    Here {
        grant: Option<Grant>,
        credentials: Box<Credentials>,
    },
    InKeychain,
}

/// Why a file's bytes are not an identity this version reads.
enum Unread {
    Unreadable,
    Newer,
}

impl<T> From<Unread> for Stored<T> {
    fn from(unread: Unread) -> Stored<T> {
        match unread {
            Unread::Unreadable => Stored::Unreadable,
            Unread::Newer => Stored::Newer,
        }
    }
}

struct Decoded {
    header: Header,
    purpose: Purpose,
    format: u8,
    secrets: Secrets,
}

/// This device's identity in the data directory, with the keychain its secrets go to.
pub(crate) struct Identities {
    pub(crate) path: PathBuf,
    pub(crate) keychain: Option<Arc<dyn Keychain>>,
    /// Set to what the keychain answered when it last did not take the secrets; cleared when it
    /// does.
    pub(crate) refusal: Arc<std::sync::Mutex<Option<KeychainError>>>,
}

impl Identities {
    /// The file's header, read without the keychain.
    pub(crate) fn peek(&self) -> Result<Stored<Box<Header>>> {
        Ok(match read_file(&self.path)? {
            Stored::Found(decoded) => Stored::Found(Box::new(decoded.header)),
            Stored::Missing => Stored::Missing,
            Stored::Unreadable => Stored::Unreadable,
            Stored::Newer => Stored::Newer,
        })
    }

    /// The identity, secrets and all. [`SyncError::KeychainUnavailable`] when its secrets are in
    /// a keychain that cannot be read now.
    pub(crate) async fn read(&self) -> Result<Stored<Box<Identity>>> {
        let decoded = match read_file(&self.path)? {
            Stored::Found(decoded) => decoded,
            Stored::Missing => return Ok(Stored::Missing),
            Stored::Unreadable => return Ok(Stored::Unreadable),
            Stored::Newer => return Ok(Stored::Newer),
        };
        let Decoded {
            header,
            purpose,
            format,
            secrets,
        } = decoded;
        let (grant, credentials) = match secrets {
            Secrets::Here { grant, credentials } => (grant, *credentials),
            Secrets::InKeychain => {
                let Some(keychain) = self.keychain.clone() else {
                    return Err(SyncError::KeychainUnavailable.into());
                };
                let name = item_name(header.library, header.device);
                let item = blocking(move || keychain.get(&name))
                    .await
                    .map_err(|_| SyncError::KeychainUnavailable)?;
                let Some((grant, credentials)) = item.and_then(|item| decode_secrets(&item)) else {
                    return Ok(Stored::Unreadable);
                };
                if credentials.library_id() != header.library
                    || credentials.device_id() != header.device
                {
                    return Ok(Stored::Unreadable);
                }
                (grant, credentials)
            }
        };
        let Header {
            origin,
            device_label,
            registration,
            hosted,
            ..
        } = header;
        Ok(Stored::Found(Box::new(Identity {
            origin,
            device_label,
            credentials,
            purpose,
            registration,
            hosted: hosted.map(|(site, server)| Hosted {
                site,
                server,
                grant,
            }),
            format,
        })))
    }

    /// Replaces the identity, all or nothing: its secrets into the keychain where one takes
    /// them, else into the file.
    pub(crate) async fn write(&self, identity: &Identity) -> Result<()> {
        if self.to_keychain(identity).await.is_ok() {
            write_file(&self.path, identity, Place::Keychain)?;
            self.unlist(&item_of(identity));
            return Ok(());
        }
        write_file(&self.path, identity, Place::File)
    }

    /// Moves the secrets of a file that holds them into the keychain, leaving the device as it
    /// was: the same credentials, now named by the file. Nothing changes where there is no
    /// keychain, or it refuses. Whether they moved.
    pub(crate) async fn move_to_keychain(&self) -> Result<bool> {
        if self.keychain.is_none() {
            return Ok(false);
        }
        let identity = match read_file(&self.path)? {
            Stored::Found(Decoded {
                secrets: Secrets::Here { .. },
                ..
            }) => match self.read().await? {
                Stored::Found(identity) => identity,
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        if self.to_keychain(&identity).await.is_err() {
            return Ok(false);
        }
        write_file(&self.path, &identity, Place::Keychain)?;
        self.unlist(&item_of(&identity));
        Ok(true)
    }

    /// Writes the secrets to the keychain and reads them back. The item is listed as left
    /// first, and stays listed where the keychain did not answer in time or took them: the
    /// caller unlists it once the file names it. A late write is removed once nothing names it.
    async fn to_keychain(&self, identity: &Identity) -> std::result::Result<(), KeychainError> {
        let Some(keychain) = self.keychain.clone() else {
            return Err(KeychainError::Unavailable);
        };
        let name = item_of(identity);
        let item = encode_secrets(
            identity.hosted.as_ref().and_then(|h| h.grant.as_ref()),
            &identity.credentials,
        )
        .ok_or(KeychainError::Failed)?;
        let listed_here = match self.list(&name) {
            Ok(added) => added,
            Err(error) => {
                tracing::warn!(%error, "could not list a keychain item before writing it");
                return Err(KeychainError::Failed);
            }
        };
        let setting = name.clone();
        let answered = tokio::time::timeout(
            KEYCHAIN_WAIT,
            tokio::task::spawn_blocking(move || {
                // `false`: the keychain refused the write, so it holds nothing of it.
                keychain.set(&setting, &item).map_err(|e| (e, false))?;
                match keychain.get(&setting) {
                    Ok(Some(back)) if back[..] == item[..] => Ok(()),
                    Err(e) => Err((e, true)),
                    Ok(_) => Err((KeychainError::Failed, true)),
                }
            }),
        )
        .await;
        let stored = match answered {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err((e, held)))) => {
                // Listed before, it may name a write that came too late, which this one refused
                // to replace.
                if !held && listed_here {
                    self.unlist(&name);
                }
                Err(e)
            }
            Ok(Err(_)) => Err(KeychainError::Failed),
            Err(_) => {
                tracing::warn!("the system keychain did not answer in time");
                Err(KeychainError::Unavailable)
            }
        };
        *self
            .refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = stored.err();
        if let Err(e) = stored {
            match e {
                KeychainError::Unavailable => {
                    tracing::debug!(
                        "no system keychain; this device's sync secret stays in its file"
                    );
                }
                KeychainError::Failed => tracing::warn!(
                    "the system keychain did not take this device's sync secret; it stays in the \
                     data directory's identity file, readable by this user only"
                ),
            }
        }
        stored
    }

    /// Makes `next`'s identity this one, by renaming its file over this one's, then removes the
    /// keychain item of the identity it replaces. A keychain that cannot be asked keeps that item,
    /// which names a library this device no longer syncs with.
    pub(crate) async fn switch_to(&self, next: &Identities) -> Result<()> {
        let replaced = match read_file(&self.path)? {
            Stored::Found(Decoded {
                header,
                secrets: Secrets::InKeychain,
                ..
            }) => Some(item_name(header.library, header.device)),
            _ => None,
        };
        std::fs::rename(&next.path, &self.path)?;
        #[cfg(unix)]
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::File::open(dir)?.sync_all()?;
        }
        let kept = match read_file(&self.path)? {
            Stored::Found(decoded) => {
                Some(item_name(decoded.header.library, decoded.header.device))
            }
            _ => None,
        };
        if let (Some(name), Some(keychain)) = (replaced, self.keychain.clone())
            && kept.as_ref() != Some(&name)
        {
            self.delete_item(keychain, name).await;
        }
        Ok(())
    }

    /// Removes the keychain item `name`; one the keychain refuses to remove is listed, and
    /// [`Identities::remove_left`] tries again.
    async fn delete_item(&self, keychain: Arc<dyn Keychain>, name: String) {
        let deleting = name.clone();
        if blocking(move || keychain.delete(&deleting)).await.is_ok() {
            return;
        }
        tracing::warn!(
            "the system keychain refused to remove a sync secret this device no longer uses; it is \
             tried again later"
        );
        if let Err(error) = self.list(&name) {
            tracing::warn!(%error, "could not list a keychain item to remove later");
        }
    }

    /// The keychain items left to remove, by name. Reads no secret.
    pub(crate) fn left(&self) -> Result<Vec<String>> {
        match std::fs::read_to_string(self.path.with_file_name(LEFT_FILE_NAME)) {
            Ok(text) => Ok(text
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn keep_left(&self, left: &[String]) -> Result<()> {
        let path = self.path.with_file_name(LEFT_FILE_NAME);
        if left.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::Builder::new()
            .prefix(".sync-keychain-left.")
            .tempfile_in(dir)?;
        for name in left {
            writeln!(file, "{name}")?;
        }
        file.as_file().sync_all()?;
        file.persist(&path).map_err(|e| e.error)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    /// Tries again to remove the keychain items listed as left; those the keychain still refuses
    /// stay listed. One naming the identity or the next one stored beside it is not removed: it
    /// is unlisted where that file says its secrets are in the keychain, and stays listed where
    /// the file holds them, until the file goes. While either cannot be read nothing is removed.
    pub(crate) async fn remove_left(&self) -> Result<()> {
        let left = self.left()?;
        let Some(keychain) = self.keychain.clone().filter(|_| !left.is_empty()) else {
            return Ok(());
        };
        let Some(live) = self.live()? else {
            return Ok(());
        };
        let mut still = Vec::new();
        for name in left {
            match live.iter().find(|(n, _)| *n == name) {
                Some((_, true)) => continue,
                Some((_, false)) => {
                    still.push(name);
                    continue;
                }
                None => {}
            }
            let (keychain, deleting) = (keychain.clone(), name.clone());
            if blocking(move || keychain.delete(&deleting)).await.is_err() {
                still.push(name);
            }
        }
        self.keep_left(&still)
    }

    /// How many of the items listed as left are no longer named by the identity or the next
    /// one: those [`Identities::remove_left`] removes. All of them while either cannot be read.
    pub(crate) fn left_to_remove(&self) -> Result<usize> {
        let left = self.left()?;
        Ok(match self.live()? {
            Some(live) => left
                .iter()
                .filter(|name| !live.iter().any(|(n, _)| n == *name))
                .count(),
            None => left.len(),
        })
    }

    /// The keychain items the identity and the next one name, each with whether its file says
    /// the secrets are in the keychain; `None` while either cannot be read.
    fn live(&self) -> Result<Option<Vec<(String, bool)>>> {
        let mut live = Vec::new();
        for file in [FILE_NAME, NEXT_FILE_NAME] {
            match read_file(&self.path.with_file_name(file))? {
                Stored::Found(decoded) => live.push((
                    item_name(decoded.header.library, decoded.header.device),
                    matches!(decoded.secrets, Secrets::InKeychain),
                )),
                Stored::Missing => {}
                Stored::Newer | Stored::Unreadable => return Ok(None),
            }
        }
        Ok(Some(live))
    }

    /// Whether `name` was not listed before.
    fn list(&self, name: &str) -> Result<bool> {
        let mut left = self.left()?;
        if left.iter().any(|n| n == name) {
            return Ok(false);
        }
        left.push(name.to_owned());
        self.keep_left(&left)?;
        Ok(true)
    }

    /// Best effort: a name left listed whose file says its secrets are in the keychain is
    /// unlisted by [`Identities::remove_left`].
    fn unlist(&self, name: &str) {
        let unlisted = self.left().and_then(|mut left| {
            let before = left.len();
            left.retain(|n| n != name);
            if left.len() == before {
                return Ok(());
            }
            self.keep_left(&left)
        });
        if let Err(error) = unlisted {
            tracing::warn!(%error, "could not unlist a keychain item");
        }
    }

    /// Removes the identity: its keychain item, then the file, and any temporary a write that
    /// stopped part-way left beside it. A keychain that refuses keeps its item, listed as left.
    pub(crate) async fn remove(&self) -> Result<()> {
        if let Stored::Found(Decoded {
            header,
            secrets: Secrets::InKeychain,
            ..
        }) = read_file(&self.path)?
            && let Some(keychain) = self.keychain.clone()
        {
            self.delete_item(keychain, item_name(header.library, header.device))
                .await;
        }
        remove(&self.path)
    }

    /// Removes the identity only where its keychain item goes too: a keychain that cannot be
    /// asked keeps both, and [`SyncError::KeychainUnavailable`] says nothing was changed.
    pub(crate) async fn remove_whole(&self) -> Result<()> {
        if let Stored::Found(Decoded {
            header,
            secrets: Secrets::InKeychain,
            ..
        }) = read_file(&self.path)?
        {
            let keychain = self
                .keychain
                .clone()
                .ok_or(SyncError::KeychainUnavailable)?;
            let name = item_name(header.library, header.device);
            blocking(move || keychain.delete(&name))
                .await
                .map_err(|_| SyncError::KeychainUnavailable)?;
        }
        remove(&self.path)
    }
}

/// Runs a keychain call off the executor: one may wait on the reader, or on a bus.
async fn blocking<R: Send + 'static>(
    call: impl FnOnce() -> std::result::Result<R, KeychainError> + Send + 'static,
) -> std::result::Result<R, KeychainError> {
    match tokio::time::timeout(KEYCHAIN_WAIT, tokio::task::spawn_blocking(call)).await {
        Ok(answer) => answer.unwrap_or(Err(KeychainError::Failed)),
        Err(_) => {
            tracing::warn!("the system keychain did not answer in time");
            Err(KeychainError::Unavailable)
        }
    }
}

/// How long a keychain call may take, an unlock prompt answered included, before the keychain
/// counts as not there: a start never waits longer on one.
#[cfg(not(test))]
const KEYCHAIN_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(test)]
const KEYCHAIN_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// The keychain item of one device in one library. Names nothing secret.
fn item_name(library: LibraryId, device: DeviceId) -> String {
    format!("{}.{}", library.to_hex(), device.to_hex())
}

fn item_of(identity: &Identity) -> String {
    item_name(
        identity.credentials.library_id(),
        identity.credentials.device_id(),
    )
}

#[derive(Clone, Copy)]
enum Place {
    File,
    Keychain,
}

fn read_file(path: &Path) -> Result<Stored<Decoded>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::Missing),
        Err(e) => return Err(e.into()),
    };
    Ok(decode(&bytes).map_or_else(Stored::from, Stored::Found))
}

fn decode(bytes: &[u8]) -> std::result::Result<Decoded, Unread> {
    let rest = bytes.strip_prefix(MAGIC).ok_or(Unread::Unreadable)?;
    let (&format, rest) = rest.split_first().ok_or(Unread::Unreadable)?;
    let (purpose, registration, keychain, rest) = match format {
        1 => (Purpose::Unknown, Registration::NotMember, false, rest),
        2 | FORMAT => {
            let [purpose, registration, rest @ ..] = rest else {
                return Err(Unread::Unreadable);
            };
            let purpose = match purpose {
                0 => Purpose::Unknown,
                1 => Purpose::Create,
                2 => Purpose::Join,
                _ => return Err(Unread::Unreadable),
            };
            let registration = match registration {
                0 => Registration::Pending,
                1 => Registration::Member,
                2 => Registration::NotMember,
                _ => return Err(Unread::Unreadable),
            };
            let (keychain, rest) = if format == FORMAT {
                match rest.split_first() {
                    Some((0, rest)) => (false, rest),
                    Some((1, rest)) => (true, rest),
                    _ => return Err(Unread::Unreadable),
                }
            } else {
                (false, rest)
            };
            (purpose, registration, keychain, rest)
        }
        later if later > FORMAT => return Err(Unread::Newer),
        _ => return Err(Unread::Unreadable),
    };
    let (origin, rest) = text(rest).ok_or(Unread::Unreadable)?;
    let (device_label, rest) = text(rest).ok_or(Unread::Unreadable)?;
    let origin = Origin::parse(&origin).map_err(|_| Unread::Unreadable)?;
    if format < FORMAT {
        let credentials = Credentials::from_bytes(rest).map_err(|_| Unread::Unreadable)?;
        return Ok(Decoded {
            header: Header {
                origin,
                device_label,
                registration,
                library: credentials.library_id(),
                device: credentials.device_id(),
                hosted: None,
                in_keychain: false,
                grant_stored: Some(false),
            },
            purpose,
            format,
            secrets: Secrets::Here {
                grant: None,
                credentials: Box::new(credentials),
            },
        });
    }
    let (site, rest) = text(rest).ok_or(Unread::Unreadable)?;
    let (server, rest) = text(rest).ok_or(Unread::Unreadable)?;
    let hosted = match (site.as_str(), server.as_str()) {
        ("", "") => None,
        (site, server) => Some((
            Origin::parse(site).map_err(|_| Unread::Unreadable)?,
            Origin::parse(server).map_err(|_| Unread::Unreadable)?,
        )),
    };
    let (library, rest) = rest.split_first_chunk::<16>().ok_or(Unread::Unreadable)?;
    let (device, rest) = rest.split_first_chunk::<16>().ok_or(Unread::Unreadable)?;
    let mut header = Header {
        origin,
        device_label,
        registration,
        library: LibraryId(*library),
        device: DeviceId(*device),
        hosted,
        in_keychain: keychain,
        grant_stored: None,
    };
    let secrets = if keychain {
        header.grant_stored = match rest {
            [] => None,
            [0] => Some(false),
            [1] => Some(true),
            _ => return Err(Unread::Unreadable),
        };
        Secrets::InKeychain
    } else {
        let (grant, credentials) = secrets_of(rest).ok_or(Unread::Unreadable)?;
        if credentials.library_id() != header.library || credentials.device_id() != header.device {
            return Err(Unread::Unreadable);
        }
        header.grant_stored = Some(grant.is_some());
        Secrets::Here {
            grant,
            credentials: Box::new(credentials),
        }
    };
    Ok(Decoded {
        header,
        purpose,
        format,
        secrets,
    })
}

/// The grant and the credentials, as the file and the keychain item hold them.
fn secrets_of(bytes: &[u8]) -> Option<(Option<Grant>, Credentials)> {
    let (grant, rest) = text(bytes)?;
    let grant = Zeroizing::new(grant);
    let credentials = Credentials::from_bytes(rest).ok()?;
    let grant = (!grant.is_empty()).then(|| Grant::new(grant.to_string()));
    Some((grant, credentials))
}

fn decode_secrets(item: &[u8]) -> Option<(Option<Grant>, Credentials)> {
    let rest = item.strip_prefix(SECRETS_MAGIC)?;
    let (&SECRETS_FORMAT, rest) = rest.split_first()? else {
        return None;
    };
    secrets_of(rest)
}

fn encode_secrets(grant: Option<&Grant>, credentials: &Credentials) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::with_capacity(256));
    out.extend_from_slice(SECRETS_MAGIC);
    out.push(SECRETS_FORMAT);
    push_secrets(&mut out, grant, credentials)?;
    Some(out)
}

fn push_secrets(out: &mut Vec<u8>, grant: Option<&Grant>, credentials: &Credentials) -> Option<()> {
    push_text(out, grant.map_or("", Grant::expose))?;
    out.extend_from_slice(&credentials.to_bytes());
    Some(())
}

fn text(bytes: &[u8]) -> Option<(String, &[u8])> {
    let (len, rest) = bytes.split_first_chunk::<2>()?;
    let len = usize::from(u16::from_be_bytes(*len));
    let (text, rest) = rest.split_at_checked(len)?;
    Some((String::from_utf8(text.to_vec()).ok()?, rest))
}

fn push_text(out: &mut Vec<u8>, text: &str) -> Option<()> {
    out.extend_from_slice(&u16::try_from(text.len()).ok()?.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    Some(())
}

fn encode(identity: &Identity, place: Place) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::with_capacity(256));
    out.extend_from_slice(MAGIC);
    out.push(FORMAT);
    out.push(match identity.purpose {
        Purpose::Unknown => 0,
        Purpose::Create => 1,
        Purpose::Join => 2,
    });
    out.push(match identity.registration {
        Registration::Pending => 0,
        Registration::Member => 1,
        Registration::NotMember => 2,
    });
    out.push(match place {
        Place::File => 0,
        Place::Keychain => 1,
    });
    let site = identity.hosted.as_ref().map_or("", |h| h.site.as_str());
    let server = identity.hosted.as_ref().map_or("", |h| h.server.as_str());
    for text in [
        identity.origin.as_str(),
        &identity.device_label,
        site,
        server,
    ] {
        push_text(&mut out, text)?;
    }
    out.extend_from_slice(&identity.credentials.library_id().0);
    out.extend_from_slice(&identity.credentials.device_id().0);
    let grant = identity.hosted.as_ref().and_then(|h| h.grant.as_ref());
    match place {
        Place::File => push_secrets(&mut out, grant, &identity.credentials)?,
        Place::Keychain => out.push(u8::from(grant.is_some())),
    }
    Some(out)
}

/// Replaces the file at `path` with `identity`, all or nothing.
fn write_file(path: &Path, identity: &Identity, place: Place) -> Result<()> {
    let bytes = encode(identity, place).ok_or_else(|| {
        crate::error::EngineError::InvalidInput("the sync server's address is too long".into())
    })?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(TEMPORARY)
        .tempfile_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    remove_temporaries(dir)
}

/// Removes the file at `path`, and any temporary a write that stopped part-way left beside it.
fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    match path.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) if dir.exists() => remove_temporaries(dir),
        _ => Ok(()),
    }
}

/// A process that stops between writing a temporary and renaming it leaves the secret in it.
/// Called only under the data directory's sync lock, so no other write is part-way.
fn remove_temporaries(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(TEMPORARY) {
            match std::fs::remove_file(entry.path()) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use fongo_sync_client::protocol::{LibraryKeys, SigningKey};

    use super::super::keychain::MemoryKeychain;
    use super::*;

    const GRANT: &str = "Z3JhbnQtb2YtTWlkZGxlbWFyY2gtZm9yLXRoZS1zdHVkeQ";

    fn identity() -> Identity {
        Identity {
            origin: Origin::parse("https://sync.example.test").unwrap(),
            device_label: "Study".into(),
            credentials: Credentials::new(
                LibraryKeys::new(LibraryId([1; 16]), [0x5a; 32]),
                SigningKey::from_bytes(&[0x6b; 32]),
                3,
            ),
            purpose: Purpose::Join,
            registration: Registration::Member,
            hosted: None,
            format: FORMAT,
        }
    }

    fn hosted() -> Identity {
        Identity {
            hosted: Some(Hosted {
                site: Origin::parse("https://site.example.test").unwrap(),
                server: Origin::parse("https://sync.example.test").unwrap(),
                grant: Some(Grant::new(GRANT.into())),
            }),
            purpose: Purpose::Create,
            ..identity()
        }
    }

    fn secret_free(text: &str) {
        for secret in ["5a5a", "6b6b", "90, 90", "107, 107", GRANT] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    /// Whether `bytes` hold any of the secrets of [`identity`], or the grant.
    fn holds_a_secret(bytes: &[u8]) -> bool {
        let credentials = identity().credentials.to_bytes();
        bytes
            .windows(32)
            .any(|w| w == [0x5a; 32] || w == [0x6b; 32])
            || bytes
                .windows(credentials.len())
                .any(|w| w == &credentials[..])
            || bytes.windows(GRANT.len()).any(|w| w == GRANT.as_bytes())
    }

    struct Dir {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    fn dir() -> Dir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        Dir { _dir: dir, path }
    }

    fn store(d: &Dir, keychain: Option<&Arc<MemoryKeychain>>) -> Identities {
        Identities {
            path: d.path.clone(),
            keychain: keychain.map(|k| k.clone() as Arc<dyn Keychain>),
            refusal: Arc::default(),
        }
    }

    async fn found(store: &Identities) -> Identity {
        match store.read().await.unwrap() {
            Stored::Found(found) => *found,
            other => panic!("not read back: {other:?}"),
        }
    }

    fn names(d: &Dir) -> Vec<std::ffi::OsString> {
        std::fs::read_dir(d.path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect()
    }

    #[tokio::test]
    async fn an_identity_round_trips_through_its_file_and_only_its_owner_can_read_it() {
        let d = dir();
        let store = store(&d, None);
        assert!(matches!(store.read().await.unwrap(), Stored::Missing));
        assert!(matches!(store.peek().unwrap(), Stored::Missing));
        store.write(&hosted()).await.unwrap();
        store.write(&hosted()).await.unwrap();
        let back = found(&store).await;
        assert_eq!(back.origin.as_str(), "https://sync.example.test");
        assert_eq!(back.device_label, "Study");
        assert_eq!(back.purpose, Purpose::Create);
        assert_eq!(back.registration, Registration::Member);
        assert!(!back.of_earlier_format());
        assert_eq!(
            back.credentials.to_bytes()[..],
            identity().credentials.to_bytes()[..]
        );
        let hosted = back.hosted.as_ref().unwrap();
        assert_eq!(hosted.site.as_str(), "https://site.example.test");
        assert_eq!(hosted.grant.as_ref().unwrap().expose(), GRANT);
        let Stored::Found(header) = store.peek().unwrap() else {
            panic!("no header");
        };
        assert_eq!(header.library, LibraryId([1; 16]));
        assert_eq!(header.device, identity().credentials.device_id());
        let (site, server) = header.hosted.as_ref().unwrap();
        assert_eq!(site.as_str(), "https://site.example.test");
        assert_eq!(server.as_str(), "https://sync.example.test");
        assert_eq!(names(&d), [FILE_NAME]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&d.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        secret_free(&format!("{back:?}"));
        secret_free(&format!("{header:?}"));
        store.remove().await.unwrap();
        store.remove().await.unwrap();
        assert!(matches!(store.read().await.unwrap(), Stored::Missing));
    }

    /// With a keychain, the file names the device and holds no secret; the keychain item holds
    /// them, and goes with the identity.
    #[tokio::test]
    async fn with_a_keychain_the_secrets_live_there_and_the_file_holds_none() {
        let d = dir();
        let keychain = Arc::new(MemoryKeychain::default());
        let store = store(&d, Some(&keychain));
        store.write(&hosted()).await.unwrap();
        let file = std::fs::read(&d.path).unwrap();
        assert!(!holds_a_secret(&file));
        assert_eq!(keychain.names().len(), 1);
        let back = found(&store).await;
        assert_eq!(
            back.credentials.to_bytes()[..],
            identity().credentials.to_bytes()[..]
        );
        assert_eq!(
            back.hosted.unwrap().grant.unwrap().expose(),
            GRANT,
            "the grant is in the keychain item"
        );

        let without = Identities {
            path: d.path.clone(),
            keychain: None,
            refusal: Arc::default(),
        };
        assert!(matches!(
            without.read().await,
            Err(crate::EngineError::Sync(SyncError::KeychainUnavailable))
        ));
        assert!(matches!(without.peek().unwrap(), Stored::Found(_)));
        keychain.fail(Some(KeychainError::Failed));
        assert!(matches!(
            store.read().await,
            Err(crate::EngineError::Sync(SyncError::KeychainUnavailable))
        ));
        keychain.fail(None);

        store.remove().await.unwrap();
        assert!(keychain.names().is_empty());
        assert!(!d.path.exists());
    }

    /// A keychain that refuses leaves the secrets in the file, where a later move takes them.
    #[tokio::test]
    async fn a_keychain_that_refuses_leaves_the_secrets_in_the_file() {
        let d = dir();
        let keychain = Arc::new(MemoryKeychain::default());
        let store = store(&d, Some(&keychain));
        for refusal in [KeychainError::Unavailable, KeychainError::Failed] {
            keychain.fail(Some(refusal));
            store.write(&identity()).await.unwrap();
            assert!(holds_a_secret(&std::fs::read(&d.path).unwrap()));
            assert!(!store.move_to_keychain().await.unwrap());
            keychain.fail(None);
            assert_eq!(found(&store).await.device_label, "Study");
        }
        assert!(store.move_to_keychain().await.unwrap());
        assert!(!holds_a_secret(&std::fs::read(&d.path).unwrap()));
        assert!(!store.move_to_keychain().await.unwrap());
    }

    /// A keychain that does not answer (an unlock prompt nobody answers) counts as none after a
    /// while: a write keeps the secrets in the file, and a read of secrets kept there refuses.
    #[tokio::test]
    async fn a_keychain_that_does_not_answer_counts_as_none() {
        let d = dir();
        let keychain = Arc::new(MemoryKeychain::default());
        let store = store(&d, Some(&keychain));
        store.write(&identity()).await.unwrap();
        *keychain.stall.lock().unwrap() = Some(std::time::Duration::from_secs(2));
        let began = std::time::Instant::now();
        assert!(matches!(
            store.read().await,
            Err(crate::EngineError::Sync(SyncError::KeychainUnavailable))
        ));
        store.write(&identity()).await.unwrap();
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(
            *store.refusal.lock().unwrap(),
            Some(KeychainError::Unavailable)
        );
        assert!(holds_a_secret(&std::fs::read(&d.path).unwrap()));
    }

    /// An item gone from the keychain leaves an identity that cannot be read, never shown.
    #[tokio::test]
    async fn an_identity_whose_item_is_gone_is_unreadable() {
        let d = dir();
        let keychain = Arc::new(MemoryKeychain::default());
        let store = store(&d, Some(&keychain));
        store.write(&identity()).await.unwrap();
        let name = keychain.names().pop().unwrap();
        keychain
            .items
            .lock()
            .unwrap()
            .insert(name.clone(), b"BMSK\x01".to_vec());
        assert!(matches!(store.read().await.unwrap(), Stored::Unreadable));
        keychain.delete(&name).unwrap();
        assert!(matches!(store.read().await.unwrap(), Stored::Unreadable));
    }

    /// Credentials made for a new library or from a recovery code carry a wrap secret, and are
    /// longer than those an earlier build stored; the file holds them whole.
    #[tokio::test]
    async fn credentials_with_a_wrap_secret_round_trip() {
        let d = dir();
        let keychain = Arc::new(MemoryKeychain::default());
        for keychain in [None, Some(&keychain)] {
            let store = store(&d, keychain);
            for credentials in [
                Credentials::for_new_library().unwrap(),
                Credentials::for_recovery_code(&identity().credentials.recovery_code()).unwrap(),
            ] {
                assert!(credentials.wrap_secret().is_some());
                let bytes = credentials.to_bytes();
                let written = Identity {
                    credentials,
                    registration: Registration::Pending,
                    purpose: Purpose::Create,
                    ..identity()
                };
                store.write(&written).await.unwrap();
                let back = found(&store).await;
                assert_eq!(back.credentials.to_bytes()[..], bytes[..]);
                assert_eq!(back.registration, Registration::Pending);
                assert_eq!(back.purpose, Purpose::Create);
                assert!(back.hosted.is_none());
            }
        }
    }

    fn earlier_format(format: u8) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.push(format);
        if format == 2 {
            bytes.extend_from_slice(&[2, 1]);
        }
        for text in ["https://sync.example.test", "Study"] {
            bytes.extend_from_slice(&u16::try_from(text.len()).unwrap().to_be_bytes());
            bytes.extend_from_slice(text.as_bytes());
        }
        bytes.extend_from_slice(&identity().credentials.to_bytes());
        bytes
    }

    /// The file an earlier build wrote, format 1 with 85 bytes of credentials, is read as a device
    /// registered without a wrap key, and the next write brings it to the current format.
    #[tokio::test]
    async fn a_file_of_the_first_format_is_read_and_written_anew() {
        let d = dir();
        let store = store(&d, None);
        let credentials = identity().credentials.to_bytes();
        assert_eq!(credentials.len(), 85);
        std::fs::write(&d.path, earlier_format(1)).unwrap();

        let back = found(&store).await;
        assert!(back.of_earlier_format());
        assert_eq!(back.purpose, Purpose::Unknown);
        assert_eq!(back.registration, Registration::NotMember);
        assert_eq!(back.device_label, "Study");
        assert_eq!(back.credentials.to_bytes()[..], credentials[..]);

        store.write(&back).await.unwrap();
        assert_eq!(std::fs::read(&d.path).unwrap()[4], FORMAT);
        let again = found(&store).await;
        assert!(!again.of_earlier_format());
        assert_eq!(again.purpose, Purpose::Unknown);
        assert_eq!(again.registration, Registration::NotMember);
        assert_eq!(again.credentials.to_bytes()[..], credentials[..]);
    }

    /// A device's file from before the keychain keeps working as it is, and moving its secrets
    /// into the keychain keeps the device what it was: the same credentials, the same ids. A move
    /// that stops after the keychain took the item and before the file changed leaves the file
    /// as it was, which still reads, and the next move finishes.
    #[tokio::test]
    async fn an_earlier_file_moves_its_secret_into_the_keychain_keeping_the_device() {
        let d = dir();
        let earlier = earlier_format(2);
        std::fs::write(&d.path, &earlier).unwrap();
        let before = found(&store(&d, None)).await;
        assert_eq!(before.purpose, Purpose::Join);
        assert_eq!(before.registration, Registration::Member);

        let keychain = Arc::new(MemoryKeychain::default());
        let store = store(&d, Some(&keychain));
        *keychain.sets_left.lock().unwrap() = Some(0);
        assert!(!store.move_to_keychain().await.unwrap());
        assert_eq!(std::fs::read(&d.path).unwrap(), earlier);

        // The keychain took the item, and the process stopped before the file was replaced.
        *keychain.sets_left.lock().unwrap() = None;
        store.to_keychain(&before).await.unwrap();
        assert_eq!(std::fs::read(&d.path).unwrap(), earlier);
        assert_eq!(
            found(&store).await.credentials.to_bytes()[..],
            before.credentials.to_bytes()[..]
        );

        assert!(store.move_to_keychain().await.unwrap());
        let file = std::fs::read(&d.path).unwrap();
        assert_eq!(file[4], FORMAT);
        assert!(!holds_a_secret(&file));
        assert_eq!(keychain.names().len(), 1);
        let after = found(&store).await;
        assert_eq!(
            after.credentials.to_bytes()[..],
            before.credentials.to_bytes()[..]
        );
        assert_eq!(
            after.credentials.device_id(),
            before.credentials.device_id()
        );
        assert_eq!(after.purpose, Purpose::Join);
        assert_eq!(after.registration, Registration::Member);
        assert_eq!(after.origin, before.origin);
        assert_eq!(after.device_label, before.device_label);
        assert_eq!(names(&d), [FILE_NAME]);
    }

    /// A write that stopped after filling its temporary leaves the secret on disk until the next
    /// write or removal, which take it away.
    #[tokio::test]
    async fn a_temporary_left_by_a_stopped_write_is_removed() {
        let d = dir();
        let store = store(&d, None);
        let dir = d.path.parent().unwrap().to_path_buf();
        let left = || {
            let stray = dir.join(format!("{TEMPORARY}stopped"));
            std::fs::write(&stray, encode(&identity(), Place::File).unwrap()).unwrap();
            stray
        };
        let stray = left();
        store.write(&identity()).await.unwrap();
        assert!(!stray.exists());
        assert!(d.path.exists());
        let stray = left();
        store.remove().await.unwrap();
        assert!(!stray.exists());
        assert!(!d.path.exists());
        let stray = left();
        store.remove().await.unwrap();
        assert!(!stray.exists());
    }

    #[tokio::test]
    async fn a_file_this_version_did_not_write_is_unreadable_and_never_shown() {
        let d = dir();
        let store = store(&d, None);
        let good = encode(&hosted(), Place::File).unwrap();
        let mut unknown_purpose = good.to_vec();
        unknown_purpose[5] = 9;
        let mut unknown_registration = good.to_vec();
        unknown_registration[6] = 9;
        let mut unknown_place = good.to_vec();
        unknown_place[7] = 9;
        let mut no_format = good.to_vec();
        no_format[4] = 0;
        let cut = good[..good.len() - 1].to_vec();
        let mut longer = good.to_vec();
        longer.push(0);
        let mut other_device = encode(&hosted(), Place::File).unwrap().to_vec();
        let ids = other_device.windows(16).position(|w| w == [1; 16]).unwrap();
        other_device[ids + 16] ^= 1;
        let mut keychain_with_secrets = good.to_vec();
        keychain_with_secrets[7] = 1;
        for bytes in [
            unknown_purpose,
            unknown_registration,
            unknown_place,
            no_format,
            cut,
            longer,
            other_device,
            keychain_with_secrets,
            b"BMSI".to_vec(),
            Vec::new(),
        ] {
            std::fs::write(&d.path, &bytes).unwrap();
            let stored = store.read().await.unwrap();
            assert!(matches!(stored, Stored::Unreadable), "{stored:?}");
        }
    }

    /// A later format is told apart from damage, so the reader is asked to update the app rather
    /// than to join again.
    #[tokio::test]
    async fn a_file_of_a_later_format_is_newer() {
        let d = dir();
        let mut later = encode(&identity(), Place::File).unwrap().to_vec();
        later[4] = FORMAT + 1;
        std::fs::write(&d.path, &later).unwrap();
        let stored = store(&d, None).read().await.unwrap();
        assert!(matches!(stored, Stored::Newer), "{stored:?}");
    }
}
