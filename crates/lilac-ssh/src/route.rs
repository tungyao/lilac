//! Connection route types: endpoints, proxy configuration, jump hosts.

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// A TCP endpoint (host name or IP literal plus port).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Endpoint {
    /// Host name or IP address (IPv6 may be bare or bracketed).
    pub host: String,
    /// TCP port.
    pub port: u16,
}

impl Endpoint {
    /// Create a new endpoint.
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
        }
    }

    /// Host without surrounding IPv6 brackets.
    pub fn normalized_host(&self) -> &str {
        self.host.trim().trim_matches(|c| c == '[' || c == ']')
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_authority(&self.host, self.port))
    }
}

/// Upstream proxy protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    /// SOCKS5 (RFC 1928 / RFC 1929).
    Socks5,
    /// HTTP CONNECT tunnel (optionally with Basic auth).
    HttpConnect,
}

impl ProxyKind {
    /// Lower-case protocol name for logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            ProxyKind::Socks5 => "socks5",
            ProxyKind::HttpConnect => "http_connect",
        }
    }
}

/// Upstream proxy configuration.
///
/// `Debug` never prints the password.
#[derive(Clone)]
pub struct ProxyConfig {
    /// Proxy protocol.
    pub kind: ProxyKind,
    /// Proxy host.
    pub host: String,
    /// Proxy port.
    pub port: u16,
    /// Optional username (enables username/password or Basic auth).
    pub username: Option<String>,
    /// Optional password (zeroized on drop, redacted in Debug/logs).
    pub password: Option<Zeroizing<String>>,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// One jump host in a route.
#[derive(Clone)]
pub struct JumpHop {
    /// Address of the jump host.
    pub endpoint: Endpoint,
    /// User name used on the jump host.
    pub username: String,
    /// Authentication methods to try on the jump host, in order.
    pub auth: Vec<crate::auth::AuthMethod>,
}

impl fmt::Debug for JumpHop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JumpHop")
            .field("endpoint", &self.endpoint)
            .field("username", &self.username)
            .field("auth", &self.auth)
            .finish()
    }
}

/// A complete connection route.
///
/// The upstream `proxy` / `proxy_command` is applied only to the first hop
/// (the first entry in `jumps`, or `target` when there are no jumps). Each
/// jump host reaches the next endpoint with a `direct-tcpip` channel.
#[derive(Clone, Debug)]
pub struct Route {
    /// Final target endpoint.
    pub target: Endpoint,
    /// Jump hosts in connection order (closest first).
    pub jumps: Vec<JumpHop>,
    /// Optional upstream SOCKS5/HTTP CONNECT proxy for the first hop.
    pub proxy: Option<ProxyConfig>,
    /// Optional ProxyCommand used for the first hop (mutually exclusive with `proxy`).
    pub proxy_command: Option<String>,
}

impl Route {
    /// Direct route to a target (no jumps, no proxy).
    pub fn direct(target: Endpoint) -> Self {
        Self {
            target,
            jumps: Vec::new(),
            proxy: None,
            proxy_command: None,
        }
    }

    /// The endpoint contacted first from this machine.
    pub fn first_hop(&self) -> &Endpoint {
        self.jumps
            .first()
            .map(|hop| &hop.endpoint)
            .unwrap_or(&self.target)
    }
}

/// Format a host and port as `host:port`, wrapping IPv6 literals in brackets.
pub fn format_authority(host: &str, port: u16) -> String {
    let host = host.trim();
    let bare = host.trim_matches(|c| c == '[' || c == ']');
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

/// Format a host/port pair in OpenSSH `known_hosts` convention:
/// `host` for port 22, `[host]:port` for any other port.
pub fn format_known_host(host: &str, port: u16) -> String {
    let bare = host.trim().trim_matches(|c| c == '[' || c == ']');
    if port == 22 {
        bare.to_string()
    } else {
        format!("[{bare}]:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authority_formatting() {
        assert_eq!(format_authority("example.com", 22), "example.com:22");
        assert_eq!(format_authority("::1", 2222), "[::1]:2222");
        assert_eq!(format_authority("[::1]", 2222), "[::1]:2222");
        assert_eq!(format_authority("[2001:db8::1]", 22), "[2001:db8::1]:22");
        assert_eq!(Endpoint::new("host", 2200).to_string(), "host:2200");
        assert_eq!(Endpoint::new("[::1]", 22).normalized_host(), "::1");
    }

    #[test]
    fn known_host_formatting() {
        assert_eq!(format_known_host("example.com", 22), "example.com");
        assert_eq!(format_known_host("example.com", 2222), "[example.com]:2222");
        assert_eq!(format_known_host("::1", 22), "::1");
        assert_eq!(format_known_host("::1", 2222), "[::1]:2222");
        assert_eq!(format_known_host("[::1]", 2222), "[::1]:2222");
    }

    #[test]
    fn proxy_debug_redacts_password() {
        let proxy = ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".into(),
            port: 1080,
            username: Some("user".into()),
            password: Some(Zeroizing::new("s3cr3t".into())),
        };
        let text = format!("{proxy:?}");
        assert!(!text.contains("s3cr3t"));
        assert!(text.contains("redacted"));
    }
}
