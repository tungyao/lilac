//! RFC 6238 TOTP implementation (HMAC-SHA1 / SHA256 / SHA512) + RFC 4648 base32.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Sha256, Sha512};
use zeroize::Zeroizing;

use crate::{Result, SshError};

/// Hash algorithm used for TOTP HMAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TotpAlgorithm {
    /// HMAC-SHA1 (default, RFC 6238 compatibility).
    #[serde(rename = "SHA1")]
    Sha1,
    /// HMAC-SHA256.
    Sha256,
    /// HMAC-SHA512.
    Sha512,
}

/// TOTP configuration. `Debug` redacts the shared secret.
#[derive(Clone)]
pub struct TotpConfig {
    /// Base32-encoded shared secret (spaces/dashes/padding tolerated).
    pub secret: Zeroizing<String>,
    /// Number of output digits (usually 6 or 8).
    pub digits: u32,
    /// Time step in seconds (usually 30).
    pub period: u64,
    /// HMAC hash algorithm.
    pub algorithm: TotpAlgorithm,
}

impl fmt::Debug for TotpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TotpConfig")
            .field("secret", &"<redacted>")
            .field("digits", &self.digits)
            .field("period", &self.period)
            .field("algorithm", &self.algorithm)
            .finish()
    }
}

impl TotpConfig {
    /// Create a TOTP config from a base32 secret, validating parameters.
    pub fn new(
        secret: impl Into<String>,
        digits: u32,
        period: u64,
        algorithm: TotpAlgorithm,
    ) -> Result<Self> {
        if !(6..=10).contains(&digits) {
            return Err(SshError::Totp(format!(
                "TOTP digits must be between 6 and 10 (got {digits})"
            )));
        }
        if period == 0 {
            return Err(SshError::Totp(
                "TOTP period must be greater than zero".into(),
            ));
        }
        let cfg = Self {
            secret: Zeroizing::new(secret.into()),
            digits,
            period,
            algorithm,
        };
        // Validate the secret eagerly.
        base32_decode(&cfg.secret)?;
        Ok(cfg)
    }

    /// Convenience constructor with standard 6 digits / 30 s / SHA1.
    pub fn sha1(secret: impl Into<String>) -> Result<Self> {
        Self::new(secret, 6, 30, TotpAlgorithm::Sha1)
    }

    /// Generate the current TOTP code.
    pub fn generate_now(&self) -> Result<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| SshError::Totp("system clock is before UNIX epoch".into()))?
            .as_secs();
        self.generate_at(now)
    }

    /// Generate the TOTP code for a given UNIX timestamp (seconds).
    pub fn generate_at(&self, unix_time: u64) -> Result<String> {
        let key = base32_decode(&self.secret)?;
        let counter = unix_time / self.period;
        let hmac: Vec<u8> = match self.algorithm {
            TotpAlgorithm::Sha1 => hmac_sha1(&key, counter),
            TotpAlgorithm::Sha256 => hmac_sha256(&key, counter),
            TotpAlgorithm::Sha512 => hmac_sha512(&key, counter),
        };
        if hmac.len() < 20 {
            return Err(SshError::Totp("internal HMAC length mismatch".into()));
        }
        let offset = usize::from(hmac[hmac.len() - 1] & 0x0f);
        if offset + 4 > hmac.len() {
            return Err(SshError::Totp(
                "invalid HMAC dynamic truncation offset".into(),
            ));
        }
        let binary = ((u32::from(hmac[offset] & 0x7f)) << 24)
            | ((u32::from(hmac[offset + 1])) << 16)
            | ((u32::from(hmac[offset + 2])) << 8)
            | u32::from(hmac[offset + 3]);
        let modulus = 10u64.pow(self.digits);
        let code = u64::from(binary) % modulus;
        Ok(format!("{code:0width$}", width = self.digits as usize))
    }
}

