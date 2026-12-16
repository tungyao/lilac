//! Envelope and per-field cryptography.
//!
//! * DEK: 32 random bytes.
//! * Password wrap: Argon2id(m=64 MiB, t=3, p=1, out=32) with a 16-byte random
//!   salt, then XChaCha20-Poly1305 with a random 24-byte nonce.
//! * Keychain wrap: XChaCha20-Poly1305 with a random 32-byte KEK from
//!   [`crate::KeyStore`] and a random 24-byte nonce.
//! * Secrets: XChaCha20-Poly1305 with a random 24-byte nonce per write and
//!   AAD `lilac-v1|{owner_kind}|{owner_id}|{field}`.
//!
//! Wrapped DEK blobs are encoded as `nonce (24) || ciphertext || tag (16)`.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use rand::RngCore as _;
use zeroize::Zeroizing;

use crate::error::{VaultError, VaultResult};

pub(crate) const KEY_LEN: usize = 32;
pub(crate) const NONCE_LEN: usize = 24;
pub(crate) const SALT_LEN: usize = 16;
pub(crate) const TAG_LEN: usize = 16;
pub(crate) const WRAP_BLOB_LEN: usize = NONCE_LEN + KEY_LEN + TAG_LEN;

/// Default Argon2id memory cost (64 MiB, in KiB).
pub const KDF_MEMORY_KIB: u32 = 64 * 1024;
/// Default Argon2id time cost (iterations).
pub const KDF_TIME_COST: u32 = 3;
/// Default Argon2id parallelism.
pub const KDF_PARALLELISM: u32 = 1;
/// Default derived KEK length in bytes.
pub const KDF_OUTPUT_LEN: u32 = 32;
/// Current secret key version written to `secrets.key_version`.
pub const CURRENT_KEY_VERSION: i64 = 1;

/// Argon2id parameters persisted in `vault_meta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KdfParams {
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub output_len: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self {
            m_cost: KDF_MEMORY_KIB,
            t_cost: KDF_TIME_COST,
            p_cost: KDF_PARALLELISM,
            output_len: KDF_OUTPUT_LEN,
        }
    }
}

/// Fill a fixed-size array with cryptographically secure random bytes.
pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    rand::rng().fill_bytes(&mut out);
    out
}

/// Generate a random 32-byte DEK in zeroizing memory.
pub(crate) fn random_key() -> Zeroizing<[u8; KEY_LEN]> {
    Zeroizing::new(random_bytes::<KEY_LEN>())
}

/// Convert arbitrary key bytes (from a key store) into a zeroizing 32-byte key.
pub(crate) fn key_from_slice(bytes: &[u8]) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
    if bytes.len() != KEY_LEN {
        return Err(VaultError::InvalidData(
            "key material has invalid length".to_string(),
        ));
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(bytes);
    Ok(key)
}

/// Derive a 32-byte KEK from a master password with Argon2id.
pub(crate) fn derive_kek(
    password: &str,
    salt: &[u8],
    params: KdfParams,
) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
    let out_len = usize::try_from(params.output_len).unwrap_or(KEY_LEN);
    let argon_params = Params::new(params.m_cost, params.t_cost, params.p_cost, Some(out_len))
        .map_err(|_| VaultError::Crypto("invalid KDF parameters"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(password.as_bytes(), salt, out.as_mut())
        .map_err(|_| VaultError::Crypto("key derivation failed"))?;
    // We always use 32-byte KEKs; reject records configured otherwise.
    if out_len != KEY_LEN {
        return Err(VaultError::InvalidData(
            "unsupported KDF output length".to_string(),
        ));
    }
    Ok(out)
}

/// Encrypt `plaintext` with XChaCha20-Poly1305 under `key`.
///
/// Returns `(nonce, ciphertext_with_tag)`.
pub(crate) fn seal(
    key: &[u8; KEY_LEN],
    plaintext: &[u8],
    aad: &[u8],
) -> VaultResult<([u8; NONCE_LEN], Vec<u8>)> {
    let key_copy = Zeroizing::new(*key);
    let alg_key = Key::from(*key_copy);
    let cipher = XChaCha20Poly1305::new(&alg_key);
    let nonce_bytes = random_bytes::<NONCE_LEN>();
    let nonce = XNonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| VaultError::Crypto("encryption failed"))?;
    Ok((nonce_bytes, ciphertext))
}

