//! WinSCP INI importer (`[Sessions\...]` / `[Configuration\Sessions\...]`).

use std::path::PathBuf;

use crate::error::Result;
use crate::known_hosts::parse_host_key_value;
use crate::types::{ImportSource, ImportedHost, ImportedProtocol, ImportedProxy, ProxyKind};
use crate::util::{RawFields, split_user_host, strip_bom, unescape_ini_value};

/// Parse a WinSCP configuration INI file and return importable sessions.
///
/// Supported sections: `[Sessions\<name>]`, `[Sessions/<name>]`,
/// `[Configuration\Sessions\<name>]` (and `/` separators). Nested section
/// paths become `group_path` + `name`.
///
/// Supported protocols: SFTP (values 1 and 2) and SCP (value 0, imported as
/// SSH with a warning). FTP/WebDAV/S3 and unknown protocols are skipped.
/// Saved passwords are never read or decrypted; a warning is attached instead.
pub fn parse_winscp_ini(text: &str) -> Result<Vec<ImportedHost>> {
    let text = strip_bom(text);
    let mut sessions: Vec<(String, Vec<String>, RawFields)> = Vec::new();
    let mut current: Option<usize> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current = None;
            if let Some((group_path, name)) = parse_winscp_section(header) {
                sessions.push((name, group_path, RawFields::new()));
                current = Some(sessions.len() - 1);
            }
            continue;
        }
        let Some(idx) = current else {
            continue;
        };
        let Some((key, value)) = raw_line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = unescape_ini_value(value.trim());
        sessions[idx].2.insert_str(key, value);
    }

    let mut hosts = Vec::new();
    for (name, group_path, fields) in sessions {
        if let Some(host) = map_winscp_fields(name, group_path, &fields) {
            hosts.push(host);
        }
    }
    Ok(hosts)
}

/// Return `(group_path, name)` for a session section header, or `None` if it is
/// not a WinSCP session section.
fn parse_winscp_section(header: &str) -> Option<(Vec<String>, String)> {
    let segments: Vec<&str> = header
        .trim()
        .split(['\\', '/'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return None;
    }
    let rest = if segments[0].eq_ignore_ascii_case("sessions") {
        &segments[1..]
    } else if segments.len() >= 2
        && segments[0].eq_ignore_ascii_case("configuration")
        && segments[1].eq_ignore_ascii_case("sessions")
    {
        &segments[2..]
    } else {
        return None;
    };
    if rest.is_empty() {
        return None;
    }
    let name = rest[rest.len() - 1].to_string();
    if name.is_empty() {
        return None;
    }
    let group_path = rest[..rest.len() - 1]
        .iter()
        .map(|s| s.to_string())
        .collect();
    Some((group_path, name))
}

/// Map raw WinSCP fields to an [`ImportedHost`].
pub(crate) fn map_winscp_fields(
    name: String,
    group_path: Vec<String>,
    fields: &RawFields,
) -> Option<ImportedHost> {
    let host_raw = fields.nonempty_str("hostname")?;
    let (host_user, address) = split_user_host(host_raw);
    if address.is_empty() {
        return None;
    }

    let mut warnings: Vec<String> = Vec::new();

    // FSProtocol: 0 = SCP only, 1 = SFTP (+SCP fallback), 2 = SFTP only,
    // 5/6/7 = FTP / WebDAV / S3 (not supported). Missing defaults to SFTP.
    if let Some(fs) = fields.u32_field("fsprotocol") {
        match fs {
            0 => warnings
                .push("SCP-only WinSCP session was imported as an SSH/SFTP host".to_string()),
            1 | 2 => {}
            _ => return None,
        }
    } else if let Some(fs) = fields.nonempty_str("fsprotocol") {
        let fs_lower = fs.to_ascii_lowercase();
        match fs_lower.as_str() {
            "sftp" | "sftp+scp" | "sftp-only" => {}
            "scp" => warnings
                .push("SCP-only WinSCP session was imported as an SSH/SFTP host".to_string()),
            _ => return None,
        }
    }

    let username = host_user.or_else(|| fields.nonempty_str("username").map(str::to_string));
    let name = if name.trim().is_empty() {
        address.clone()
    } else {
        name.trim().to_string()
    };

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
    let proxy = map_winscp_proxy(fields, &mut warnings);
    let jump_host = fields
        .nonempty_str("tunnel")
        .map(str::to_string)
        .filter(|t| !t.eq_ignore_ascii_case("none"));

    let host_key = match fields.nonempty_str("hostkey") {
        Some(value) => match parse_host_key_value(value, &address, port) {
            Ok(key) => Some(key),
            Err(msg) => {
                warnings.push(format!("HostKey was not imported: {msg}"));
                None
            }
        },
        None => None,
    };

    if fields.contains("password") || fields.contains("passwordencrypted") {
        warnings.push(
            "Saved password was not imported (WinSCP passwords are never decrypted); you will be prompted to enter it"
                .to_string(),
        );
    }
    if fields
        .str_field("proxypassword")
        .is_some_and(|v| !v.is_empty())
    {
        warnings.push("Saved proxy password was not imported".to_string());
    }

    Some(ImportedHost {
        name,
        protocol: ImportedProtocol::Ssh,
        address,
        port,
        username,
        group_path,
        key_path,
        proxy,
        jump_host,
        source: ImportSource::WinScp,
        warnings,
        host_key,
    })
}

fn map_winscp_proxy(fields: &RawFields, warnings: &mut Vec<String>) -> Option<ImportedProxy> {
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
        other => {
            warnings.push(format!(
                "Proxy method {other} is not supported; proxy settings were skipped"
            ));
            None
        }
    }
}
