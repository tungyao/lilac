//! Private key importer: OpenSSH/PEM and PuTTY PPK (v2/v3).

use russh::keys::ssh_key::LineEnding;
use russh::keys::{Error as RusshKeyError, PrivateKey, decode_secret_key};

use crate::error::{ImportError, Result};
use crate::types::ImportedKey;
use crate::util::strip_bom;

/// Import a private key from OpenSSH/PEM or PuTTY PPK (v2/v3) text.
///
/// - If the key is encrypted and `passphrase` is `None`, returns
///   [`ImportError::PassphraseRequired`].
/// - If the key is encrypted and `passphrase` is wrong, returns
///   [`ImportError::InvalidPassphrase`].
/// - On success, returns the key normalized to unencrypted OpenSSH format
///   inside a `Zeroizing<String>`, together with its public key, algorithm,
///   comment, and whether the input was passphrase-protected.
///
/// Secret material is never logged or included in error messages.
pub fn import_private_key(text: &str, passphrase: Option<&str>) -> Result<ImportedKey> {
    let trimmed = strip_bom(text).trim();
    if trimmed.is_empty() {
        return Err(ImportError::InvalidKey("empty key input".to_string()));
    }

    let is_ppk = trimmed.starts_with("PuTTY-User-Key-File");
    let is_pem = trimmed.contains("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----");
    if !is_ppk && !is_pem {
        return Err(ImportError::UnsupportedKeyFormat(
            "expected an OpenSSH/PEM private key or PuTTY PPK file".to_string(),
        ));
    }

    let was_protected = if is_ppk {
        ppk_is_encrypted(trimmed)
    } else {
        pem_is_encrypted(trimmed)?
    };

    if was_protected && passphrase.is_none() {
        return Err(ImportError::PassphraseRequired);
    }

    let pass = if was_protected { passphrase } else { None };
    // `decode_secret_key` dispatches to `PrivateKey::from_ppk` for PPK files and
    // to OpenSSH/PEM decoders otherwise.
    let key = decode_secret_key(trimmed, pass);

    match key {
        Ok(key) => finish_key(key, was_protected),
        Err(err) => Err(map_decode_error(err, was_protected)),
    }
}

fn finish_key(key: PrivateKey, was_protected: bool) -> Result<ImportedKey> {
    let openssh_private_key = key
        .to_openssh(LineEnding::LF)
        .map_err(|e| ImportError::InvalidKey(format!("failed to encode OpenSSH key: {e}")))?;
    let algorithm = key.algorithm().as_str().to_string();
    let comment_str = key.comment().as_str_lossy().trim().to_string();
    let comment = if comment_str.is_empty() {
        None
    } else {
        Some(comment_str)
    };
    let public_key = key.public_key().to_openssh().ok();
    let name = comment.clone().unwrap_or_else(|| algorithm.clone());
    Ok(ImportedKey {
        name,
        openssh_private_key,
        public_key,
        algorithm,
        comment,
        was_passphrase_protected: was_protected,
    })
}

fn ppk_is_encrypted(text: &str) -> bool {
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(':')
            && key.trim().eq_ignore_ascii_case("Encryption")
        {
            let value = value.trim();
            return !(value.is_empty() || value.eq_ignore_ascii_case("none"));
        }
    }
    false
}

fn pem_is_encrypted(text: &str) -> Result<bool> {
    if text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----") {
        return Ok(true);
    }
    if text.contains("-----BEGIN OPENSSH PRIVATE KEY-----")
        && let Ok(key) = PrivateKey::from_openssh(text)
    {
        return Ok(key.is_encrypted());
    }
    Ok(text.contains("Proc-Type: 4,ENCRYPTED") || text.contains("DEK-Info:"))
}

fn map_decode_error(err: RusshKeyError, was_protected: bool) -> ImportError {
    if let RusshKeyError::KeyIsEncrypted = err {
        return ImportError::PassphraseRequired;
    }
    if was_protected {
        let debug = format!("{err:?}");
        let looks_like_format_error = debug.contains("Unsupported")
            || debug.contains("Header")
            || debug.contains("Syntax")
            || debug.contains("CouldNotReadKey")
            || debug.contains("UnknownAlgorithm");
        if looks_like_format_error {
            return ImportError::InvalidKey(format!("{err}"));
        }
        return ImportError::InvalidPassphrase;
    }
    ImportError::InvalidKey(format!("{err}"))
}
