//! Who this device is in a synced library: the library's credentials and the server's address,
//! in one file in the data directory and never in the database, so a copy of the database
//! carries no secret.
//!
//! The file, `sync-identity`, is binary: the four bytes `BMSI` and a format byte. Format 2, the
//! one written, follows it with a byte saying what the credentials were made for (1 to create a
//! library, 2 to join one) and one saying how the server registered them (0 not yet known to be
//! registered, 1 registered with the device's wrap key and membership proof, 2 registered
//! without them), then the server's origin and this device's label, each as a big-endian `u16`
//! length and UTF-8 bytes, then [`Credentials::to_bytes`], and nothing after. Format 1, read
//! only, has neither of the two bytes and 85 bytes of credentials, which hold no wrap secret.
//! The file is written to a temporary file beside it, synced, and renamed over it, and is
//! readable by its owner only on Unix (0600); elsewhere it takes the directory's default
//! permissions.
//!
//! The credentials are stored before the server is asked to register them, so a create or join
//! whose answer was lost is repeated with the same credentials, which registers nothing twice.

use std::fmt;
use std::io::Write;
use std::path::Path;

use fongo_sync_client::Credentials;
use zeroize::Zeroizing;

use super::http::Origin;
use crate::error::Result;

pub(crate) const FILE_NAME: &str = "sync-identity";

const MAGIC: &[u8; 4] = b"BMSI";
const FORMAT: u8 = 2;
const TEMPORARY: &str = ".sync-identity-";

pub(crate) struct Identity {
    pub(crate) origin: Origin,
    pub(crate) device_label: String,
    pub(crate) credentials: Credentials,
    pub(crate) purpose: Purpose,
    pub(crate) registration: Registration,
    /// The format the file was read in; [`write`] always writes the current one.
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

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("origin", &self.origin)
            .field("device_label", &self.device_label)
            .field("credentials", &self.credentials)
            .field("purpose", &self.purpose)
            .field("registration", &self.registration)
            .finish()
    }
}

/// What the data directory holds.
#[derive(Debug)]
pub(crate) enum Stored {
    Missing,
    /// A file that is not one this version wrote; its contents are never shown.
    Unreadable,
    /// A file of a later format, written by a newer version of the app.
    Newer,
    Found(Box<Identity>),
}

pub(crate) fn read(path: &Path) -> Result<Stored> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::Missing),
        Err(e) => return Err(e.into()),
    };
    Ok(decode(&bytes).map_or_else(|stored| stored, |found| Stored::Found(Box::new(found))))
}

fn decode(bytes: &[u8]) -> std::result::Result<Identity, Stored> {
    let rest = bytes.strip_prefix(MAGIC).ok_or(Stored::Unreadable)?;
    let (&format, rest) = rest.split_first().ok_or(Stored::Unreadable)?;
    let (purpose, registration, rest) = match format {
        1 => (Purpose::Unknown, Registration::NotMember, rest),
        FORMAT => {
            let [purpose, registration, rest @ ..] = rest else {
                return Err(Stored::Unreadable);
            };
            let purpose = match purpose {
                0 => Purpose::Unknown,
                1 => Purpose::Create,
                2 => Purpose::Join,
                _ => return Err(Stored::Unreadable),
            };
            let registration = match registration {
                0 => Registration::Pending,
                1 => Registration::Member,
                2 => Registration::NotMember,
                _ => return Err(Stored::Unreadable),
            };
            (purpose, registration, rest)
        }
        later if later > FORMAT => return Err(Stored::Newer),
        _ => return Err(Stored::Unreadable),
    };
    let (origin, rest) = text(rest).ok_or(Stored::Unreadable)?;
    let (device_label, rest) = text(rest).ok_or(Stored::Unreadable)?;
    let credentials = Credentials::from_bytes(rest).map_err(|_| Stored::Unreadable)?;
    Ok(Identity {
        origin: Origin::parse(&origin).map_err(|_| Stored::Unreadable)?,
        device_label,
        credentials,
        purpose,
        registration,
        format,
    })
}

fn text(bytes: &[u8]) -> Option<(String, &[u8])> {
    let (len, rest) = bytes.split_first_chunk::<2>()?;
    let len = usize::from(u16::from_be_bytes(*len));
    let (text, rest) = rest.split_at_checked(len)?;
    Some((String::from_utf8(text.to_vec()).ok()?, rest))
}

fn encode(identity: &Identity) -> Option<Zeroizing<Vec<u8>>> {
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
    for text in [identity.origin.as_str(), &identity.device_label] {
        out.extend_from_slice(&u16::try_from(text.len()).ok()?.to_be_bytes());
        out.extend_from_slice(text.as_bytes());
    }
    out.extend_from_slice(&identity.credentials.to_bytes());
    Some(out)
}

