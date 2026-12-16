//! `lilac-vault` — local encrypted vault with SQLite metadata and
//! envelope-encrypted per-field secrets.
//!
//! * Metadata (hosts, groups, credentials, known hosts, forwards, settings) is
//!   stored in `vault.db` (SQLite, WAL mode, `foreign_keys = ON`, versioned
//!   migrations via `PRAGMA user_version`).
//! * Secret fields are encrypted with XChaCha20-Poly1305 under a random 32-byte
//!   DEK, with a random 24-byte nonce and AAD
//!   `lilac-v1|{owner_kind}|{owner_id}|{field}`.
//! * The DEK is wrapped either by a key derived from an optional master
//!   password with Argon2id (m=64 MiB, t=3, p=1) or by a random KEK stored in
//!   the OS keychain (`keyring`, service `"lilac"`, account
//!   `vault-key:<vault_id>`). Both wraps can coexist.
//!
//! See [`Vault`] for lock/bootstrap semantics.

mod crypto;
mod db;
mod error;
mod keystore;
mod models;
mod util;
mod vault;

#[cfg(test)]
mod tests;

pub use crypto::{
    CURRENT_KEY_VERSION, KDF_MEMORY_KIB, KDF_OUTPUT_LEN, KDF_PARALLELISM, KDF_TIME_COST,
};
pub use db::SCHEMA_VERSION;
pub use error::{VaultError, VaultResult};
pub use keystore::{KEYRING_SERVICE, KeyStore, MemoryKeyStore, SystemKeyStore};
pub use models::{
    Credential, CredentialKind, ForwardKind, ForwardRule, Group, Host, HostAuth, HostOptions,
    HostRoute, KnownHostRecord, ProxyKind,
};
pub use vault::Vault;
