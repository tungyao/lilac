//! PuTTY importers: `.reg` exports, `~/.putty/sessions` files, and shared mapping.

use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::types::{ImportSource, ImportedHost, ImportedProtocol, ImportedProxy, ProxyKind};
use crate::util::{
    RawFields, RawValue, decode_text_bytes, percent_decode, strip_bom, unescape_ini_value,
    unescape_reg_string,
};

/// Parse a PuTTY `.reg` export (text form; UTF-8 or already-decoded UTF-16 text).
///
/// Sections under `HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\<name>`
/// are mapped to [`ImportedHost`] values. `Default Settings` and non-SSH/Telnet
/// sessions are skipped. Percent-encoded session names are decoded.
pub fn parse_putty_reg(reg_text: &str) -> Result<Vec<ImportedHost>> {
    let text = strip_bom(reg_text);
    let mut sessions: Vec<(String, RawFields)> = Vec::new();
    let mut current: Option<usize> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current = None;
            if section.starts_with('-') {
                continue;
            }
            if let Some(raw_name) = putty_section_session_name(section) {
                let decoded = percent_decode(&raw_name);
                if decoded.eq_ignore_ascii_case("Default Settings") {
                    continue;
                }
                sessions.push((decoded, RawFields::new()));
                current = Some(sessions.len() - 1);
            }
            continue;
        }
        if let Some(idx) = current
            && let Some((key, value)) = parse_reg_value_line(line)
        {
            sessions[idx].1.insert_raw(&key, value);
        }
    }

    let mut hosts = Vec::new();
    for (name, fields) in sessions {
        if let Some(host) = map_putty_fields(name, &fields) {
            hosts.push(host);
        }
    }
    Ok(hosts)
}

/// Parse a PuTTY `.reg` export from raw bytes.
///
/// Supports UTF-16LE with BOM (`FF FE`), UTF-16BE with BOM (`FE FF`),
/// UTF-8 with or without BOM, and BOM-less UTF-16LE text.
pub fn parse_putty_reg_bytes(bytes: &[u8]) -> Result<Vec<ImportedHost>> {
    let text = decode_text_bytes(bytes)?;
    parse_putty_reg(&text)
}

/// Read and parse a PuTTY `.reg` export file from disk (UTF-16LE or UTF-8).
pub fn parse_putty_reg_file(path: impl AsRef<Path>) -> Result<Vec<ImportedHost>> {
    let bytes = std::fs::read(path)?;
    parse_putty_reg_bytes(&bytes)
}

/// Parse a PuTTY session file (`~/.putty/sessions/<name>`).
///
/// Returns `Ok(None)` when the session is `Default Settings`, lacks a host name,
/// or uses a protocol other than SSH/Telnet.
pub fn parse_putty_session_file(text: &str, name: &str) -> Result<Option<ImportedHost>> {
    let text = strip_bom(text);
    let mut fields = RawFields::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = unescape_ini_value(value.trim());
        fields.insert_str(key, value);
    }
    let name = name.trim();
    if name.eq_ignore_ascii_case("Default Settings") {
        return Ok(None);
    }
    Ok(map_putty_fields(name.to_string(), &fields))
}

/// Scan a PuTTY sessions directory (normally `~/.putty/sessions`) and import every
/// session file found there.
///
/// Missing directories yield an empty list. Unreadable or malformed individual
/// files are skipped.
pub fn import_putty_from_dir(dir: impl AsRef<Path>) -> Result<Vec<ImportedHost>> {
    let dir = dir.as_ref();
    let read_dir = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };

    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        match entry.file_type() {
            Ok(ft) if ft.is_file() => entries.push(path),
            _ => continue,
        }
    }
    entries.sort();

    let mut hosts = Vec::new();
    for path in entries {
        let Some(file_name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let text = match decode_text_bytes(&bytes) {
            Ok(t) => t,
            Err(_) => continue,
        };
        if let Ok(Some(host)) = parse_putty_session_file(&text, &file_name) {
            hosts.push(host);
        }
    }
    Ok(hosts)
}

/// Extract the session name from a PuTTY registry section path.
fn putty_section_session_name(section: &str) -> Option<String> {
    let lower = section.to_ascii_lowercase();
    let marker = "\\software\\simontatham\\putty\\sessions\\";
    let idx = lower.find(marker)?;
    let remainder = &section[idx + marker.len()..];
    if remainder.is_empty() {
        None
    } else {
        Some(remainder.to_string())
    }
}

/// Parse a quoted string at the start of `input`, returning the raw (still escaped)
/// contents and the remainder of the input after the closing quote.
fn parse_quoted_prefix(input: &str) -> Option<(String, &str)> {
    if !input.starts_with('"') {
        return None;
    }
    let start = 1;
    let mut escaped = false;
    for (rel_idx, c) in input[start..].char_indices() {
        let idx = start + rel_idx;
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' => return Some((input[start..idx].to_string(), &input[idx + 1..])),
            _ => {}
        }
    }
    None
}