fn hmac_sha1(key: &[u8], counter: u64) -> Vec<u8> {
    let mut mac = match Hmac::<Sha1>::new_from_slice(key) {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };
    mac.update(&counter.to_be_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn hmac_sha256(key: &[u8], counter: u64) -> Vec<u8> {
    let mut mac = match Hmac::<Sha256>::new_from_slice(key) {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };
    mac.update(&counter.to_be_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn hmac_sha512(key: &[u8], counter: u64) -> Vec<u8> {
    let mut mac = match Hmac::<Sha512>::new_from_slice(key) {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };
    mac.update(&counter.to_be_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Decode an RFC 4648 base32 string (case-insensitive; ignores spaces and `-`).
pub fn base32_decode(input: &str) -> Result<Vec<u8>> {
    let mut cleaned = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii_whitespace() || ch == '-' {
            continue;
        }
        if ch == '=' {
            // Padding only allowed at the end; ignore trailing '='.
            break;
        }
        cleaned.push(ch.to_ascii_uppercase());
    }
    if cleaned.is_empty() {
        return Err(SshError::Totp("TOTP secret is empty".into()));
    }
    let mut out = Vec::with_capacity(cleaned.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for ch in cleaned.bytes() {
        let value = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'2'..=b'7' => ch - b'2' + 26,
            _ => {
                return Err(SshError::Totp(format!(
                    "invalid base32 character '{}' in TOTP secret",
                    ch as char
                )));
            }
        };
        buffer = (buffer << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base32_encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut out = String::new();
        let mut buffer: u32 = 0;
        let mut bits: u32 = 0;
        for &b in bytes {
            buffer = (buffer << 8) | u32::from(b);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
        }
        out
    }

    #[test]
    fn base32_known_values() {
        assert_eq!(base32_decode("MZXW6===").unwrap(), b"foo");
        assert_eq!(base32_decode("mzxw6").unwrap(), b"foo");
        assert_eq!(base32_decode("MZ XW-6").unwrap(), b"foo");
        assert_eq!(
            base32_encode(b"12345678901234567890"),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
        assert!(base32_decode("").is_err());
        assert!(base32_decode("180").is_err());
    }

    #[test]
    fn rfc6238_sha1_vectors() {
        let secret = base32_encode(b"12345678901234567890");
        let cfg = TotpConfig::new(secret, 8, 30, TotpAlgorithm::Sha1).unwrap();
        let vectors = [
            (59u64, "94287082"),
            (1111111109, "07081804"),
            (1111111111, "14050471"),
            (1234567890, "89005924"),
            (2000000000, "69279037"),
            (20000000000, "65353130"),
        ];
        for (time, expected) in vectors {
            assert_eq!(cfg.generate_at(time).unwrap(), expected, "time={time}");
        }
    }

    #[test]
    fn rfc6238_sha256_vectors() {
        let secret = base32_encode(b"12345678901234567890123456789012");
        let cfg = TotpConfig::new(secret, 8, 30, TotpAlgorithm::Sha256).unwrap();
        let vectors = [
            (59u64, "46119246"),
            (1111111109, "68084774"),
            (1111111111, "67062674"),
            (1234567890, "91819424"),
            (2000000000, "90698825"),
            (20000000000, "77737706"),
        ];
        for (time, expected) in vectors {
            assert_eq!(cfg.generate_at(time).unwrap(), expected, "time={time}");
        }
    }

    #[test]
    fn rfc6238_sha512_vectors() {
        let secret =
            base32_encode(b"1234567890123456789012345678901234567890123456789012345678901234");
        let cfg = TotpConfig::new(secret, 8, 30, TotpAlgorithm::Sha512).unwrap();
        let vectors = [
            (59u64, "90693936"),
            (1111111109, "25091201"),
            (1111111111, "99943326"),
            (1234567890, "93441116"),
            (2000000000, "38618901"),
            (20000000000, "47863826"),
        ];
        for (time, expected) in vectors {
            assert_eq!(cfg.generate_at(time).unwrap(), expected, "time={time}");
        }
    }

    #[test]
    fn debug_redacts_secret() {
        let cfg = TotpConfig::sha1("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap();
        let text = format!("{cfg:?}");
        assert!(!text.contains("GEZDGNBV"));
        assert!(text.contains("redacted"));
    }

    #[test]
    fn invalid_parameters() {
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert!(TotpConfig::new(secret, 0, 30, TotpAlgorithm::Sha1).is_err());
        assert!(TotpConfig::new(secret, 6, 0, TotpAlgorithm::Sha1).is_err());
        assert!(TotpConfig::new("not base32!", 6, 30, TotpAlgorithm::Sha1).is_err());
    }
}
