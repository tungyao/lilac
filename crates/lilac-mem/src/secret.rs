//! Dynamic, rotating, sharded secret memory.
//!
//! A [`DynamicSecret`] never keeps the plaintext in a stable, contiguous heap
//! buffer. Instead it:
//!
//! 1. encrypts the plaintext with a fresh XChaCha20-Poly1305 key and nonce;
//! 2. splits the ciphertext into [`SHARD_COUNT`] pieces, each in its own
//!    guard-paged, page-locked allocation whose pages are `PROT_NONE` /
//!    `PAGE_NOACCESS` while idle;
//! 3. splits the per-secret encryption key with a random XOR mask and stores
//!    the two shares in separate guard-paged, locked, inaccessible pages;
//! 4. rotates (re-encrypts with a new key/nonce into fresh pages and wipes the
//!    old ones) after a configurable number of accesses or age.
//!
//! Plaintext only exists during [`DynamicSecret::with_bytes`] inside a
//! temporary guarded page, which is wiped and unmapped immediately afterwards.

use std::fmt;
use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{Key, Tag, XChaCha20Poly1305, XNonce};
use rand::RngCore as _;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::page::GuardedPage;

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const SHARD_COUNT: usize = 3;
const AAD: &[u8] = b"lilac-mem|dynamic-secret|v1";

/// Errors returned by [`DynamicSecret`].
#[derive(Debug, Error)]
pub enum SecretError {
    /// Guarded page allocation / protection / copying failed.
    #[error("secret memory error: {0}")]
    Memory(#[from] io::Error),
    /// The mutex protecting the secret was poisoned by a panic.
    #[error("secret memory lock was poisoned")]
    Poisoned,
    /// Integrity check failed (authentication tag or layout mismatch).
    #[error("secret memory integrity check failed")]
    Corrupted,
    /// Encryption failed while sealing the secret.
    #[error("secret memory encryption failed")]
    Crypto,
    /// The secret is not valid UTF-8.
    #[error("secret is not valid UTF-8")]
    InvalidUtf8,
}

/// Controls automatic rotation of a [`DynamicSecret`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RotationPolicy {
    /// Rotate after this many accesses. `u64::MAX` effectively disables the
    /// access-count trigger.
    pub max_accesses: u64,
    /// Rotate when the sealed material is older than this. `Duration::MAX`
    /// effectively disables the age trigger.
    pub max_age: Duration,
}

impl Default for RotationPolicy {
    fn default() -> Self {
        Self {
            max_accesses: 16,
            max_age: Duration::from_secs(30),
        }
    }
}

impl RotationPolicy {
    /// Create a custom rotation policy.
    pub fn new(max_accesses: u64, max_age: Duration) -> Self {
        Self {
            max_accesses: max_accesses.max(1),
            max_age,
        }
    }
}

struct Sealed {
    nonce: [u8; NONCE_LEN],
    plaintext_len: usize,
    ciphertext_len: usize,
    shards: Vec<GuardedPage>,
    key_shares: [GuardedPage; 2],
}

impl Sealed {
    fn seal(plaintext: &[u8]) -> Result<Self, SecretError> {
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        let mut nonce = [0u8; NONCE_LEN];
        {
            let mut rng = rand::rng();
            rng.fill_bytes(&mut key[..]);
            rng.fill_bytes(&mut nonce);
        }

        // Seal into a temporary guarded page so plaintext/ciphertext never
        // touches the general-purpose heap.
        let mut buffer = GuardedPage::new_zeroed(plaintext.len() + TAG_LEN)?;
        {
            let bytes = buffer.bytes_mut()?;
            bytes[..plaintext.len()].copy_from_slice(plaintext);
            let (msg, tag_dst) = bytes.split_at_mut(plaintext.len());
            let cipher = XChaCha20Poly1305::new(&Key::from(*key));
            let tag = cipher
                .encrypt_inout_detached(&XNonce::from(nonce), AAD, msg.into())
                .map_err(|_| SecretError::Crypto)?;
            tag_dst.copy_from_slice(&tag);
        }

        let total = plaintext.len() + TAG_LEN;
        let base = total / SHARD_COUNT;
        let remainder = total % SHARD_COUNT;
        let mut shards = Vec::with_capacity(SHARD_COUNT);
        let mut offset = 0usize;
        {
            let bytes = buffer.bytes()?;
            for i in 0..SHARD_COUNT {
                let len = base + usize::from(i < remainder);
                let mut page = GuardedPage::new(&bytes[offset..offset + len])?;
                page.seal_inaccessible()?;
                shards.push(page);
                offset += len;
            }
        }

        // Split the per-secret key into two XOR shares stored in separate
        // guarded, locked, inaccessible pages.
        let mut share_a = Zeroizing::new([0u8; KEY_LEN]);
        let mut share_b = Zeroizing::new([0u8; KEY_LEN]);
        rand::rng().fill_bytes(&mut share_a[..]);
        for i in 0..KEY_LEN {
            share_b[i] = key[i] ^ share_a[i];
        }
        let mut page_a = GuardedPage::new(&share_a[..])?;
        page_a.seal_inaccessible()?;
        let mut page_b = GuardedPage::new(&share_b[..])?;
        page_b.seal_inaccessible()?;

        Ok(Self {
            nonce,
            plaintext_len: plaintext.len(),
            ciphertext_len: total,
            shards,
            key_shares: [page_a, page_b],
        })
    }