/// Parse a single `.reg` value assignment line such as `"HostName"="example.com"`.
fn parse_reg_value_line(line: &str) -> Option<(String, RawValue)> {
    let trimmed = line.trim();
    if !trimmed.starts_with('"') {
        return None;
    }
    let (raw_name, rest) = parse_quoted_prefix(trimmed)?;
    let rest = rest.trim_start().strip_prefix('=')?;
    let rest = rest.trim();
    if rest == "-" {
        return None;
    }
    let name = unescape_reg_string(&raw_name);
    if rest.starts_with('"') {
        let (raw_value, _tail) = parse_quoted_prefix(rest)?;
        return Some((name, RawValue::Str(unescape_reg_string(&raw_value))));
    }
    if let Some(hex) = rest
        .strip_prefix("dword:")
        .or_else(|| rest.strip_prefix("DWORD:"))
    {
        let hex = hex.trim();
        // Registry dwords are 8 hex digits; be permissive with shorter/longer values.
        if let Ok(parsed) = u32::from_str_radix(hex, 16) {
            return Some((name, RawValue::Dword(parsed)));
        }
    }
    // Binary/multi-string/expand-string/other value types are ignored.
    None
}

/// Map raw PuTTY fields to an [`ImportedHost`]. Returns `None` for unsupported
/// protocols or sessions without a host name.
pub(crate) fn map_putty_fields(name: String, fields: &RawFields) -> Option<ImportedHost> {
    let protocol_raw = fields
        .nonempty_str("protocol")
        .unwrap_or("ssh")
        .trim()
        .to_ascii_lowercase();
    let protocol = match protocol_raw.as_str() {
        "" | "ssh" => ImportedProtocol::Ssh,
        "telnet" => ImportedProtocol::Telnet,
        _ => return None,
    };

    let host_raw = fields.nonempty_str("hostname")?;
    let (host_user, address) = crate::util::split_user_host(host_raw);
    if address.is_empty() {
        return None;
    }
    let explicit_user = fields.nonempty_str("username").map(str::to_string);
    let username = host_user.or(explicit_user);
    let name = if name.trim().is_empty() {
        address.clone()
    } else {
        name.trim().to_string()
    };

    let mut warnings: Vec<String> = Vec::new();
    let port = match fields.u32_field("portnumber") {
        Some(raw) => match u16::try_from(raw).ok().filter(|p| *p != 0) {
            Some(port) => port,
            None => {
                warnings.push(format!("Invalid PortNumber {raw}; defaulted to port 22"));
                22
            }
        },
        None => 22,
    };

    let key_path = fields.nonempty_str("publickeyfile").map(PathBuf::from);

    let proxy = map_putty_proxy(fields, &mut warnings);

    if fields.nonempty_str("proxytelnetcommand").is_some() {
        let method = fields.u32_field("proxymethod").unwrap_or(0);
        if !matches!(method, 2 | 3) {
            warnings.push(
                "Custom proxy command (ProxyTelnetCommand) is not supported and was not imported"
                    .to_string(),
            );
        }
    }
    if fields.nonempty_str("portforwardings").is_some() {
        warnings.push("Port forwardings (PortForwardings) are not imported".to_string());
    }
    if fields
        .str_field("proxypassword")
        .is_some_and(|v| !v.is_empty())
    {
        warnings.push("Saved proxy password was not imported".to_string());
    }
    if fields.str_field("password").is_some_and(|v| !v.is_empty()) {
        warnings.push("Saved password was not imported".to_string());
    }

    Some(ImportedHost {
        name,
        protocol,
        address,
        port,
        username,
        group_path: Vec::new(),
        key_path,
        proxy,
        jump_host: None,
        source: ImportSource::Putty,
        warnings,
        host_key: None,
    })
}

fn map_putty_proxy(fields: &RawFields, warnings: &mut Vec<String>) -> Option<ImportedProxy> {
    let method = fields.u32_field("proxymethod")?;
    match method {
        0 => None,
        1 => {
            warnings.push(
                "SOCKS4 proxy (ProxyMethod=1) is not supported; configure the proxy manually"
                    .to_string(),
            );
            None
        }
        2 | 3 => {
            let kind = if method == 2 {
                ProxyKind::Socks5
            } else {
                ProxyKind::Http
            };
            let Some(host) = fields.nonempty_str("proxyhost") else {
                warnings.push(
                    "Proxy is enabled but ProxyHost is empty; proxy settings were skipped"
                        .to_string(),
                );
                return None;
            };
            let default_port = if kind == ProxyKind::Socks5 { 1080 } else { 80 };
            let port = match fields.u32_field("proxyport") {
                Some(raw) => u16::try_from(raw)
                    .ok()
                    .filter(|p| *p != 0)
                    .unwrap_or_else(|| {
                        warnings.push(format!(
                            "Invalid ProxyPort {raw}; defaulted to {default_port}"
                        ));
                        default_port
                    }),
                None => default_port,
            };
            let username = fields.nonempty_str("proxyusername").map(str::to_string);
            Some(ImportedProxy {
                kind,
                host: host.to_string(),
                port,
                username,
            })
        }
        4 => {
            warnings.push(
                "Telnet proxy (ProxyMethod=4) is not supported; configure the route manually"
                    .to_string(),
            );
            None
        }
        5 => {
            warnings.push(
                "Local proxy command (ProxyMethod=5) is not supported; configure the route manually"
                    .to_string(),
            );
            None
        }
        other => {
            warnings.push(format!(
                "Unknown proxy method {other} is not supported; proxy settings were skipped"
            ));
            None
        }
    }
}
