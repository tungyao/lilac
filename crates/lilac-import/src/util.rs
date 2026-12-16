//! Internal parsing helpers shared by importers.

use std::collections::BTreeMap;

use crate::error::{ImportError, Result};

/// A raw field value parsed from a registry export, INI file, session file, or registry key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RawValue {
    Str(String),
    Dword(u32),
}

/// Case-insensitive field map used as a common intermediate representation.
#[derive(Debug, Clone, Default)]
pub(crate) struct RawFields {
    values: BTreeMap<String, RawValue>,
}

impl RawFields {
    /// Create an empty field map.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Insert a string value under `key` (key matching is ASCII case-insensitive).
    pub(crate) fn insert_str(&mut self, key: &str, value: impl Into<String>) {
        self.values
            .insert(key.to_ascii_lowercase(), RawValue::Str(value.into()));
    }

    /// Insert a DWORD value under `key`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn insert_dword(&mut self, key: &str, value: u32) {
        self.values
            .insert(key.to_ascii_lowercase(), RawValue::Dword(value));
    }

    /// Insert a raw value under `key`.
    pub(crate) fn insert_raw(&mut self, key: &str, value: RawValue) {
        self.values.insert(key.to_ascii_lowercase(), value);
    }

    /// Look up a string value.
    pub(crate) fn str_field(&self, key: &str) -> Option<&str> {
        match self.values.get(&key.to_ascii_lowercase()) {
            Some(RawValue::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Look up a string value, trimming outer whitespace and treating empty as absent.
    pub(crate) fn nonempty_str(&self, key: &str) -> Option<&str> {
        self.str_field(key).map(str::trim).filter(|s| !s.is_empty())
    }

    /// Look up a numeric field: either a DWORD or a decimal string (session files / INI).
    pub(crate) fn u32_field(&self, key: &str) -> Option<u32> {
        match self.values.get(&key.to_ascii_lowercase()) {
            Some(RawValue::Dword(v)) => Some(*v),
            Some(RawValue::Str(s)) => s.trim().parse::<u32>().ok(),
            None => None,
        }
    }

    /// Whether a field with this name is present (regardless of value).
    pub(crate) fn contains(&self, key: &str) -> bool {
        self.values.contains_key(&key.to_ascii_lowercase())
    }
}

/// Decode text from bytes supporting UTF-8 (with/without BOM), UTF-16LE/BE with BOM,
/// and BOM-less UTF-16LE heuristic.
pub(crate) fn decode_text_bytes(bytes: &[u8]) -> Result<String> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8(rest.to_vec())
            .map_err(|e| ImportError::Parse(format!("invalid UTF-8 text: {e}")));
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_string());
    }
    // BOM-less UTF-16LE heuristic: many NUL bytes at odd offsets.
    if looks_like_utf16le(bytes) {
        return decode_utf16(bytes, true);
    }
    Err(ImportError::Parse(
        "input is not valid UTF-8 or UTF-16 text".to_string(),
    ))
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<String> {
    if !bytes.len().is_multiple_of(2) {
        return Err(ImportError::Parse(
            "UTF-16 input has an odd number of bytes".to_string(),
        ));
    }
    let (pairs, remainder) = bytes.as_chunks::<2>();
    debug_assert!(remainder.is_empty());
    let units = pairs.iter().map(|pair| {
        if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        }
    });
    let mut out = String::new();
    for ch in char::decode_utf16(units) {
        match ch {
            Ok(c) => out.push(c),
            Err(_) => {
                return Err(ImportError::Parse(
                    "UTF-16 input contains invalid surrogate pairs".to_string(),
                ));
            }
        }
    }
    Ok(out)
}

fn looks_like_utf16le(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) {
        return false;
    }
    let odd_nuls = bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    let even_nuls = bytes.iter().step_by(2).filter(|&&b| b == 0).count();
    let pairs = bytes.len() / 2;
    // ASCII-heavy UTF-16LE text has NUL in the high byte of most code units.
    odd_nuls * 4 >= pairs * 3 && even_nuls * 4 < pairs
}

/// Strip a leading UTF-8 BOM character if present (text-level input).
pub(crate) fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

/// Unescape a `.reg` quoted string body (handles `\\`, `\"`, and simple escapes).
pub(crate) fn unescape_reg_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => {
                // Unknown escapes in .reg files are kept verbatim (usually Windows paths).
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Minimal unescape for INI / PuTTY session values.
///
/// If the value uses doubled backslashes (escaped form), decode known escapes.
/// If it uses single backslashes (typical hand-written Windows paths), leave
/// them alone except for `\"`, so `C:\temp\new` is not corrupted into tabs/newlines.
pub(crate) fn unescape_ini_value(s: &str) -> String {
    let escaped_form = s.contains("\\\\");
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('\\') => {
                chars.next();
                if escaped_form {
                    out.push('\\');
                } else {
                    out.push('\\');
                    out.push('\\');
                }
            }
            Some('"') => {
                chars.next();
                out.push('"');
            }
            Some('n') if escaped_form => {
                chars.next();
                out.push('\n');
            }
            Some('r') if escaped_form => {
                chars.next();
                out.push('\r');
            }
            Some('t') if escaped_form => {
                chars.next();
                out.push('\t');
            }
            _ => out.push('\\'),
        }
    }
    out
}