/// Decrypt `ciphertext` with XChaCha20-Poly1305 under `key`.
pub(crate) fn open(
    key: &[u8; KEY_LEN],
    nonce_bytes: &[u8; NONCE_LEN],
    ciphertext: &[u8],
    aad: &[u8],
) -> VaultResult<Zeroizing<Vec<u8>>> {
    let key_copy = Zeroizing::new(*key);
    let alg_key = Key::from(*key_copy);
    let cipher = XChaCha20Poly1305::new(&alg_key);
    let nonce = XNonce::from(*nonce_bytes);
    let plaintext = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| VaultError::DecryptionFailed)?;
    Ok(Zeroizing::new(plaintext))
}

/// Wrap a DEK into the persisted `nonce || ciphertext || tag` blob format.
pub(crate) fn wrap_dek(
    kek: &[u8; KEY_LEN],
    dek: &[u8; KEY_LEN],
    aad: &[u8],
) -> VaultResult<Vec<u8>> {
    let (nonce, ciphertext) = seal(kek, dek, aad)?;
    let mut blob = Vec::with_capacity(WRAP_BLOB_LEN);
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

/// Unwrap a DEK from the persisted blob format.
pub(crate) fn unwrap_dek(
    kek: &[u8; KEY_LEN],
    blob: &[u8],
    aad: &[u8],
) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
    if blob.len() != WRAP_BLOB_LEN {
        return Err(VaultError::DecryptionFailed);
    }
    let nonce: [u8; NONCE_LEN] = blob[..NONCE_LEN]
        .try_into()
        .map_err(|_| VaultError::DecryptionFailed)?;
    let plaintext = open(kek, &nonce, &blob[NONCE_LEN..], aad)?;
    if plaintext.len() != KEY_LEN {
        return Err(VaultError::DecryptionFailed);
    }
    let mut dek = Zeroizing::new([0u8; KEY_LEN]);
    dek.copy_from_slice(&plaintext);
    Ok(dek)
}

/// AAD for a password-wrapped DEK.
pub(crate) fn password_wrap_aad(vault_id: &str, version: i64) -> String {
    format!("lilac-v1|dek-wrap|password|{vault_id}|{version}")
}

/// AAD for a keychain-wrapped DEK.
pub(crate) fn keychain_wrap_aad(vault_id: &str, version: i64) -> String {
    format!("lilac-v1|dek-wrap|keychain|{vault_id}|{version}")
}

/// AAD for a per-field secret.
pub(crate) fn secret_aad(owner_kind: &str, owner_id: &str, field: &str) -> String {
    format!("lilac-v1|{owner_kind}|{owner_id}|{field}")
}

/// Encrypt a secret string for storage.
///
/// Returns `(nonce, ciphertext_with_tag)`.
pub(crate) fn encrypt_secret(
    dek: &[u8; KEY_LEN],
    owner_kind: &str,
    owner_id: &str,
    field: &str,
    value: &str,
) -> VaultResult<([u8; NONCE_LEN], Vec<u8>)> {
    let aad = secret_aad(owner_kind, owner_id, field);
    seal(dek, value.as_bytes(), aad.as_bytes())
}

/// Decrypt a secret to a zeroizing UTF-8 string.
pub(crate) fn decrypt_secret(
    dek: &[u8; KEY_LEN],
    owner_kind: &str,
    owner_id: &str,
    field: &str,
    nonce_bytes: &[u8],
    ciphertext: &[u8],
) -> VaultResult<Zeroizing<String>> {
    let nonce: [u8; NONCE_LEN] = nonce_bytes
        .try_into()
        .map_err(|_| VaultError::InvalidData("invalid secret nonce length".to_string()))?;
    let aad = secret_aad(owner_kind, owner_id, field);
    let plaintext = open(dek, &nonce, ciphertext, aad.as_bytes())?;
    let text = std::str::from_utf8(&plaintext).map_err(|_| VaultError::InvalidSecretEncoding)?;
    Ok(Zeroizing::new(text.to_owned()))
}
