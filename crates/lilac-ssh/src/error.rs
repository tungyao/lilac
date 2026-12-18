//! Error types for `lilac-ssh`.

use std::time::Duration;

use thiserror::Error;

use crate::auth::AuthAttempt;

/// Convenience result alias for this crate.
pub type Result<T> = std::result::Result<T, SshError>;

/// Errors produced while negotiating an upstream proxy tunnel.
#[derive(Debug, Error)]
pub enum ProxyError {
    /// Underlying socket I/O failure during the proxy handshake.
    #[error("proxy I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The proxy handshake did not finish within the configured timeout.
    #[error("proxy handshake timed out after {0:?}")]
    Timeout(Duration),

    /// SOCKS5 server asked for username/password auth but none were configured.
    #[error(
        "SOCKS5 proxy requires username/password authentication, but no credentials were provided"
    )]
    Socks5AuthRequired,

    /// SOCKS5 server did not accept any of the offered authentication methods.
    #[error("SOCKS5 proxy selected no acceptable authentication method (0x{0:02x})")]
    Socks5NoAcceptableMethod(u8),

    /// SOCKS5 RFC 1929 username/password authentication was rejected.
    #[error("SOCKS5 username/password authentication failed (status 0x{0:02x})")]
    Socks5AuthFailed(u8),

    /// SOCKS5 reply 0x01: general SOCKS server failure.
    #[error("SOCKS5 proxy: general failure")]
    Socks5GeneralFailure,

    /// SOCKS5 reply 0x02: connection not allowed by ruleset.
    #[error("SOCKS5 proxy: connection not allowed by ruleset")]
    Socks5NotAllowed,

    /// SOCKS5 reply 0x03: network unreachable.
    #[error("SOCKS5 proxy: network unreachable")]
    Socks5NetworkUnreachable,

    /// SOCKS5 reply 0x04: host unreachable.
    #[error("SOCKS5 proxy: host unreachable")]
    Socks5HostUnreachable,

    /// SOCKS5 reply 0x05: connection refused.
    #[error("SOCKS5 proxy: connection refused")]
    Socks5ConnectionRefused,

    /// SOCKS5 reply 0x06: TTL expired.
    #[error("SOCKS5 proxy: TTL expired")]
    Socks5TtlExpired,

    /// SOCKS5 reply 0x07: command not supported.
    #[error("SOCKS5 proxy: command not supported")]
    Socks5CommandNotSupported,

    /// SOCKS5 reply 0x08: address type not supported.
    #[error("SOCKS5 proxy: address type not supported")]
    Socks5AddressTypeNotSupported,

    /// SOCKS5 reply with an unknown reply code.
    #[error("SOCKS5 proxy: unknown reply code 0x{0:02x}")]
    Socks5UnknownReply(u8),

    /// SOCKS5 protocol violation (bad version, malformed reply, ...).
    #[error("SOCKS5 protocol error: {0}")]
    Socks5Protocol(String),

    /// HTTP proxy returned 407 Proxy Authentication Required.
    #[error("HTTP CONNECT proxy: authentication required (HTTP 407)")]
    HttpAuthRequired,

    /// HTTP proxy returned a non-2xx, non-407 status.
    #[error("HTTP CONNECT proxy: HTTP {status} {reason}")]
    HttpStatus {
        /// HTTP status code returned by the proxy.
        status: u16,
        /// Reason phrase (may be empty).
        reason: String,
    },

    /// HTTP proxy response was malformed or truncated.
    #[error("HTTP CONNECT protocol error: {0}")]
    HttpProtocol(String),
}

/// Top-level error type returned by `lilac-ssh`.
#[derive(Debug, Error)]
pub enum SshError {
    /// Invalid connection route (empty host, proxy and ProxyCommand both set, ...).
    #[error("invalid route: {0}")]
    InvalidRoute(String),

    /// TCP connection failed.
    #[error("TCP connection to {host}:{port} failed: {source}")]
    Tcp {
        /// Target host.
        host: String,
        /// Target port.
        port: u16,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },

    /// TCP connection or proxy handshake timed out.
    #[error("connection to {host}:{port} timed out after {timeout:?}")]
    ConnectTimeout {
        /// Host that timed out.
        host: String,
        /// Port.
        port: u16,
        /// Configured timeout.
        timeout: Duration,
    },

    /// Upstream proxy negotiation failed.
    #[error(transparent)]
    Proxy(#[from] ProxyError),

    /// ProxyCommand could not be spawned or failed.
    #[error("ProxyCommand failed: {0}")]
    ProxyCommand(String),

    /// SSH protocol / transport failure.
    #[error(transparent)]
    Russh(#[from] russh::Error),

    /// Server host key was rejected (user declined or confirmation failed).
    #[error("host key for {host}:{port} was rejected: {reason}")]
    HostKeyRejected {
        /// Host whose key was rejected.
        host: String,
        /// Port.
        port: u16,
        /// Fingerprint of the rejected key.
        fingerprint: String,
        /// Human-readable reason (new host / changed key).
        reason: String,
    },

    /// All configured authentication methods were rejected by the server.
    #[error("authentication failed for {username}@{host}:{port}")]
    AuthenticationFailed {
        /// Target host.
        host: String,
        /// Target port.
        port: u16,
        /// User name.
        username: String,
        /// Methods that were attempted (contains no secrets).
        attempts: Vec<AuthAttempt>,
        /// Methods the server suggested on the last failure.
        remaining_methods: Vec<String>,
    },

    /// Private key could not be parsed or decrypted.
    #[error("key error: {0}")]
    Key(String),

    /// A passphrase is required to decrypt an encrypted private key.
    #[error("private key is encrypted and requires a passphrase")]
    PassphraseRequired,

    /// A passphrase was provided but did not decrypt the key.
    #[error("failed to decrypt private key (wrong passphrase?)")]
    InvalidPassphrase,

    /// Known-hosts file could not be read or written.
    #[error("known_hosts error: {0}")]
    KnownHosts(String),

    /// TOTP configuration or generation failed.
    #[error("TOTP error: {0}")]
    Totp(String),

    /// Interactive prompt failed or was cancelled.
    #[error("prompt error: {0}")]
    Prompt(String),

    /// Requested operation was rejected by the server.
    #[error("request denied by server: {0}")]
    RequestDenied(String),

    /// Channel closed unexpectedly.
    #[error("channel closed: {0}")]
    ChannelClosed(String),

    /// Keepalive ping received no reply within the allotted time.
    #[error("ping timed out after {0:?}")]
    PingTimeout(Duration),

    /// SSH agent error.
    #[error("SSH agent error: {0}")]
    Agent(String),

    /// Local I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