    fn open(&mut self) -> Result<GuardedPage, SecretError> {
        if self.shards.len() != SHARD_COUNT
            || self.shards.iter().map(GuardedPage::len).sum::<usize>() != self.ciphertext_len
        {
            return Err(SecretError::Corrupted);
        }

        let mut share_a = Zeroizing::new([0u8; KEY_LEN]);
        let mut share_b = Zeroizing::new([0u8; KEY_LEN]);
        self.key_shares[0].copy_out(&mut share_a[..])?;
        self.key_shares[1].copy_out(&mut share_b[..])?;
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        for i in 0..KEY_LEN {
            key[i] = share_a[i] ^ share_b[i];
        }

        let mut scratch = GuardedPage::new_zeroed(self.ciphertext_len)?;
        let mut offset = 0usize;
        for shard in &mut self.shards {
            let len = shard.len();
            let dst = &mut scratch.bytes_mut()?[offset..offset + len];
            shard.copy_out(dst)?;
            offset += len;
        }

        {
            let bytes = scratch.bytes_mut()?;
            let (msg, tag_bytes) = bytes.split_at_mut(self.plaintext_len);
            let mut tag = Tag::default();
            tag.copy_from_slice(tag_bytes);
            let cipher = XChaCha20Poly1305::new(&Key::from(*key));
            cipher
                .decrypt_inout_detached(&XNonce::from(self.nonce), AAD, msg.into(), &tag)
                .map_err(|_| SecretError::Corrupted)?;
        }
        scratch.set_len(self.plaintext_len)?;
        Ok(scratch)
    }
}

struct Inner {
    sealed: Sealed,
    policy: RotationPolicy,
    generation: u64,
    access_count: u64,
    rotations: u64,
    last_rotated: Instant,
    plaintext_len: usize,
}

impl Inner {
    fn rotate_from(&mut self, plaintext: &[u8]) -> Result<(), SecretError> {
        let new_sealed = Sealed::seal(plaintext)?;
        // Dropping the old sealed value wipes and unmaps its pages.
        self.sealed = new_sealed;
        self.generation = self.generation.saturating_add(1);
        self.rotations = self.rotations.saturating_add(1);
        self.access_count = 0;
        self.last_rotated = Instant::now();
        Ok(())
    }

    fn should_rotate(&self) -> bool {
        self.access_count >= self.policy.max_accesses
            || self.last_rotated.elapsed() >= self.policy.max_age
    }
}

/// A dynamically protected, encrypting, rotating secret.
pub struct DynamicSecret {
    inner: Mutex<Inner>,
}

impl fmt::Debug for DynamicSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.lock().ok();
        f.debug_struct("DynamicSecret")
            .field("len", &inner.as_ref().map(|i| i.plaintext_len))
            .field("generation", &inner.as_ref().map(|i| i.generation))
            .field("rotations", &inner.as_ref().map(|i| i.rotations))
            .field("value", &"<redacted>")
            .finish()
    }
}

impl DynamicSecret {
    /// Seal a new secret using the default rotation policy.
    pub fn new(data: impl AsRef<[u8]>) -> Result<Self, SecretError> {
        Self::with_policy(data, RotationPolicy::default())
    }

