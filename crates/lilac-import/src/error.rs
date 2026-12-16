//! Error types for importers.

/// Result alias used throughout this crate.
pub type Result<T> = std::result::Result<T, ImportError>;

/// Errors that can occur while importing hosts, known hosts, or private keys.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// An encrypted private key was provided without a passphrase.
    #[error("this private key is passphrase-protected; a passphrase is required")]
    PassphraseRequired,
    /// A passphrase was provided for an encrypted private key, but decryption failed.
    #[error("the passphrase for this private key is incorrect")]
    InvalidPassphrase,
    /// The input text does not look like a supported private key format.
    #[error("unsupported private key format: {0}")]
    UnsupportedKeyFormat(String),
    /// The private key is malformed or could not be decoded.
    #[error("invalid private key: {0}")]
    InvalidKey(String),
    /// The input file/registry/session text could not be parsed.
    #[error("parse error: {0}")]
    Parse(String),
    /// Filesystem error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Windows registry access error.
    #[error("Windows registry error: {0}")]
    Registry(String),
}