/// Replaces the file at `path` with `identity`, all or nothing.
pub(crate) fn write(path: &Path, identity: &Identity) -> Result<()> {
    let bytes = encode(identity).ok_or_else(|| {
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
pub(crate) fn remove(path: &Path) -> Result<()> {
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
    use fongo_sync_client::protocol::{LibraryId, LibraryKeys, SigningKey};

    use super::*;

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
            format: FORMAT,
        }
    }

    fn secret_free(text: &str) {
        for secret in ["5a5a", "6b6b", "90, 90", "107, 107"] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    fn found(path: &Path) -> Identity {
        match read(path).unwrap() {
            Stored::Found(found) => *found,
            other => panic!("not read back: {other:?}"),
        }
    }

    #[test]
    fn an_identity_round_trips_through_its_file_and_only_its_owner_can_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(matches!(read(&path).unwrap(), Stored::Missing));
        write(&path, &identity()).unwrap();
        write(&path, &identity()).unwrap();
        let back = found(&path);
        assert_eq!(back.origin.as_str(), "https://sync.example.test");
        assert_eq!(back.device_label, "Study");
        assert_eq!(back.purpose, Purpose::Join);
        assert_eq!(back.registration, Registration::Member);
        assert!(!back.of_earlier_format());
        assert_eq!(
            back.credentials.to_bytes()[..],
            identity().credentials.to_bytes()[..]
        );
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE_NAME]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        secret_free(&format!("{back:?}"));
        remove(&path).unwrap();
        remove(&path).unwrap();
        assert!(matches!(read(&path).unwrap(), Stored::Missing));
    }

    /// Credentials made for a new library or from a recovery code carry a wrap secret, and are
    /// longer than those an earlier build stored; the file holds them whole.
    #[test]
    fn credentials_with_a_wrap_secret_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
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
            write(&path, &written).unwrap();
            let back = found(&path);
            assert_eq!(back.credentials.to_bytes()[..], bytes[..]);
            assert_eq!(back.registration, Registration::Pending);
            assert_eq!(back.purpose, Purpose::Create);
        }
    }

    /// The file an earlier build wrote, format 1 with 85 bytes of credentials, is read as a device
    /// registered without a wrap key, and the next write brings it to the current format.
    #[test]
    fn a_file_of_the_first_format_is_read_and_written_anew() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let mut first = MAGIC.to_vec();
        first.push(1);
        for text in ["https://sync.example.test", "Study"] {
            first.extend_from_slice(&u16::try_from(text.len()).unwrap().to_be_bytes());
            first.extend_from_slice(text.as_bytes());
        }
        let credentials = identity().credentials.to_bytes();
        assert_eq!(credentials.len(), 85);
        first.extend_from_slice(&credentials);
        std::fs::write(&path, &first).unwrap();

        let back = found(&path);
        assert!(back.of_earlier_format());
        assert_eq!(back.purpose, Purpose::Unknown);
        assert_eq!(back.registration, Registration::NotMember);
        assert_eq!(back.device_label, "Study");
        assert_eq!(back.credentials.to_bytes()[..], credentials[..]);

        write(&path, &back).unwrap();
        assert_eq!(std::fs::read(&path).unwrap()[4], FORMAT);
        let again = found(&path);
        assert!(!again.of_earlier_format());
        assert_eq!(again.purpose, Purpose::Unknown);
        assert_eq!(again.registration, Registration::NotMember);
        assert_eq!(again.credentials.to_bytes()[..], credentials[..]);
    }

    /// A write that stopped after filling its temporary leaves the secret on disk until the next
    /// write or removal, which take it away.
    #[test]
    fn a_temporary_left_by_a_stopped_write_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let left = || {
            let stray = dir.path().join(format!("{TEMPORARY}stopped"));
            std::fs::write(&stray, encode(&identity()).unwrap()).unwrap();
            stray
        };
        let stray = left();
        write(&path, &identity()).unwrap();
        assert!(!stray.exists());
        assert!(path.exists());
        let stray = left();
        remove(&path).unwrap();
        assert!(!stray.exists());
        assert!(!path.exists());
        let stray = left();
        remove(&path).unwrap();
        assert!(!stray.exists());
    }

    #[test]
    fn a_file_this_version_did_not_write_is_unreadable_and_never_shown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let good = encode(&identity()).unwrap();
        let mut unknown_purpose = good.to_vec();
        unknown_purpose[5] = 9;
        let mut unknown_registration = good.to_vec();
        unknown_registration[6] = 9;
        let mut no_format = good.to_vec();
        no_format[4] = 0;
        let cut = good[..good.len() - 1].to_vec();
        let mut longer = good.to_vec();
        longer.push(0);
        for bytes in [
            unknown_purpose,
            unknown_registration,
            no_format,
            cut,
            longer,
            b"BMSI".to_vec(),
            Vec::new(),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            let stored = read(&path).unwrap();
            assert!(matches!(stored, Stored::Unreadable), "{stored:?}");
        }
    }

    /// A later format is told apart from damage, so the reader is asked to update the app rather
    /// than to join again.
    #[test]
    fn a_file_of_a_later_format_is_newer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let mut later = encode(&identity()).unwrap().to_vec();
        later[4] = FORMAT + 1;
        std::fs::write(&path, &later).unwrap();
        let stored = read(&path).unwrap();
        assert!(matches!(stored, Stored::Newer), "{stored:?}");
    }
}
