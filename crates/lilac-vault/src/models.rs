//! Serializable metadata models stored in `vault.db`.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::util::now_unix;

/// Proxy protocol for an upstream connection proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    /// SOCKS5 (RFC 1928/1929).
    Socks5,
    /// HTTP `CONNECT`.
    HttpConnect,
}

/// How a host authenticates to the SSH server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HostAuth {
    /// Password is stored in `secrets` with `owner_kind = "host"`,
    /// `owner_id = host.id`, `field = "password"`.
    #[default]
    Password,
    /// Use a shared credential from the `credentials` table.
    Credential {
        #[serde(alias = "id")]
        credential_id: String,
    },
    /// No stored authentication (e.g. SSH agent / none).
    None,
}

/// Connection route to a host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HostRoute {
    /// Direct TCP connection.
    #[default]
    Direct,
    /// Chain through one or more jump hosts (in order).
    Jump { host_ids: Vec<String> },
    /// Connect via an upstream SOCKS5 or HTTP CONNECT proxy.
    Proxy {
        kind: ProxyKind,
        host: String,
        port: u16,
        username: Option<String>,
        /// Whether a proxy password is stored in `secrets` under field
        /// `"proxy_password"`.
        #[serde(alias = "has_password")]
        password: bool,
    },
    /// Use a local ProxyCommand.
    ProxyCommand(String),
}

/// Per-host terminal / connection options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostOptions {
    /// Keepalive interval in seconds (0 disables keepalives).
    pub keepalive_secs: u32,
    /// Allow legacy SSH algorithms (CBC, SHA-1, ...).
    pub legacy_algorithms: bool,
    /// Terminal character encoding.
    pub charset: String,
    /// Backspace character/semantics sent to the server.
    pub backspace: String,
    /// Whether TOTP auto-fill is enabled for this host.
    #[serde(alias = "totp")]
    pub totp_enabled: bool,
    /// Commands sent after the session opens.
    pub login_commands: Vec<String>,
    /// Optional compression override.
    #[serde(default)]
    pub compression: Option<bool>,
    /// Optional TCP_NODELAY override.
    #[serde(default)]
    pub nodelay: Option<bool>,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            keepalive_secs: 30,
            legacy_algorithms: false,
            charset: "utf-8".to_string(),
            backspace: "delete".to_string(),
            totp_enabled: false,
            login_commands: Vec::new(),
            compression: None,
            nodelay: None,
        }
    }
}

/// A saved SSH host / session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    /// UUID string.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Optional parent group id.
    pub group_id: Option<String>,
    /// Hostname or IP address.
    pub address: String,
    /// TCP port (usually 22).
    pub port: u16,
    /// Default username.
    pub username: Option<String>,
    /// Authentication mode.
    pub auth: HostAuth,
    /// Connection route.
    pub route: HostRoute,
    /// Per-host options.
    pub options: HostOptions,
    /// Unix timestamp (seconds).
    pub created_at: i64,
    /// Unix timestamp (seconds).
    pub updated_at: i64,
}

impl Host {
    /// Create a new host with a generated UUID and current timestamps.
    pub fn new(name: impl Into<String>, address: impl Into<String>, port: u16) -> Self {
        let now = now_unix();
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            group_id: None,
            address: address.into(),
            port,
            username: None,
            auth: HostAuth::default(),
            route: HostRoute::default(),
            options: HostOptions::default(),
            created_at: now,
            updated_at: now,
        }
    }
}

/// A group/folder for organizing hosts (optionally nested).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// UUID string.
    pub id: String,
    /// Optional parent group id.
    pub parent_id: Option<String>,
    /// Display name.
    pub name: String,
    /// Sort order within siblings.
    pub sort: i64,
}

impl Group {
    /// Create a new group with a generated UUID and `sort = 0`.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            parent_id: None,
            name: name.into(),
            sort: 0,
        }
    }
}

/// Kind of a shared credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// Password stored in `secrets` (`field = "password"`).
    Password,
    /// Private key stored in `secrets` (`field = "private_key"` and optional
    /// `field = "passphrase"`).
    Key,
    /// SSH agent / Pageant.
    Agent,
}

impl CredentialKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Key => "key",
            Self::Agent => "agent",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "password" => Some(Self::Password),
            "key" => Some(Self::Key),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// A shared credential (metadata only; secrets live in `secrets`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    /// UUID string.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Credential kind.
    pub kind: CredentialKind,
    /// Optional username associated with this credential.
    pub username: Option<String>,
    /// Key algorithm (e.g. `ssh-ed25519`) for key credentials.
    pub key_algorithm: Option<String>,
    /// OpenSSH public key line for key credentials.
    pub public_key: Option<String>,
    /// Whether a passphrase secret is stored.
    pub has_passphrase: bool,
    /// Unix timestamp (seconds).
    pub created_at: i64,
    /// Unix timestamp (seconds).
    pub updated_at: i64,
}

impl Credential {
    /// Create a new credential with a generated UUID and current timestamps.
    pub fn new(name: impl Into<String>, kind: CredentialKind) -> Self {
        let now = now_unix();
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            kind,
            username: None,
            key_algorithm: None,
            public_key: None,
            has_passphrase: false,
            created_at: now,
            updated_at: now,
        }
    }
}

/// Direction / type of a port forwarding rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardKind {
    /// Local (`-L`).
    Local,
    /// Remote (`-R`).
    Remote,
    /// Dynamic SOCKS5 proxy (`-D`).
    Dynamic,
}

impl ForwardKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
            Self::Dynamic => "dynamic",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Self::Local),
            "remote" => Some(Self::Remote),
            "dynamic" => Some(Self::Dynamic),
            _ => None,
        }
    }
}

/// A port forwarding rule attached to a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardRule {
    /// UUID string.
    pub id: String,
    /// Host this rule belongs to.
    pub host_id: String,
    /// Forwarding kind.
    pub kind: ForwardKind,
    /// Local bind address (e.g. `127.0.0.1`).
    pub bind_host: String,
    /// Local bind port.
    pub bind_port: u16,
    /// Remote target host (None for dynamic forwarding).
    pub target_host: Option<String>,
    /// Remote target port (None for dynamic forwarding).
    pub target_port: Option<u16>,
    /// Start automatically when the host connects.
    pub auto_start: bool,
}

/// A trusted SSH host key (trust-on-first-use / known_hosts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownHostRecord {
    /// Hostname or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Key type (e.g. `ssh-ed25519`).
    pub key_type: String,
    /// OpenSSH public key blob (base64) or full public key line.
    pub public_key: String,
    /// SHA256 fingerprint.
    pub fingerprint: String,
    /// Unix timestamp (seconds).
    pub added_at: i64,
}
