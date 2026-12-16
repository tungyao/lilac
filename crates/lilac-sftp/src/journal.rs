//! Resume journal records and fsync-safe persistence.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::error::SftpError;

/// Current journal record schema version.
pub(crate) const JOURNAL_VERSION: u32 = 1;

/// Minimum amount of new data before a throttled journal refresh is forced.
const JOURNAL_SAVE_BYTES: u64 = 1024 * 1024;
/// Maximum time between throttled journal refreshes.
const JOURNAL_SAVE_INTERVAL: Duration = Duration::from_millis(200);

/// Persistent resume record stored as JSON under `SftpConfig::journal_dir`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct JournalRecord {
    pub version: u32,
    pub direction: String,
    pub source: String,
    pub target: String,
    pub partial_path: String,
    pub total_size: u64,
    pub source_mtime_secs: u64,
    pub source_mtime_nanos: u32,
    pub source_mode: Option<u32>,
    pub endpoint_fingerprint: Option<String>,
    pub offset: u64,
}

/// Split a `SystemTime` into durable seconds + nanoseconds since the Unix epoch.
pub(crate) fn mtime_parts(time: Option<SystemTime>) -> (u64, u32) {
    match time.and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
        Some(d) => (d.as_secs(), d.subsec_nanos()),
        None => (0, 0),
    }
}

/// Deterministic journal file path for a direction/source/target triple.
pub(crate) fn journal_path(
    journal_dir: &Path,
    direction: &str,
    source: &str,
    target: &str,
) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(direction.as_bytes());
    hasher.update([0]);
    hasher.update(source.as_bytes());
    hasher.update([0]);
    hasher.update(target.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for b in digest.iter().take(16) {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    journal_dir.join(format!("{hex}.json"))
}

/// Load and parse a journal record. Missing or corrupted journals yield `None`
/// (the transfer then restarts from scratch and overwrites stale state).
pub(crate) async fn load_journal(path: &Path) -> Option<JournalRecord> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice::<JournalRecord>(&bytes).ok()
}

/// Atomically write a journal record and fsync it.
pub(crate) async fn save_journal(path: &Path, record: &JournalRecord) -> Result<(), SftpError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| SftpError::from_io(Some(&parent.to_string_lossy()), e))?;
    }
    let data = serde_json::to_vec_pretty(record)
        .map_err(|e| SftpError::Journal(format!("serialize journal: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut file = tokio::fs::File::create(&tmp)
            .await
            .map_err(|e| SftpError::Journal(format!("create {}: {e}", tmp.display())))?;
        file.write_all(&data)
            .await
            .map_err(|e| SftpError::Journal(format!("write {}: {e}", tmp.display())))?;
        file.flush()
            .await
            .map_err(|e| SftpError::Journal(format!("flush {}: {e}", tmp.display())))?;
        file.sync_all()
            .await
            .map_err(|e| SftpError::Journal(format!("fsync {}: {e}", tmp.display())))?;
    }
    if let Err(first_err) = tokio::fs::rename(&tmp, path).await {
        // Windows does not replace an existing file with rename; fall back to
        // remove + rename. On Unix the first rename replaces atomically.
        let _ = tokio::fs::remove_file(path).await;
        tokio::fs::rename(&tmp, path).await.map_err(|e| {
            let _ = first_err;
            SftpError::Journal(format!("replace {}: {e}", path.display()))
        })?;
    }
    Ok(())
}

/// Remove a journal record, ignoring "not found".
pub(crate) async fn delete_journal(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::debug!("failed to remove journal {}: {e}", path.display());
        }
    }
}

/// Tracks an in-memory journal record and throttles fsync-backed saves while a
/// transfer is in progress. The in-memory `offset` is updated on every
/// contiguous acknowledgement; callers can always call [`save_now`] on cancel
/// or failure to persist the exact resumable offset.
pub(crate) struct JournalWriter {
    pub(crate) path: PathBuf,
    pub(crate) record: JournalRecord,
    last_saved_offset: u64,
    last_saved_at: Instant,
    dirty: bool,
}

impl JournalWriter {
    pub(crate) fn new(path: PathBuf, record: JournalRecord) -> Self {
        let last_saved_offset = record.offset;
        Self {
            path,
            record,
            last_saved_offset,
            last_saved_at: Instant::now(),
            dirty: true,
        }
    }

    pub(crate) fn set_offset(&mut self, offset: u64) {
        if offset != self.record.offset {
            self.record.offset = offset;
            self.dirty = true;
        }
    }

    pub(crate) fn should_save(&self) -> bool {
        if !self.dirty || self.record.offset == self.last_saved_offset {
            return false;
        }
        let progressed = self.record.offset.saturating_sub(self.last_saved_offset);
        progressed >= JOURNAL_SAVE_BYTES
            || self.last_saved_at.elapsed() >= JOURNAL_SAVE_INTERVAL
            || self.record.offset < self.last_saved_offset
    }

    pub(crate) async fn save(&mut self) -> Result<(), SftpError> {
        save_journal(&self.path, &self.record).await?;
        self.last_saved_offset = self.record.offset;
        self.last_saved_at = Instant::now();
        self.dirty = false;
        Ok(())
    }

    pub(crate) async fn save_now(&mut self) -> Result<(), SftpError> {
        self.dirty = true;
        self.save().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_path_is_stable_and_distinct() {
        let dir = Path::new("/tmp/j");
        let a = journal_path(dir, "upload", "/a", "/b");
        let b = journal_path(dir, "upload", "/a", "/b");
        let c = journal_path(dir, "download", "/a", "/b");
        let d = journal_path(dir, "upload", "/a", "/c");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(a.extension().unwrap(), "json");
    }

    #[test]
    fn mtime_parts_epoch_and_some() {
        assert_eq!(mtime_parts(None), (0, 0));
        assert_eq!(mtime_parts(Some(UNIX_EPOCH)), (0, 0));
        assert_eq!(
            mtime_parts(Some(UNIX_EPOCH + Duration::new(5, 123))),
            (5, 123)
        );
    }

    #[tokio::test]
    async fn journal_roundtrip_and_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = journal_path(dir.path(), "upload", "src", "dst");
        let mut record = JournalRecord {
            version: JOURNAL_VERSION,
            direction: "upload".into(),
            source: "src".into(),
            target: "dst".into(),
            partial_path: "dst.filepart".into(),
            total_size: 1000,
            source_mtime_secs: 42,
            source_mtime_nanos: 7,
            source_mode: Some(0o644),
            endpoint_fingerprint: Some("host:22".into()),
            offset: 10,
        };
        save_journal(&path, &record).await.unwrap();
        assert_eq!(load_journal(&path).await, Some(record.clone()));
        // The temp file must not be left behind.
        assert!(!path.with_extension("json.tmp").exists());

        record.offset = 500;
        save_journal(&path, &record).await.unwrap();
        assert_eq!(load_journal(&path).await.unwrap().offset, 500);

        delete_journal(&path).await;
        assert!(load_journal(&path).await.is_none());

        tokio::fs::write(&path, b"{not json").await.unwrap();
        assert!(load_journal(&path).await.is_none());
    }
}
