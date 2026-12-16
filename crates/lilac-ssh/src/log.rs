//! Structured connection log events and negotiated connection info.
//!
//! Log events never contain passwords, passphrases, TOTP secrets or
//! keyboard-interactive answers.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::auth::AuthMethodKind;

/// Negotiated SSH algorithms for a connection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedAlgorithms {
    /// Key exchange algorithm.
    pub kex: String,
    /// Host key algorithm.
    pub host_key: String,
    /// Client-to-server cipher.
    pub cipher_client_to_server: String,
    /// Server-to-client cipher.
    pub cipher_server_to_client: String,
    /// Client-to-server MAC.
    pub mac_client_to_server: String,
    /// Server-to-client MAC.
    pub mac_server_to_client: String,
    /// Client-to-server compression.
    pub compression_client_to_server: String,
    /// Server-to-client compression.
    pub compression_server_to_client: String,
}

/// Information about the verified server host key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKeyInfo {
    /// SSH key algorithm (e.g. `ssh-ed25519`).
    pub key_type: String,
    /// SHA256 fingerprint (`SHA256:...`).
    pub fingerprint: String,
}

/// Information collected from the target connection handshake.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    /// Remote SSH identification string, e.g. `SSH-2.0-OpenSSH_9.6p1`.
    pub server_version: Option<String>,
    /// Negotiated algorithms.
    pub algorithms: Option<NegotiatedAlgorithms>,
    /// Verified target host key.
    pub host_key: Option<HostKeyInfo>,
}

/// Structured connection-log event (no secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LogEvent {
    /// A generic route step.
    RouteStep {
        /// Short step identifier.
        step: String,
        /// Human-readable detail (addresses/usernames only).
        detail: String,
    },
    /// Opening a TCP connection.
    TcpConnecting {
        /// Host.
        host: String,
        /// Port.
        port: u16,
    },
    /// TCP connection established.
    TcpConnected {
        /// Host.
        host: String,
        /// Port.
        port: u16,
    },
    /// Starting an upstream proxy tunnel.
    ProxyConnecting {
        /// Proxy kind (`socks5` / `http_connect`).
        kind: String,
        /// Proxy host.
        host: String,
        /// Proxy port.
        port: u16,
        /// Destination host requested through the proxy.
        target_host: String,
        /// Destination port requested through the proxy.
        target_port: u16,
    },
    /// Upstream proxy tunnel established.
    ProxyConnected {
        /// Proxy kind.
        kind: String,
        /// Proxy host.
        host: String,
        /// Proxy port.
        port: u16,
    },
    /// Starting a ProxyCommand process.
    ProxyCommandStarted {
        /// Command line (must not contain secrets).
        command: String,
    },
    /// Connecting/authenticating a jump host.
    JumpConnecting {
        /// Zero-based hop index.
        index: usize,
        /// Jump host.
        host: String,
        /// Jump port.
        port: u16,
        /// Jump user name.
        username: String,
    },
    /// Jump host authenticated.
    JumpConnected {
        /// Zero-based hop index.
        index: usize,
        /// Jump host.
        host: String,
        /// Jump port.
        port: u16,
        /// Jump user name.
        username: String,
    },
    /// Remote SSH server identification string.
    ServerVersion {
        /// Host.
        host: String,
        /// Port.
        port: u16,
        /// Identification string.
        version: String,
    },
    /// Host key was checked against `known_hosts`.
    HostKey {
        /// Host.
        host: String,
        /// Port.
        port: u16,
        /// Key algorithm.
        key_type: String,
        /// SHA256 fingerprint.
        fingerprint: String,
        /// `match`, `unknown`, `mismatch`, `accepted` or `rejected`.
        status: String,
    },
    /// Host key was rejected by the user or policy.
    HostKeyRejected {
        /// Host.
        host: String,
        /// Port.
        port: u16,
        /// Key algorithm.
        key_type: String,
        /// SHA256 fingerprint.
        fingerprint: String,
    },
    /// Negotiated algorithms.
    Algorithms {
        /// Host.
        host: String,
        /// Port.
        port: u16,
        /// Negotiated algorithms.
        algorithms: NegotiatedAlgorithms,
    },
    /// An authentication method is being attempted.
    AuthAttempt {
        /// Host.
        host: String,
        /// Port.
        port: u16,
        /// User name.
        username: String,
        /// Method name (never contains secrets).
        method: String,
    },
    /// Result of one authentication attempt.
    AuthResult {
        /// Host.
        host: String,
        /// Port.
        port: u16,
        /// User name.
        username: String,
        /// Method name.
        method: String,
        /// Whether the attempt succeeded.
        success: bool,
        /// Optional non-secret detail (e.g. remaining methods or key type).
        detail: Option<String>,
    },
    /// Informational message.
    Info {
        /// Message text.
        message: String,
    },
}

/// Thread-safe log collector attached to a [`crate::Connection`].
#[derive(Debug, Default)]
pub struct LogSink {
    events: Mutex<Vec<LogEvent>>,
}

impl LogSink {
    /// Create an empty log sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append an event.
    pub fn push(&self, event: LogEvent) {
        if let Ok(mut events) = self.events.lock() {
            events.push(event);
        }
    }

    /// Snapshot all recorded events.
    pub fn snapshot(&self) -> Vec<LogEvent> {
        self.events
            .lock()
            .map(|events| events.clone())
            .unwrap_or_default()
    }
}

impl LogEvent {
    /// Short method label for logging.
    pub fn auth_method_label(kind: AuthMethodKind) -> String {
        kind.as_str().to_string()
    }
}
