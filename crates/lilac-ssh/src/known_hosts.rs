//! Lilac-owned OpenSSH-format `known_hosts` handling.
//!
//! Supports plain host names, comma-separated patterns, wildcards, `[host]:port`
//! for non-22 ports, and SHA1-hashed host names (`|1|salt|hash`). Hashed hosts
//! are verified but newly learned keys are written in plain format.

use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{HashAlg, PublicKey};
use sha1::Sha1;

use crate::error::SshError;
use crate::prompts::HostKeyStatus;
use crate::route::format_known_host;

type Result<T> = std::result::Result<T, SshError>;

/// Return the SHA256 fingerprint string (`SHA256:...`) for a public key.
pub fn fingerprint_public_key(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

#[derive(Clone, Debug)]
struct KnownHostEntry {
    marker: Option<String>,
    host_field: String,
    key_type: String,
    key_base64: String,
    comment: String,
    key: Option<PublicKey>,
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // entries store a parsed PublicKey
enum Line {
    Comment(String),
    Entry(KnownHostEntry),
    Opaque(String),
}

/// Lilac's own `known_hosts` store. Never writes `~/.ssh` unless the caller
/// explicitly passes that path.
#[derive(Clone, Debug, Default)]
pub struct KnownHosts {
    lines: Vec<Line>,
}

impl KnownHosts {
    /// Create an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Load from an OpenSSH `known_hosts` file. A missing file yields an empty
    /// store.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(e) => {
                return Err(SshError::KnownHosts(format!(
                    "failed to read {}: {e}",
                    path.display()
                )));
            }
        };
        Ok(Self::parse(&text))
    }

    /// Parse `known_hosts` contents.
    pub fn parse(text: &str) -> Self {
        let mut lines = Vec::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('#') {
                lines.push(Line::Comment(raw.to_string()));
                continue;
            }
            match parse_entry(trimmed) {
                Some(entry) => lines.push(Line::Entry(entry)),
                None => lines.push(Line::Opaque(raw.to_string())),
            }
        }
        Self { lines }
    }

    /// Save to `path` in OpenSSH `known_hosts` format, creating parent
    /// directories as needed.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                SshError::KnownHosts(format!(
                    "failed to create directory {}: {e}",
                    parent.display()
                ))
            })?;
        }
        let mut out = String::new();
        for line in &self.lines {
            match line {
                Line::Comment(text) | Line::Opaque(text) => {
                    out.push_str(text.trim_end());
                    out.push('\n');
                }
                Line::Entry(entry) => {
                    if let Some(marker) = &entry.marker {
                        out.push_str(marker);
                        out.push(' ');
                    }
                    out.push_str(&entry.host_field);
                    out.push(' ');
                    out.push_str(&entry.key_type);
                    out.push(' ');
                    out.push_str(&entry.key_base64);
                    if !entry.comment.is_empty() {
                        out.push(' ');
                        out.push_str(&entry.comment);
                    }
                    out.push('\n');
                }
            }
        }
        let tmp = path.with_extension("tmp");
        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(out.as_bytes())?;
            file.sync_all().ok();
            Ok(())
        })();
        if let Err(e) = write_result {
            return Err(SshError::KnownHosts(format!(
                "failed to write {}: {e}",
                tmp.display()
            )));
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            // Windows cannot rename over an existing file.
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path).map_err(|e2| {
                let _ = std::fs::remove_file(&tmp);
                SshError::KnownHosts(format!(
                    "failed to save {}: {e2} (initial rename error: {e})",
                    path.display()
                ))
            })?;
        }
        Ok(())
    }

    /// Verify a host key against the store.
    pub fn verify(&self, host: &str, port: u16, key: &PublicKey) -> HostKeyStatus {
        let host_port = format_known_host(host, port);
        let key_type = key.algorithm().as_str().to_string();
        let fingerprint = fingerprint_public_key(key);
        let mut expected: Option<String> = None;
        for line in &self.lines {
            let Line::Entry(entry) = line else {
                continue;
            };
            if entry.marker.is_some() {
                // @cert-authority / @revoked lines are preserved but not
                // treated as plain host-key records.
                continue;
            }
            if !host_matches(&host_port, &entry.host_field) {
                continue;
            }
            let Some(recorded) = &entry.key else {
                continue;
            };
            if recorded.algorithm().as_str() != key_type {
                continue;
            }
            if recorded.key_data() == key.key_data() {
                return HostKeyStatus::Match {
                    fingerprint: fingerprint_public_key(recorded),
                };
            }
            if expected.is_none() {
                expected = Some(fingerprint_public_key(recorded));
            }
        }
        match expected {
            Some(old) => HostKeyStatus::Mismatch {
                expected: old,
                actual: fingerprint,
            },
            None => HostKeyStatus::Unknown {
                fingerprint,
                key_type,
            },
        }
    }

    /// Learn (or replace) a host key. Replaces existing entries for the same
    /// host and key algorithm; does not touch entries for other key types.
    pub fn learn(&mut self, host: &str, port: u16, key: &PublicKey) -> Result<()> {
        let host_field = format_known_host(host, port);
        let key_type = key.algorithm().as_str().to_string();
        let openssh = key
            .to_openssh()
            .map_err(|e| SshError::KnownHosts(format!("failed to encode key: {e}")))?;
        let mut parts = openssh.split_whitespace();
        let _algo = parts.next();
        let key_base64 = parts
            .next()
            .ok_or_else(|| SshError::KnownHosts("encoded key has no base64 blob".into()))?
            .to_string();
        let comment = key.comment().as_str_lossy().to_string();
        // Avoid duplicates and replace conflicting keys of the same type.
        self.lines.retain(|line| match line {
            Line::Entry(entry) => {
                !(entry.marker.is_none()
                    && entry.host_field == host_field
                    && entry.key_type == key_type)
            }
            _ => true,
        });
        self.lines.push(Line::Entry(KnownHostEntry {
            marker: None,
            host_field,
            key_type,
            key_base64,
            comment,
            key: Some(key.clone()),
        }));
        Ok(())
    }

    /// Number of parsed host-key entries (excluding comments/opaque lines).
    pub fn len(&self) -> usize {
        self.lines
            .iter()
            .filter(|line| matches!(line, Line::Entry(_)))
            .count()
    }

    /// Whether the store has no host-key entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn parse_entry(line: &str) -> Option<KnownHostEntry> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    let (marker, rest) = if parts.first().is_some_and(|p| p.starts_with('@')) {
        (Some(parts[0].to_string()), &parts[1..])
    } else {
        (None, &parts[..])
    };
    if rest.len() < 3 {
        return None;
    }
    let host_field = rest[0].to_string();
    let key_type = rest[1].to_string();
    let key_base64 = rest[2].to_string();
    let comment = if rest.len() > 3 {
        rest[3..].join(" ")
    } else {
        String::new()
    };
    let key_text = format!("{key_type} {key_base64}");
    let key = PublicKey::from_openssh(&key_text).ok();
    // Preserve unknown key types as opaque lines rather than failing load.
    key.as_ref()?;
    Some(KnownHostEntry {
        marker,
        host_field,
        key_type,
        key_base64,
        comment,
        key,
    })
}

