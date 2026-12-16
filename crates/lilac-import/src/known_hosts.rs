//! OpenSSH `known_hosts` parser and helper for WinSCP `HostKey` values.

use crate::types::{ImportedKnownHost, KnownHostsParseResult};
use crate::util::valid_base64;

/// Parse a `known_hosts`-style text into known host entries.
///
/// - `[host]:port` entries use the specified port; plain hosts use port 22.
/// - Comma-separated host fields produce one entry per host.
/// - Hashed entries (`|1|...`) are omitted silently.
/// - `@cert-authority` / `@revoked` markers and malformed entries are skipped.
/// - Wildcard host patterns are skipped.
///
/// Use [`parse_known_hosts_with_warnings`] to also receive warnings for skipped entries.
pub fn parse_known_hosts(text: &str) -> Vec<ImportedKnownHost> {
    parse_known_hosts_with_warnings(text).hosts
}

/// Parse a `known_hosts`-style text, returning both entries and skip warnings.
pub fn parse_known_hosts_with_warnings(text: &str) -> KnownHostsParseResult {
    let mut result = KnownHostsParseResult::default();
    let text = crate::util::strip_bom(text);

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line_no = line_idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let Some(host_field) = tokens.next() else {
            continue;
        };
        if host_field.starts_with('@') {
            let marker = host_field;
            match marker.to_ascii_lowercase().as_str() {
                "@cert-authority" => result.warnings.push(format!(
                    "line {line_no}: skipped @cert-authority entry (certificate authorities are not imported)"
                )),
                "@revoked" => result
                    .warnings
                    .push(format!("line {line_no}: skipped @revoked entry")),
                _ => result
                    .warnings
                    .push(format!("line {line_no}: skipped entry with marker {marker}")),
            }
            continue;
        }
        let Some(key_type) = tokens.next() else {
            result
                .warnings
                .push(format!("line {line_no}: malformed known_hosts line"));
            continue;
        };
        let Some(public_key) = tokens.next() else {
            result
                .warnings
                .push(format!("line {line_no}: malformed known_hosts line"));
            continue;
        };
        // Any remaining tokens form a comment and are ignored.
        let _ = tokens.next();

        if host_field.starts_with('|') {
            // Hashed hostnames (|1|...) are omitted without error.
            continue;
        }
        if !valid_base64(public_key) {
            result.warnings.push(format!(
                "line {line_no}: invalid base64 public key; entry skipped"
            ));
            continue;
        }
        if key_type.is_empty() {
            result
                .warnings
                .push(format!("line {line_no}: missing key type; entry skipped"));
            continue;
        }

        for token in host_field.split(',') {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            if token.starts_with('|') {
                continue;
            }
            if token.starts_with('!') || token.contains('*') || token.contains('?') {
                result.warnings.push(format!(
                    "line {line_no}: wildcard/negated host pattern '{token}' skipped"
                ));
                continue;
            }
            match parse_known_host_token(token) {
                Some((host, port)) => result.hosts.push(ImportedKnownHost {
                    host,
                    port,
                    key_type: key_type.to_string(),
                    public_key: public_key.to_string(),
                }),
                None => result.warnings.push(format!(
                    "line {line_no}: invalid host specification '{token}' skipped"
                )),
            }
        }
    }
    result
}

/// Parse a single known_hosts host token (`host` or `[host]:port`).
pub(crate) fn parse_known_host_token(token: &str) -> Option<(String, u16)> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    if let Some(rest) = token.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        if host.is_empty() {
            return None;
        }
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            22
        } else {
            let port_str = after.strip_prefix(':')?;
            port_str.parse::<u16>().ok().filter(|p| *p != 0)?
        };
        return Some((host.to_string(), port));
    }
    Some((token.to_string(), 22))
}

fn looks_like_key_type(token: &str) -> bool {
    token.starts_with("ssh-")
        || token.starts_with("ecdsa-")
        || token.starts_with("sk-")
        || token.starts_with("rsa-sha2-")
}

/// Parse a WinSCP `HostKey` value, which is either a full known_hosts line
/// (`host keytype base64`) or just `keytype base64` (with the session host/port
/// used as defaults).
pub(crate) fn parse_host_key_value(
    value: &str,
    default_host: &str,
    default_port: u16,
) -> std::result::Result<ImportedKnownHost, String> {
    let line = value.trim();
    if line.is_empty() {
        return Err("empty HostKey value".to_string());
    }
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.is_empty() {
        return Err("empty HostKey value".to_string());
    }
    if tokens[0].starts_with('@') {
        return Err(format!("unsupported HostKey marker {}", tokens[0]));
    }
    if tokens.len() < 2 {
        return Err("HostKey is missing key data".to_string());
    }

    let (host, port, key_type, public_key) = if looks_like_key_type(tokens[0]) {
        (default_host.to_string(), default_port, tokens[0], tokens[1])
    } else {
        if tokens.len() < 3 {
            return Err("malformed HostKey line".to_string());
        }
        let host_field = tokens[0];
        if host_field.starts_with('|') {
            return Err("hashed HostKey entries are not supported".to_string());
        }
        let first_token = host_field.split(',').next().unwrap_or(host_field);
        if first_token.starts_with('!') || first_token.contains('*') || first_token.contains('?') {
            return Err("wildcard HostKey host pattern is not supported".to_string());
        }
        let (host, port) = parse_known_host_token(first_token)
            .ok_or_else(|| "invalid host in HostKey".to_string())?;
        (host, port, tokens[1], tokens[2])
    };

    if host.is_empty() {
        return Err("HostKey has no host".to_string());
    }
    if !valid_base64(public_key) {
        return Err("HostKey public key is not valid base64".to_string());
    }
    Ok(ImportedKnownHost {
        host,
        port,
        key_type: key_type.to_string(),
        public_key: public_key.to_string(),
    })
}