/// Percent-decode a PuTTY registry session name (e.g. `My%20Server` -> `My Server`).
pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_nibble(bytes[i + 1]);
            let lo = hex_nibble(bytes[i + 2]);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Split a `user@host` string into `(Some(user), host)`. If there is no `@`,
/// returns `(None, input)`.
pub(crate) fn split_user_host(input: &str) -> (Option<String>, String) {
    let trimmed = input.trim();
    if let Some((user, host)) = trimmed.rsplit_once('@') {
        let user = user.trim();
        let host = host.trim();
        if !user.is_empty() && !host.is_empty() {
            return (Some(user.to_string()), strip_host_brackets(host));
        }
    }
    (None, strip_host_brackets(trimmed))
}

/// Strip surrounding `[...]` from a bracketed host literal (IPv6).
pub(crate) fn strip_host_brackets(host: &str) -> String {
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        inner.to_string()
    } else {
        host.to_string()
    }
}

/// Parse a base64 string strictly (accepting padded or unpadded standard base64).
pub(crate) fn valid_base64(input: &str) -> bool {
    use base64::Engine;
    if input.is_empty() {
        return false;
    }
    let engine = base64::engine::general_purpose::STANDARD;
    match engine.decode(input) {
        Ok(bytes) => !bytes.is_empty(),
        Err(_) => match base64::engine::general_purpose::STANDARD_NO_PAD.decode(input) {
            Ok(bytes) => !bytes.is_empty(),
            Err(_) => false,
        },
    }
}

/// Expand a leading `~/` (or `~\` on Windows-style configs) to the user's home directory.
pub(crate) fn expand_tilde_path(input: &str) -> std::path::PathBuf {
    let trimmed = input.trim();
    if trimmed == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
        return std::path::PathBuf::from(trimmed);
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    std::path::PathBuf::from(trimmed)
}

/// Remove an unquoted trailing `#` comment from an OpenSSH config line.
pub(crate) fn strip_ssh_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut chars = line.char_indices();
    while let Some((idx, c)) = chars.next() {
        match c {
            '\\' if in_quotes => {
                // Skip escaped character inside quotes.
                chars.next();
            }
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Split an OpenSSH config line into a keyword and the remainder of the line.
pub(crate) fn split_ssh_keyword(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    if line.is_empty() {
        return None;
    }
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let keyword = &line[..end];
    let mut rest = &line[end..];
    rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
    Some((keyword, rest.trim_end()))
}

/// Split an OpenSSH config value into whitespace-separated tokens, honoring
/// simple double-quoted strings.
pub(crate) fn split_ssh_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();
    let mut has_token = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    match next {
                        '"' => current.push('"'),
                        '\\' => current.push('\\'),
                        other => {
                            current.push('\\');
                            current.push(other);
                        }
                    }
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token && !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                } else if has_token {
                    tokens.push(String::new());
                }
                has_token = false;
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

/// Extract the first OpenSSH config value token (unquoted).
pub(crate) fn first_ssh_value(rest: &str) -> Option<String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(after) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => {
                    if let Some(next) = chars.next() {
                        match next {
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            other => {
                                out.push('\\');
                                out.push(other);
                            }
                        }
                    }
                }
                other => out.push(other),
            }
        }
        // Unterminated quote: return what we have.
        return Some(out);
    }
    trimmed.split_whitespace().next().map(str::to_string)
}

/// Split a `jump_host` style string `user@host:port` / `host:port` / `host`.
///
/// Only used if callers need to parse a tunnel target; kept here for tests and future use.
#[allow(dead_code)]
pub(crate) fn parse_tunnel_target(input: &str) -> Option<(Option<String>, String, Option<u16>)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (user, hostport) = split_user_host(trimmed);
    if hostport.starts_with('[')
        && let Some(end) = hostport.find(']')
    {
        let host = hostport[1..end].to_string();
        let rest = &hostport[end + 1..];
        let port = rest
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p != 0);
        return Some((user, host, port));
    }
    // Unbracketed host:port when there is a single colon and a numeric suffix.
    if let Some((host, port_str)) = hostport.rsplit_once(':')
        && !host.contains(':')
        && !host.is_empty()
        && let Ok(port) = port_str.parse::<u16>()
        && port != 0
    {
        return Some((user, host.to_string(), Some(port)));
    }
    Some((user, hostport, None))
}
