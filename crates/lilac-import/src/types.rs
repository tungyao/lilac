//! Public output types shared by all importers.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Protocol of an imported host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportedProtocol {
    /// SSH / SFTP / SCP.
    Ssh,
    /// Telnet.
    Telnet,
    /// Serial line (reserved; currently no importer emits this).
    Serial,
    /// Any other protocol.
    Other,
}

/// Source application/format of an imported item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportSource {
    /// PuTTY (`.reg`, `~/.putty/sessions`, Windows registry).
    Putty,
    /// WinSCP (`WinSCP.ini`, Windows registry).
    WinScp,
    /// OpenSSH (`~/.ssh/config`).
    OpenSsh,
}

/// Kind of upstream proxy imported from another client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyKind {
    /// SOCKS5 proxy.
    Socks5,
    /// HTTP CONNECT proxy.
    Http,
    /// Unsupported/unknown proxy type.
    Other,
}

/// Proxy settings associated with an imported host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedProxy {
    /// Proxy protocol kind.
    pub kind: ProxyKind,
    /// Proxy host name or IP address.
    pub host: String,
    /// Proxy TCP port.
    pub port: u16,
    /// Optional proxy username (passwords are never imported).
    pub username: Option<String>,
}

/// A host/session imported from another SSH/SFTP client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedHost {
    /// Display name / session alias.
    pub name: String,
    /// Connection protocol.
    pub protocol: ImportedProtocol,
    /// Target host name or IP address.
    pub address: String,
    /// Target TCP port (default 22).
    pub port: u16,
    /// Login user name, if known.
    pub username: Option<String>,
    /// Group/folder path (outermost first; empty for top-level).
    pub group_path: Vec<String>,
    /// Path to a public/private key file, if configured.
    pub key_path: Option<PathBuf>,
    /// Upstream proxy configuration, if supported and configured.
    pub proxy: Option<ImportedProxy>,
    /// Jump host string (`[user@]host[:port]`) for single-hop jump configuration.
    pub jump_host: Option<String>,
    /// Source application/format.
    pub source: ImportSource,
    /// Non-fatal issues encountered while importing this host.
    pub warnings: Vec<String>,
    /// Optional host key learned from the source (e.g. WinSCP `HostKey`).
    #[serde(default)]
    pub host_key: Option<ImportedKnownHost>,
}

/// A private key imported and normalized to OpenSSH format.
///
/// The private key material is held in a [`Zeroizing<String>`] and is redacted
/// from `Debug` output.
#[derive(Clone)]
pub struct ImportedKey {
    /// Suggested display name (the key comment if present, otherwise algorithm).
    pub name: String,
    /// Normalized, unencrypted OpenSSH private key (`-----BEGIN OPENSSH PRIVATE KEY-----`).
    pub openssh_private_key: Zeroizing<String>,
    /// OpenSSH public key line (`ssh-ed25519 AAAA... comment`), if available.
    pub public_key: Option<String>,
    /// Key algorithm identifier (e.g. `ssh-ed25519`, `ecdsa-sha2-nistp256`, `ssh-rsa`).
    pub algorithm: String,
    /// Key comment, if present.
    pub comment: Option<String>,
    /// Whether the input key was passphrase-protected.
    pub was_passphrase_protected: bool,
}

impl fmt::Debug for ImportedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportedKey")
            .field("name", &self.name)
            .field("openssh_private_key", &"<redacted>")
            .field("public_key", &self.public_key)
            .field("algorithm", &self.algorithm)
            .field("comment", &self.comment)
            .field("was_passphrase_protected", &self.was_passphrase_protected)
            .finish()
    }
}

/// A known host key imported from `known_hosts` or an INI `HostKey` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedKnownHost {
    /// Host name or IP address (without brackets).
    pub host: String,
    /// TCP port (default 22).
    pub port: u16,
    /// SSH key algorithm (e.g. `ssh-ed25519`).
    pub key_type: String,
    /// Base64-encoded public key blob.
    pub public_key: String,
}

/// Result of parsing a `known_hosts`-style file, including skipped-entry warnings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownHostsParseResult {
    /// Successfully parsed known host entries.
    pub hosts: Vec<ImportedKnownHost>,
    /// Warnings for skipped entries (hashed entries are omitted silently).
    pub warnings: Vec<String>,
}