    /// Seal a new secret with a custom rotation policy.
    pub fn with_policy(
        data: impl AsRef<[u8]>,
        policy: RotationPolicy,
    ) -> Result<Self, SecretError> {
        let data = data.as_ref();
        let sealed = Sealed::seal(data)?;
        Ok(Self {
            inner: Mutex::new(Inner {
                sealed,
                policy,
                generation: 1,
                access_count: 0,
                rotations: 0,
                last_rotated: Instant::now(),
                plaintext_len: data.len(),
            }),
        })
    }

    /// Seal a UTF-8 string using the default rotation policy.
    pub fn from_str(value: impl AsRef<str>) -> Result<Self, SecretError> {
        Self::new(value.as_ref().as_bytes())
    }

    /// Run `f` with a short-lived view of the plaintext, wiping it immediately
    /// afterwards. Automatic rotation may happen before this call returns.
    pub fn with_bytes<R>(&self, f: impl for<'a> FnOnce(&'a [u8]) -> R) -> Result<R, SecretError> {
        let mut inner = self.inner.lock().map_err(|_| SecretError::Poisoned)?;
        let scratch = inner.sealed.open()?;
        let output = f(scratch.bytes()?);
        inner.access_count = inner.access_count.saturating_add(1);
        if inner.should_rotate() {
            // `scratch` still holds the plaintext, so we can rotate without
            // decrypting a second time.
            inner.rotate_from(scratch.bytes()?)?;
        }
        // Scratch is dropped here (wipe + unmap) before returning.
        drop(scratch);
        Ok(output)
    }

    /// Run `f` with a short-lived UTF-8 view of the plaintext.
    pub fn with_str<R>(&self, f: impl for<'a> FnOnce(&'a str) -> R) -> Result<R, SecretError> {
        self.with_bytes(|bytes| {
            std::str::from_utf8(bytes)
                .map(f)
                .map_err(|_| SecretError::InvalidUtf8)
        })?
    }

    /// Re-encrypt with a fresh key/nonce into fresh guarded pages and wipe the
    /// previous pages.
    pub fn rotate(&self) -> Result<(), SecretError> {
        let mut inner = self.inner.lock().map_err(|_| SecretError::Poisoned)?;
        let scratch = inner.sealed.open()?;
        inner.rotate_from(scratch.bytes()?)?;
        drop(scratch);
        Ok(())
    }

    /// Change the rotation policy for future accesses.
    pub fn set_rotation_policy(&self, policy: RotationPolicy) -> Result<(), SecretError> {
        let mut inner = self.inner.lock().map_err(|_| SecretError::Poisoned)?;
        inner.policy = policy;
        Ok(())
    }

    /// Logical plaintext length in bytes.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .map(|inner| inner.plaintext_len)
            .unwrap_or(0)
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Current generation; increments after every rotation.
    pub fn generation(&self) -> u64 {
        self.inner.lock().map(|inner| inner.generation).unwrap_or(0)
    }

    /// Number of automatic/manual rotations performed.
    pub fn rotation_count(&self) -> u64 {
        self.inner.lock().map(|inner| inner.rotations).unwrap_or(0)
    }

    /// Number of accesses since the last rotation.
    pub fn access_count(&self) -> u64 {
        self.inner
            .lock()
            .map(|inner| inner.access_count)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn dynamic_secret_roundtrips_various_sizes() {
        for data in [
            Vec::new(),
            b"x".to_vec(),
            b"hello \xe4\xb8\x96\xe7\x95\x8c".to_vec(),
            vec![0xABu8; 5_000],
            (0..20_000u32).map(|i| i as u8).collect::<Vec<_>>(),
        ] {
            let secret = DynamicSecret::new(&data).unwrap();
            assert_eq!(secret.len(), data.len());
            assert_eq!(secret.generation(), 1);
            let got = secret.with_bytes(|bytes| bytes.to_vec()).unwrap();
            assert_eq!(got, data);
        }
    }

    #[test]
    fn dynamic_secret_roundtrips_strings_and_redacts_debug() {
        let secret = DynamicSecret::from_str("correct horse battery staple").unwrap();
        let out = secret.with_str(|text| text.to_uppercase()).unwrap();
        assert_eq!(out, "CORRECT HORSE BATTERY STAPLE");
        let debug = format!("{secret:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("battery"));
    }

    #[test]
    fn sealed_pages_are_inaccessible_while_idle() {
        let secret = DynamicSecret::new(b"top-secret-value").unwrap();
        {
            let inner = secret.inner.lock().unwrap();
            assert!(!inner.sealed.shards.is_empty());
            for shard in &inner.sealed.shards {
                assert!(!shard.is_accessible());
                assert_ne!(shard.payload_addr(), 0);
            }
            assert!(!inner.sealed.key_shares[0].is_accessible());
            assert!(!inner.sealed.key_shares[1].is_accessible());
            assert_ne!(
                inner.sealed.key_shares[0].payload_addr(),
                inner.sealed.key_shares[1].payload_addr()
            );
            // Shards live at distinct random page addresses, not contiguous.
            for pair in inner.sealed.shards.windows(2) {
                assert_ne!(pair[0].payload_addr(), pair[1].payload_addr());
            }
        }
        // Accessing still works and re-seals every page afterwards.
        assert_eq!(
            secret.with_bytes(|bytes| bytes.to_vec()).unwrap(),
            b"top-secret-value"
        );
        let inner = secret.inner.lock().unwrap();
        for shard in &inner.sealed.shards {
            assert!(!shard.is_accessible());
        }
        assert!(!inner.sealed.key_shares[0].is_accessible());
        assert!(!inner.sealed.key_shares[1].is_accessible());
    }

    #[test]
    fn rotates_after_access_threshold_and_preserves_value() {
        let secret = DynamicSecret::with_policy(
            b"rotate-me",
            RotationPolicy::new(3, Duration::from_secs(3600)),
        )
        .unwrap();
        assert_eq!(secret.generation(), 1);

        for expected_gen in [1, 1, 2, 2, 2, 3] {
            let value = secret.with_bytes(|bytes| bytes.to_vec()).unwrap();
            assert_eq!(value, b"rotate-me");
            assert_eq!(secret.generation(), expected_gen);
        }
        assert_eq!(secret.rotation_count(), 2);
    }

    #[test]
    fn manual_rotate_changes_generation_and_keeps_data() {
        let secret = DynamicSecret::new(b"manual").unwrap();
        secret.rotate().unwrap();
        assert_eq!(secret.generation(), 2);
        assert_eq!(secret.rotation_count(), 1);
        assert_eq!(secret.with_bytes(|b| b.to_vec()).unwrap(), b"manual");
    }

    #[test]
    fn tampered_shard_fails_integrity_check() {
        let secret = DynamicSecret::new(b"integrity-check").unwrap();
        {
            let mut inner = secret.inner.lock().unwrap();
            let shard = &mut inner.sealed.shards[1];
            shard.set_accessible(true).unwrap();
            shard.bytes_mut().unwrap()[0] ^= 0x5A;
            shard.set_accessible(false).unwrap();
        }
        let err = secret.with_bytes(|b| b.to_vec()).unwrap_err();
        assert!(matches!(err, SecretError::Corrupted), "got {err:?}");
    }

    #[test]
    fn concurrent_access_is_serialized() {
        let secret = Arc::new(
            DynamicSecret::with_policy(
                b"concurrent-secret",
                RotationPolicy::new(4, Duration::from_secs(3600)),
            )
            .unwrap(),
        );
        let mut handles = Vec::new();
        for _ in 0..4 {
            let secret = Arc::clone(&secret);
            handles.push(std::thread::spawn(move || {
                for _ in 0..20 {
                    let value = secret.with_bytes(|b| b.to_vec()).unwrap();
                    assert_eq!(value, b"concurrent-secret");
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(secret.rotation_count() >= 10);
    }

    #[test]
    fn panic_inside_access_fails_closed_and_poisoned_mutex_blocks_reads() {
        let secret = DynamicSecret::new(b"panic-secret").unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = secret.with_bytes(|_| panic!("simulated panic while secret is visible"));
        }));
        assert!(result.is_err());
        let err = secret.with_bytes(|b| b.to_vec()).unwrap_err();
        assert!(matches!(err, SecretError::Poisoned), "got {err:?}");
    }

    #[test]
    fn dynamic_secret_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DynamicSecret>();
    }
}
