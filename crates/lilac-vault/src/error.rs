//! Error types for the vault.
//!
//! Error messages never include secret values, passwords, or decrypted
//! plaintext.

use thiserror::Error;

/// Convenience result alias for vault operations.
pub type VaultResult<T> = std::result::Result<T, VaultError>;

/// Errors returned by [`crate::Vault`] and [`crate::KeyStore`] operations.
#[derive(Debug, Error)]
pub enum VaultError {
    /// The vault is locked and a secret operation requires the DEK.
    #[error("vault is locked")]
    Locked,
    /// The supplied master password did not decrypt the password wrap.
    #[error("invalid master password")]
    InvalidPassword,
    /// No master-password wrap is configured for this vault.
    #[error("no master password is set for this vault")]
    NoMasterPassword,
    /// A master-password wrap is already configured for this vault.
    #[error("a master password is already set for this vault")]
    MasterPasswordAlreadySet,
    /// An empty master password is rejected.
    #[error("master password must not be empty")]
    EmptyPassword,
    /// The OS keychain / custom key store is not usable in this environment.
    #[error("keychain is not available")]
    KeychainUnavailable,
    /// The vault has no keychain wrap and cannot create one in its current state.
    #[error("no keychain wrap is configured for this vault")]
    KeychainWrapMissing,
    /// The keychain wrap exists but the keychain entry is gone.
    #[error("keychain entry is missing")]
    KeychainEntryMissing,
    /// The keychain entry could not unwrap the DEK.
    #[error("keychain wrap could not be unlocked")]
    KeychainWrapInvalid,
    /// A platform keychain operation failed (never contains secret material).
    #[error("keychain operation failed: {0}")]
    Keychain(String),
    /// A cryptographic primitive failed.
    #[error("cryptographic operation failed: {0}")]
    Crypto(&'static str),
    /// AEAD authentication failed while decrypting a secret.
    #[error("secret decryption failed")]
    DecryptionFailed,
    /// Guarded secret memory allocation / protection failed.
    #[error("secure memory error: {0}")]
    SecureMemory(String),
    /// The secret row was encrypted with an unsupported key version.
    #[error("unsupported secret key version {0}")]
    UnsupportedKeyVersion(i64),
    /// Decrypted secret bytes were not valid UTF-8.
    #[error("secret value is not valid UTF-8")]
    InvalidSecretEncoding,
    /// Disabling the master password would leave no way to unwrap the DEK.
    #[error("cannot disable master password: keychain protection is unavailable")]
    DisableWithoutKeychain,
    /// Encrypted secrets exist in the database but no wrap is configured.
    #[error("vault contains encrypted secrets but no unlock method is configured")]
    UnprotectedVaultData,
    /// The database schema is newer than this crate supports.
    #[error("unsupported vault schema version {found} (supported: {supported})")]
    UnsupportedSchemaVersion { found: i32, supported: i32 },
    /// Malformed vault data (length mismatch, corrupt metadata, etc.).
    #[error("invalid vault data: {0}")]
    InvalidData(String),
    /// SQLite error.
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    /// Serde JSON error for model columns / settings.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    /// Filesystem error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
