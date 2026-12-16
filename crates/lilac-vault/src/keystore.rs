//! OS keychain abstraction and in-memory test store.

use std::collections::HashMap;
use std::sync::Mutex;

use base64::Engine as _;
use zeroize::Zeroizing;

use crate::error::{VaultError, VaultResult};

/// Service name used for entries stored in the OS keychain.
pub const KEYRING_SERVICE: &str = "lilac";

/// Storage backend for the keychain-wrapped DEK's key-encryption key (KEK).
///
/// Implementations must be safe to share across threads. Values are raw KEK
/// bytes (32 bytes for vaults created by this crate).
pub trait KeyStore: Send + Sync {
    /// Fetch a stored value, or `Ok(None)` if the account does not exist.
    fn get(&self, account: &str) -> VaultResult<Option<Vec<u8>>>;
    /// Store (create or overwrite) a value for `account`.
    fn set(&self, account: &str, value: &[u8]) -> VaultResult<()>;
    /// Delete an entry. Deleting a missing entry is not an error.
    fn delete(&self, account: &str) -> VaultResult<()>;
    /// Whether the backing store is usable in the current environment.
    fn available(&self) -> bool;
}

/// OS keychain-backed store using the `keyring` crate (Windows Credential
/// Manager, macOS Keychain, Linux Secret Service).
///
/// The KEK bytes are stored base64-encoded as a keyring password for maximum
/// portability across platform credential stores.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemKeyStore;

impl SystemKeyStore {
    /// Create a new system key store handle.
    pub fn new() -> Self {
        Self
    }

    fn entry(account: &str) -> VaultResult<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, account)
            .map_err(|e| VaultError::Keychain(e.to_string()))
    }
}

impl KeyStore for SystemKeyStore {
    fn get(&self, account: &str) -> VaultResult<Option<Vec<u8>>> {
        let entry = Self::entry(account)?;
        match entry.get_password() {
            Ok(encoded) => {
                let encoded = Zeroizing::new(encoded);
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(encoded.as_bytes())
                    .map_err(|_| {
                        VaultError::Keychain("keychain entry is not valid base64".to_string())
                    })?;
                Ok(Some(decoded))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(VaultError::Keychain(e.to_string())),
        }
    }

    fn set(&self, account: &str, value: &[u8]) -> VaultResult<()> {
        let entry = Self::entry(account)?;
        let encoded = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(value));
        entry
            .set_password(&encoded)
            .map_err(|e| VaultError::Keychain(e.to_string()))
    }

    fn delete(&self, account: &str) -> VaultResult<()> {
        let entry = Self::entry(account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(VaultError::Keychain(e.to_string())),
        }
    }

    fn available(&self) -> bool {
        // Initializes the platform store on first use and probes an entry so
        // that missing Secret Service / D-Bus on Linux returns `false`
        // gracefully instead of panicking later.
        if keyring::Entry::store_status().is_err() {
            return false;
        }
        match keyring::Entry::new(KEYRING_SERVICE, "__lilac_availability_probe__") {
            Ok(entry) => matches!(
                entry.get_password(),
                Ok(_) | Err(keyring::Error::NoEntry) | Err(keyring::Error::BadEncoding(_))
            ),
            Err(_) => false,
        }
    }
}

/// In-memory key store for tests and headless/portable use.
#[derive(Debug, Default)]
pub struct MemoryKeyStore {
    entries: Mutex<HashMap<String, Zeroizing<Vec<u8>>>>,
}

impl MemoryKeyStore {
    /// Create an empty in-memory key store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an account is present (useful in tests).
    pub fn contains(&self, account: &str) -> bool {
        let guard = match self.entries.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.contains_key(account)
    }

    /// Remove all entries (zeroizing stored values).
    pub fn clear(&self) {
        let mut guard = match self.entries.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.clear();
    }
}

impl KeyStore for MemoryKeyStore {
    fn get(&self, account: &str) -> VaultResult<Option<Vec<u8>>> {
        let guard = match self.entries.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        Ok(guard.get(account).map(|v| v.to_vec()))
    }

    fn set(&self, account: &str, value: &[u8]) -> VaultResult<()> {
        let mut guard = match self.entries.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.insert(account.to_string(), Zeroizing::new(value.to_vec()));
        Ok(())
    }

    fn delete(&self, account: &str) -> VaultResult<()> {
        let mut guard = match self.entries.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(account);
        Ok(())
    }

    fn available(&self) -> bool {
        true
    }
}
