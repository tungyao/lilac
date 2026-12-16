//! Windows-only importers: PuTTY/WinSCP registry sessions and AppData INI discovery.

use std::path::PathBuf;

use windows_registry::{CURRENT_USER, Key, Type};

use crate::error::{ImportError, Result};
use crate::putty::map_putty_fields;
use crate::types::ImportedHost;
use crate::util::{RawFields, decode_text_bytes, percent_decode};
use crate::winscp::map_winscp_fields;

fn reg_err(e: impl std::fmt::Display) -> ImportError {
    ImportError::Registry(e.to_string())
}

fn read_fields(key: &Key) -> Result<RawFields> {
    let mut fields = RawFields::new();
    let values = key.values().map_err(reg_err)?;
    for (name, value) in values {
        let ty = value.ty();
        match ty {
            Type::String | Type::ExpandString => {
                if let Ok(s) = String::try_from(value) {
                    fields.insert_str(&name, s);
                }
            }
            Type::U32 => {
                if let Ok(v) = u32::try_from(value) {
                    fields.insert_dword(&name, v);
                }
            }
            _ => {}
        }
    }
    Ok(fields)
}

/// Read PuTTY sessions from `HKCU\Software\SimonTatham\PuTTY\Sessions`.
///
/// Returns an empty list if PuTTY has no sessions or the key does not exist.
/// Percent-encoded session names are decoded; `Default Settings` is skipped.
pub fn read_putty_sessions_from_registry() -> Result<Vec<ImportedHost>> {
    let root = match CURRENT_USER.open("Software\\SimonTatham\\PuTTY\\Sessions") {
        Ok(key) => key,
        Err(_) => return Ok(Vec::new()),
    };
    let mut names: Vec<String> = root.keys().map_err(reg_err)?.collect();
    names.sort();

    let mut hosts = Vec::new();
    for raw_name in names {
        let decoded = percent_decode(&raw_name);
        if decoded.eq_ignore_ascii_case("Default Settings") {
            continue;
        }
        let Ok(subkey) = root.open(&raw_name) else {
            continue;
        };
        let Ok(fields) = read_fields(&subkey) else {
            continue;
        };
        if let Some(host) = map_putty_fields(decoded, &fields) {
            hosts.push(host);
        }
    }
    Ok(hosts)
}

/// Read `WinSCP.ini` from `%APPDATA%` (or the platform config directory).
///
/// Looks for `WinSCP.ini` in `%APPDATA%`, `%APPDATA%\WinSCP\WinSCP.ini`, and
/// the directory returned by `dirs::config_dir()`. Returns `Ok(None)` if no
/// file is found.
pub fn read_winscp_ini_from_appdata() -> Result<Option<String>> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let base = PathBuf::from(appdata);
        candidates.push(base.join("WinSCP.ini"));
        candidates.push(base.join("WinSCP").join("WinSCP.ini"));
    }
    if let Some(cfg) = dirs::config_dir() {
        let candidate = cfg.join("WinSCP.ini");
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }

    for path in candidates {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = decode_text_bytes(&bytes)?;
                return Ok(Some(text));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(None)
}

/// Best-effort read of WinSCP sessions from
/// `HKCU\Software\Martin Prikryl\WinSCP 2\Sessions`.
///
/// Returns an empty list if the key is missing or unreadable. Saved passwords
/// are never read/decrypted; they produce the same warnings as the INI importer.
pub fn read_winscp_sessions_from_registry() -> Result<Vec<ImportedHost>> {
    let root = match CURRENT_USER.open("Software\\Martin Prikryl\\WinSCP 2\\Sessions") {
        Ok(key) => key,
        Err(_) => return Ok(Vec::new()),
    };
    let mut names: Vec<String> = root.keys().map_err(reg_err)?.collect();
    names.sort();

    let mut hosts = Vec::new();
    for name in names {
        let Ok(subkey) = root.open(&name) else {
            continue;
        };
        let Ok(fields) = read_fields(&subkey) else {
            continue;
        };
        if let Some(host) = map_winscp_fields(name, Vec::new(), &fields) {
            hosts.push(host);
        }
    }
    Ok(hosts)
}