fn host_matches(host_port: &str, patterns: &str) -> bool {
    for raw in patterns.split(',') {
        let pattern = raw.trim();
        if pattern.is_empty() {
            continue;
        }
        if let Some(rest) = pattern.strip_prefix("|1|") {
            if hashed_host_matches(host_port, rest) {
                return true;
            }
            continue;
        }
        if wildcard_match(host_port, pattern) {
            return true;
        }
    }
    false
}

fn hashed_host_matches(host_port: &str, encoded: &str) -> bool {
    let mut parts = encoded.split('|');
    let (Some(salt_b64), Some(hash_b64)) = (parts.next(), parts.next()) else {
        return false;
    };
    let engine = base64::engine::general_purpose::STANDARD;
    let Ok(salt) = engine.decode(salt_b64) else {
        return false;
    };
    let Ok(expected) = engine.decode(hash_b64) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(&salt) else {
        return false;
    };
    mac.update(host_port.as_bytes());
    mac.verify_slice(&expected).is_ok()
}

/// OpenSSH-style glob matching (`*` and `?`), case-insensitive for host names.
fn wildcard_match(text: &str, pattern: &str) -> bool {
    let text: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    wildcard_inner(&text, &pattern)
}

fn wildcard_inner(text: &[char], pattern: &[char]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some(('*', rest)) => {
            for i in 0..=text.len() {
                if wildcard_inner(&text[i..], rest) {
                    return true;
                }
            }
            false
        }
        Some(('?', rest)) => !text.is_empty() && wildcard_inner(&text[1..], rest),
        Some((ch, rest)) => !text.is_empty() && text[0] == *ch && wildcard_inner(&text[1..], rest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::PrivateKey;

    fn test_key() -> PrivateKey {
        PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap()
    }

    #[test]
    fn verify_unknown_match_mismatch_and_ports() {
        let key = test_key();
        let other = test_key();
        let mut kh = KnownHosts::new();
        let pubkey = key.public_key().clone();
        assert!(matches!(
            kh.verify("example.com", 22, &pubkey),
            HostKeyStatus::Unknown { .. }
        ));
        kh.learn("example.com", 22, &pubkey).unwrap();
        assert!(matches!(
            kh.verify("example.com", 22, &pubkey),
            HostKeyStatus::Match { .. }
        ));
        // Same host different port is a different known_hosts entry.
        assert!(matches!(
            kh.verify("example.com", 2222, &pubkey),
            HostKeyStatus::Unknown { .. }
        ));
        kh.learn("example.com", 2222, &pubkey).unwrap();
        assert!(matches!(
            kh.verify("example.com", 2222, &pubkey),
            HostKeyStatus::Match { .. }
        ));
        // Case-insensitive host match.
        assert!(matches!(
            kh.verify("EXAMPLE.COM", 22, &pubkey),
            HostKeyStatus::Match { .. }
        ));
        let mismatch = kh.verify("example.com", 22, other.public_key());
        match mismatch {
            HostKeyStatus::Mismatch { expected, actual } => {
                assert!(expected.starts_with("SHA256:"));
                assert!(actual.starts_with("SHA256:"));
                assert_ne!(expected, actual);
            }
            _ => panic!("expected mismatch"),
        }
    }

    #[test]
    fn learn_replaces_conflicting_key_of_same_type() {
        let key1 = test_key();
        let key2 = test_key();
        let mut kh = KnownHosts::new();
        kh.learn("host", 22, key1.public_key()).unwrap();
        kh.learn("host", 22, key2.public_key()).unwrap();
        assert_eq!(kh.len(), 1);
        assert!(matches!(
            kh.verify("host", 22, key2.public_key()),
            HostKeyStatus::Match { .. }
        ));
        // Learning the same key twice does not duplicate.
        kh.learn("host", 22, key2.public_key()).unwrap();
        assert_eq!(kh.len(), 1);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("known_hosts");
        let key = test_key();
        let mut kh = KnownHosts::new();
        kh.learn("example.com", 22, key.public_key()).unwrap();
        kh.learn("other.example", 2200, key.public_key()).unwrap();
        kh.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("example.com ssh-ed25519 "));
        assert!(text.contains("[other.example]:2200 ssh-ed25519 "));
        let loaded = KnownHosts::load(&path).unwrap();
        assert!(matches!(
            loaded.verify("example.com", 22, key.public_key()),
            HostKeyStatus::Match { .. }
        ));
        assert!(matches!(
            loaded.verify("other.example", 2200, key.public_key()),
            HostKeyStatus::Match { .. }
        ));
        // Missing file = empty.
        let missing = KnownHosts::load(&dir.path().join("absent")).unwrap();
        assert!(missing.is_empty());
    }

    #[test]
    fn parses_open_ssh_comments_multiple_hosts_and_wildcards() {
        let key = test_key();
        let pubkey = key.public_key();
        let openssh = pubkey.to_openssh().unwrap();
        let text = format!(
            "# comment line\n\
             host1,host2 {openssh}\n\
             *.example.org {openssh}\n\
             [port.example]:2022 {openssh}\n\
             @revoked revoked.example {openssh}\n"
        );
        let kh = KnownHosts::parse(&text);
        assert!(matches!(
            kh.verify("host2", 22, pubkey),
            HostKeyStatus::Match { .. }
        ));
        assert!(matches!(
            kh.verify("foo.example.org", 22, pubkey),
            HostKeyStatus::Match { .. }
        ));
        assert!(matches!(
            kh.verify("foo.example.org", 2222, pubkey),
            HostKeyStatus::Unknown { .. }
        ));
        assert!(matches!(
            kh.verify("port.example", 2022, pubkey),
            HostKeyStatus::Match { .. }
        ));
        assert!(matches!(
            kh.verify("revoked.example", 22, pubkey),
            HostKeyStatus::Unknown { .. }
        ));
    }

    #[test]
    fn hashed_host_support() {
        let key = test_key();
        let pubkey = key.public_key();
        // Compute a hashed entry for "hashed.example" (port 22).
        let salt = b"0123456789abcdef0123";
        let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
        mac.update(b"hashed.example");
        let hash = mac.finalize().into_bytes();
        let engine = base64::engine::general_purpose::STANDARD;
        let openssh = pubkey.to_openssh().unwrap();
        let line = format!(
            "|1|{}|{} {openssh}\n",
            engine.encode(salt),
            engine.encode(hash)
        );
        let kh = KnownHosts::parse(&line);
        assert!(!kh.is_empty());
        assert!(matches!(
            kh.verify("hashed.example", 22, pubkey),
            HostKeyStatus::Match { .. }
        ));
        assert!(matches!(
            kh.verify("hashed.example", 2222, pubkey),
            HostKeyStatus::Unknown { .. }
        ));
    }

    #[test]
    fn opaque_lines_preserved() {
        let text = "not-a-valid-line\n# keep me\n";
        let kh = KnownHosts::parse(text);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        kh.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("not-a-valid-line"));
        assert!(saved.contains("# keep me"));
    }
}
