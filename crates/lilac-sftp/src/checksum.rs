//! Streaming checksum helpers (MD5 / SHA-1 / SHA-256).
//!
//! These are used for user-requested file integrity checks, not for password
//! hashing or cryptographic signatures.

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};

/// Hash algorithm offered by the SFTP checksum UI and engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChecksumAlgorithm {
    /// MD5 (legacy integrity checks only).
    Md5,
    /// SHA-1 (legacy integrity checks only).
    Sha1,
    /// SHA-256.
    Sha256,
}

impl ChecksumAlgorithm {
    /// Human-readable uppercase name.
    pub fn label(self) -> &'static str {
        match self {
            ChecksumAlgorithm::Md5 => "MD5",
            ChecksumAlgorithm::Sha1 => "SHA-1",
            ChecksumAlgorithm::Sha256 => "SHA-256",
        }
    }
}

enum HashState {
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
}

/// Streaming hasher producing lowercase hexadecimal digests.
pub struct ChecksumHasher {
    state: HashState,
}

impl ChecksumHasher {
    /// Create a new hasher for `algorithm`.
    pub fn new(algorithm: ChecksumAlgorithm) -> Self {
        let state = match algorithm {
            ChecksumAlgorithm::Md5 => HashState::Md5(Md5::new()),
            ChecksumAlgorithm::Sha1 => HashState::Sha1(Sha1::new()),
            ChecksumAlgorithm::Sha256 => HashState::Sha256(Sha256::new()),
        };
        Self { state }
    }

    /// Feed the next chunk of bytes.
    pub fn update(&mut self, data: &[u8]) {
        match &mut self.state {
            HashState::Md5(hasher) => hasher.update(data),
            HashState::Sha1(hasher) => hasher.update(data),
            HashState::Sha256(hasher) => hasher.update(data),
        }
    }

    /// Finish hashing and return the lowercase hex digest.
    pub fn finalize_hex(self) -> String {
        let bytes: Vec<u8> = match self.state {
            HashState::Md5(hasher) => hasher.finalize().to_vec(),
            HashState::Sha1(hasher) => hasher.finalize().to_vec(),
            HashState::Sha256(hasher) => hasher.finalize().to_vec(),
        };
        let mut out = String::with_capacity(bytes.len() * 2);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in bytes {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(algorithm: ChecksumAlgorithm, data: &[u8]) -> String {
        let mut hasher = ChecksumHasher::new(algorithm);
        hasher.update(data);
        hasher.finalize_hex()
    }

    #[test]
    fn known_vectors_and_chunking() {
        let abc = b"abc";
        assert_eq!(
            digest(ChecksumAlgorithm::Md5, abc),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            digest(ChecksumAlgorithm::Sha1, abc),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            digest(ChecksumAlgorithm::Sha256, abc),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // Empty input vectors.
        assert_eq!(
            digest(ChecksumAlgorithm::Md5, b""),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
        assert_eq!(
            digest(ChecksumAlgorithm::Sha1, b""),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            digest(ChecksumAlgorithm::Sha256, b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        // Streaming in arbitrary chunks must match the one-shot digest.
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 31 % 251) as u8).collect();
        for algorithm in [
            ChecksumAlgorithm::Md5,
            ChecksumAlgorithm::Sha1,
            ChecksumAlgorithm::Sha256,
        ] {
            let expected = digest(algorithm, &data);
            let mut hasher = ChecksumHasher::new(algorithm);
            for chunk in data.chunks(37) {
                hasher.update(chunk);
            }
            assert_eq!(hasher.finalize_hex(), expected);
        }
    }
}
