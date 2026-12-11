//! Where this device's sync secrets are kept when not in the identity file: the system keychain,
//! behind [`Keychain`] so that tests use a store in memory and never the reader's own.
//!
//! Each item is named by the identity file that points to it, under the service [`SERVICE`]. A
//! store's errors can carry what it was given (a secret that was not text, for one), so none is
//! kept or shown: only which of [`KeychainError`]'s two kinds it was.

use std::sync::{Arc, Mutex};

use zeroize::Zeroizing;

/// The service every item is filed under, as the system's keychain viewer shows it.
pub(crate) const SERVICE: &str = "Bookmole sync";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeychainError {
    /// There is no keychain to ask: none on this system, or no Secret Service on the session
    /// bus, as on a server or in a container.
    Unavailable,
    /// The keychain answered and refused: locked, access denied, or a failure of its own.
    Failed,
}

/// A store of named secrets. Calls may block (on a prompt to unlock, say), so the engine makes
/// them off its executor.
pub(crate) trait Keychain: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError>;
    fn set(&self, name: &str, secret: &[u8]) -> Result<(), KeychainError>;
    /// Removing what is not there is not an error.
    fn delete(&self, name: &str) -> Result<(), KeychainError>;
}

/// The system's keychain: the login keychain on macOS, the Secret Service on Linux, and none
/// elsewhere.
#[derive(Default)]
pub(crate) struct SystemKeychain {
    store: Mutex<Option<Arc<keyring_core::CredentialStore>>>,
}

impl SystemKeychain {
    /// The store, opened on first use. A failure to open is not kept, so a keychain that starts
    /// later (a session bus that comes up after the app) is found by a later call.
    fn store(&self) -> Result<Arc<keyring_core::CredentialStore>, KeychainError> {
        let mut store = self
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(open) = store.as_ref() {
            return Ok(open.clone());
        }
        let open = open_store()?;
        *store = Some(open.clone());
        Ok(open)
    }

    fn entry(&self, name: &str) -> Result<keyring_core::Entry, KeychainError> {
        self.store()?
            .build(SERVICE, name, None)
            .map_err(|e| kind(&e))
    }
}

#[cfg(target_os = "macos")]
fn open_store() -> Result<Arc<keyring_core::CredentialStore>, KeychainError> {
    match apple_native_keyring_store::keychain::Store::new() {
        Ok(store) => Ok(store),
        Err(_) => Err(KeychainError::Unavailable),
    }
}

#[cfg(target_os = "linux")]
fn open_store() -> Result<Arc<keyring_core::CredentialStore>, KeychainError> {
    match zbus_secret_service_keyring_store::Store::new() {
        Ok(store) => Ok(store),
        Err(_) => Err(KeychainError::Unavailable),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn open_store() -> Result<Arc<keyring_core::CredentialStore>, KeychainError> {
    Err(KeychainError::Unavailable)
}

/// Every error of a store that opened is a refusal; the error itself is dropped unread.
fn kind(_: &keyring_core::Error) -> KeychainError {
    KeychainError::Failed
}

impl Keychain for SystemKeychain {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
        match self.entry(name)?.get_secret() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(kind(&e)),
        }
    }

    fn set(&self, name: &str, secret: &[u8]) -> Result<(), KeychainError> {
        self.entry(name)?.set_secret(secret).map_err(|e| kind(&e))
    }

    fn delete(&self, name: &str) -> Result<(), KeychainError> {
        match self.entry(name)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(kind(&e)),
        }
    }
}

/// A keychain in memory, for tests: what it holds can be read back to check that a secret went
/// there and nowhere else, and it can be made to fail.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryKeychain {
    pub(crate) items: Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
    pub(crate) failing: Mutex<Option<KeychainError>>,
    /// Fail every `set` after this many have succeeded, as a process stopped part-way would.
    pub(crate) sets_left: Mutex<Option<usize>>,
    /// Every call waits this long first, as a keychain showing an unlock prompt nobody answers.
    pub(crate) stall: Mutex<Option<std::time::Duration>>,
    /// Every removal fails, as a keychain that lets an item be read but not removed would.
    pub(crate) refuse_deletes: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl MemoryKeychain {
    pub(crate) fn fail(&self, failing: Option<KeychainError>) {
        *self.failing.lock().unwrap() = failing;
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.items.lock().unwrap().keys().cloned().collect()
    }

    fn check(&self) -> Result<(), KeychainError> {
        let stall = *self.stall.lock().unwrap();
        if let Some(stall) = stall {
            std::thread::sleep(stall);
        }
        match *self.failing.lock().unwrap() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
impl Keychain for MemoryKeychain {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
        self.check()?;
        Ok(self
            .items
            .lock()
            .unwrap()
            .get(name)
            .map(|s| Zeroizing::new(s.clone())))
    }

    fn set(&self, name: &str, secret: &[u8]) -> Result<(), KeychainError> {
        self.check()?;
        let mut left = self.sets_left.lock().unwrap();
        match left.as_mut() {
            Some(0) => return Err(KeychainError::Failed),
            Some(n) => *n -= 1,
            None => {}
        }
        self.items
            .lock()
            .unwrap()
            .insert(name.to_owned(), secret.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), KeychainError> {
        self.check()?;
        if self
            .refuse_deletes
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(KeychainError::Failed);
        }
        self.items.lock().unwrap().remove(name);
        Ok(())
    }
}
