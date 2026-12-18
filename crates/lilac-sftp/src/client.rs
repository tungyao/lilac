//! SFTP client wrapper around `russh-sftp` 4.0.
//!
//! `russh_sftp::client::SftpSession` hides the negotiated `limits@openssh.com`
//! capabilities and the raw byte-handle request API. We use the crate's public
//! `RawSftpSession` directly so that the transfer engine can negotiate limits,
//! bound chunk sizes / in-flight requests, and pipeline offset-based reads and
//! writes explicitly with `SftpHandle` byte handles.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use russh_sftp::client::error::Error as SftpLibError;
use russh_sftp::client::rawsession::Limits as RawLimits;
use russh_sftp::client::{Config as ClientConfig, RawSftpSession};
use russh_sftp::extensions::{FSYNC, LIMITS, POSIX_RENAME};
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::checksum::{ChecksumAlgorithm, ChecksumHasher};
use crate::error::SftpError;
use crate::pipeline::{PumpError, pump_download, pump_upload};

/// Configuration for [`SftpClient`] and [`crate::TransferManager`].
#[derive(Debug, Clone)]
pub struct SftpConfig {
    /// Requested chunk size in bytes for pipelined reads/writes (default 32 KiB).
    pub chunk_size: usize,
    /// Maximum number of in-flight read/write requests (default 16).
    pub max_in_flight: usize,
    /// Number of files transferred concurrently within one batch (clamped 1..=10, default 3).
    pub parallel_files: usize,
    /// Files at least this large use `<name>.filepart` + a resume journal (default 100 KiB).
    pub resume_threshold: u64,
    /// Directory where JSON resume journals are stored.
    pub journal_dir: PathBuf,
    /// Retry backoff delays for retryable network errors (default 1s, 3s, 10s).
    pub retries: Vec<Duration>,
}

impl Default for SftpConfig {
    fn default() -> Self {
        Self {
            chunk_size: 32 * 1024,
            max_in_flight: 16,
            parallel_files: 3,
            resume_threshold: 100 * 1024,
            journal_dir: std::env::temp_dir().join("lilac-sftp-journal"),
            retries: vec![
                Duration::from_secs(1),
                Duration::from_secs(3),
                Duration::from_secs(10),
            ],
        }
    }
}

/// Effective limits reported by the server through `limits@openssh.com`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServerLimits {
    /// Maximum SFTP packet length.
    pub max_packet_len: Option<u64>,
    /// Maximum bytes in a single READ request.
    pub max_read_len: Option<u64>,
    /// Maximum bytes in a single WRITE request.
    pub max_write_len: Option<u64>,
    /// Maximum number of simultaneously open handles.
    pub max_open_handles: Option<u64>,
}

/// Negotiated SFTP server capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServerCapabilities {
    /// `limits@openssh.com` limits when advertised by the server.
    pub limits: Option<ServerLimits>,
    /// `posix-rename@openssh.com` is available (atomic replace rename).
    pub posix_rename: bool,
    /// `fsync@openssh.com` is available.
    pub fsync: bool,
}

/// Kind of a remote directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// Regular file.
    File,
    /// Directory.
    Dir,
    /// Symbolic link.
    Symlink,
    /// Something else (device, socket, fifo, ...).
    Other,
}

/// Directory entry returned by [`SftpClient::list_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpEntry {
    /// Entry name (single path component).
    pub name: String,
    /// Full remote path (POSIX `/`-separated) as returned with the listing.
    pub path: String,
    /// Entry kind derived from attributes and/or the `longname` field.
    pub kind: EntryKind,
    /// Size in bytes (0 if unknown).
    pub size: u64,
    /// Modification time if reported by the server.
    pub modified: Option<SystemTime>,
    /// POSIX permission bits (`mode & 0o7777`) if reported by the server.
    pub mode: Option<u32>,
    /// Whether the entry is a symbolic link.
    pub is_symlink: bool,
}

impl SftpEntry {
    /// Returns `true` for directories.
    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }

    /// Returns `true` for regular files.
    pub fn is_file(&self) -> bool {
        self.kind == EntryKind::File
    }
}

/// Metadata for a remote path returned by [`SftpClient::metadata`] or
/// [`SftpClient::symlink_metadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    /// Remote path queried.
    pub path: String,
    /// Entry kind.
    pub kind: EntryKind,
    /// Size in bytes (0 if unknown).
    pub size: u64,
    /// Modification time if reported by the server.
    pub modified: Option<SystemTime>,
    /// POSIX permission bits (`mode & 0o7777`) if reported by the server.
    pub mode: Option<u32>,
    /// Whether the queried path is a symbolic link.
    pub is_symlink: bool,
}

impl FileMeta {
    /// Returns `true` for directories.
    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }

    /// Returns `true` for regular files.
    pub fn is_file(&self) -> bool {
        self.kind == EntryKind::File
    }
}

/// An SFTP client session. Cheap to share via `Arc<SftpClient>`.
pub struct SftpClient {
    session: RawSftpSession,
    config: SftpConfig,
    capabilities: ServerCapabilities,
    effective_upload_chunk: usize,
    effective_download_chunk: usize,
    effective_max_in_flight: usize,
    effective_parallel_files: usize,
}

impl SftpClient {
    /// Create a new SFTP client over an already-authenticated stream (for
    /// example an SSH `sftp` subsystem channel or a duplex test stream).
    ///
    /// Negotiates `limits@openssh.com` when advertised and bounds the effective
    /// chunk size and in-flight request count accordingly.
    pub async fn new<S>(stream: S, config: SftpConfig) -> Result<Self, SftpError>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        if config.chunk_size == 0 {
            return Err(SftpError::InvalidConfig(
                "chunk_size must be greater than zero".into(),
            ));
        }
        if config.max_in_flight == 0 {
            return Err(SftpError::InvalidConfig(
                "max_in_flight must be greater than zero".into(),
            ));
        }

        let requested_chunk = config.chunk_size.min(u32::MAX as usize);
        let max_packet_len = requested_chunk
            .saturating_add(4096)
            .max(262_144)
            .min(u32::MAX as usize) as u32;
        let client_cfg = ClientConfig {
            max_packet_len,
            max_concurrent_reads: config.max_in_flight,
            max_concurrent_writes: config.max_in_flight,
            max_write_packet_len: requested_chunk as u32,
            request_timeout_secs: 30,
        };

        let mut session = RawSftpSession::new_with_config(stream, client_cfg);
        let version = session
            .init()
            .await
            .map_err(|e| SftpError::from_sftp(e, None))?;
        let has_ext = |name: &str| {
            version
                .extensions
                .get(name)
                .is_some_and(|v| v.as_str() == "1")
        };

        let mut capabilities = ServerCapabilities {
            limits: None,
            posix_rename: has_ext(POSIX_RENAME),
            fsync: has_ext(FSYNC),
        };

        if has_ext(LIMITS) {
            let lim = session
                .limits()
                .await
                .map_err(|e| SftpError::from_sftp(e, None))?;
            let limits = ServerLimits {
                max_packet_len: (lim.max_packet_len > 0).then_some(lim.max_packet_len),
                max_read_len: (lim.max_read_len > 0).then_some(lim.max_read_len),
                max_write_len: (lim.max_write_len > 0).then_some(lim.max_write_len),
                max_open_handles: (lim.max_open_handles > 0).then_some(lim.max_open_handles),
            };
            session.set_limits(RawLimits {
                packet_len: limits.max_packet_len,
                read_len: limits.max_read_len,
                write_len: limits.max_write_len,
                open_handles: limits.max_open_handles,
            });
            capabilities.limits = Some(limits);
        }

        let packet_payload_cap = capabilities
            .limits
            .and_then(|l| l.max_packet_len)
            .map(|p| p.saturating_sub(128))
            .unwrap_or(u64::MAX);
        let upload_cap = capabilities
            .limits
            .and_then(|l| l.max_write_len)
            .unwrap_or(u64::MAX)
            .min(packet_payload_cap)
            .min(u32::MAX as u64)
            .max(1);
        let download_cap = capabilities
            .limits
            .and_then(|l| l.max_read_len)
            .unwrap_or(u64::MAX)
            .min(packet_payload_cap)
            .min(u32::MAX as u64)
            .max(1);
        let requested_u64 = config.chunk_size.min(u32::MAX as usize) as u64;
        let effective_upload_chunk = requested_u64.min(upload_cap).max(1) as usize;
        let effective_download_chunk = requested_u64.min(download_cap).max(1) as usize;

        let handle_cap = capabilities
            .limits
            .and_then(|l| l.max_open_handles)
            .map(|h| h.min(usize::MAX as u64) as usize)
            .unwrap_or(usize::MAX);
        let effective_max_in_flight = config.max_in_flight.min(handle_cap).max(1);
        let effective_parallel_files = config.parallel_files.clamp(1, 10).min(handle_cap.max(1));

        Ok(Self {
            session,
            config,
            capabilities,
            effective_upload_chunk,
            effective_download_chunk,
            effective_max_in_flight,
            effective_parallel_files,
        })
    }

    /// Configuration passed to [`SftpClient::new`].
    pub fn config(&self) -> &SftpConfig {
        &self.config
    }

    /// Negotiated server capabilities.
    pub fn capabilities(&self) -> &ServerCapabilities {
        &self.capabilities
    }

    /// Effective chunk size used for uploads (bounded by server limits).
    pub fn effective_upload_chunk_size(&self) -> usize {
        self.effective_upload_chunk
    }

    /// Effective chunk size used for downloads (bounded by server limits).
    pub fn effective_download_chunk_size(&self) -> usize {
        self.effective_download_chunk
    }

    /// Effective in-flight request limit (bounded by server limits).
    pub fn effective_max_in_flight(&self) -> usize {
        self.effective_max_in_flight
    }

    /// Effective parallel file count within a batch (1..=10, bounded by open handles).
    pub fn effective_parallel_files(&self) -> usize {
        self.effective_parallel_files
    }

    pub(crate) fn raw(&self) -> &RawSftpSession {
        &self.session
    }

    /// Close the underlying SFTP session stream.
    pub async fn close(&self) -> Result<(), SftpError> {
        self.session
            .close_session()
            .map_err(|e| SftpError::from_sftp(e, None))
    }

    /// List the entries of a remote directory (excluding `.` and `..`),
    /// sorted by name.
    pub async fn list_dir(&self, path: &str) -> Result<Vec<SftpEntry>, SftpError> {
        let handle = self
            .session
            .opendir(path.to_string())
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?
            .handle;

        let mut entries = Vec::new();
        let mut read_err: Option<SftpError> = None;
        loop {
            match self.session.readdir(handle.clone()).await {
                Ok(name) => {
                    for file in name.files {
                        let filename = file.filename;
                        if filename == "." || filename == ".." {
                            continue;
                        }
                        let (kind, is_symlink) =
                            classify_kind(&file.attrs, &file.longname, &filename);
                        let entry = SftpEntry {
                            path: join_remote(path, &filename),
                            name: filename,
                            kind,
                            size: file.attrs.size.unwrap_or(0),
                            modified: file.attrs.modified().ok(),
                            mode: file.attrs.permissions.map(|p| p & 0o7777),
                            is_symlink,
                        };
                        entries.push(entry);
                    }
                }
                Err(SftpLibError::Status(status)) if status.status_code == StatusCode::Eof => {
                    break;
                }
                Err(e) => {
                    read_err = Some(SftpError::from_sftp(e, Some(path)));
                    break;
                }
            }
        }
        let close_res = self
            .session
            .close(handle)
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)));
        if let Some(err) = read_err {
            let _ = close_res;
            return Err(err);
        }
        close_res?;
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    /// Query metadata for a remote path (`stat`, follows symlinks).
    pub async fn metadata(&self, path: &str) -> Result<FileMeta, SftpError> {
        let attrs = self
            .session
            .stat(path.to_string())
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?
            .attrs;
        Ok(meta_from_attrs(path, &attrs))
    }

    /// Query metadata without following symlinks (`lstat`).
    pub async fn symlink_metadata(&self, path: &str) -> Result<FileMeta, SftpError> {
        let attrs = self
            .session
            .lstat(path.to_string())
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?
            .attrs;
        Ok(meta_from_attrs(path, &attrs))
    }

    /// Resolve a remote path to its canonical absolute form.
    pub async fn realpath(&self, path: &str) -> Result<String, SftpError> {
        let name = self
            .session
            .realpath(path.to_string())
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?;
        name.files
            .into_iter()
            .next()
            .map(|f| f.filename)
            .ok_or_else(|| SftpError::Protocol(format!("realpath {path}: server returned no name")))
    }

    /// Create a single remote directory.
    pub async fn mkdir(&self, path: &str) -> Result<(), SftpError> {
        self.session
            .mkdir(path.to_string(), FileAttributes::empty())
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(path)))
    }

    /// Create a remote directory and all missing parents. Existing directories
    /// are accepted; an existing non-directory yields [`SftpError::NotADirectory`].
    pub async fn mkdir_all(&self, path: &str) -> Result<(), SftpError> {
        if path.is_empty() || path == "." {
            return Ok(());
        }
        let first_err = match self.mkdir(path).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        match self.metadata(path).await {
            Ok(meta) => {
                if meta.kind == EntryKind::Dir {
                    return Ok(());
                }
                return Err(SftpError::NotADirectory(path.to_string()));
            }
            Err(SftpError::NotFound(_)) => {}
            Err(_) => return Err(first_err),
        }

        let absolute = path.starts_with('/');
        let mut prefix = if absolute {
            String::from("/")
        } else {
            String::new()
        };
        let mut created_any = false;
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if prefix.is_empty() || prefix == "/" {
                prefix.push_str(part);
            } else {
                prefix.push('/');
                prefix.push_str(part);
            }
            match self.mkdir(&prefix).await {
                Ok(()) => created_any = true,
                Err(e) => match self.metadata(&prefix).await {
                    Ok(meta) if meta.kind == EntryKind::Dir => {}
                    Ok(_) => return Err(SftpError::NotADirectory(prefix)),
                    Err(_) => return Err(e),
                },
            }
        }
        if created_any || path == "/" {
            Ok(())
        } else {
            Err(first_err)
        }
    }

    /// Remove a remote file.
    pub async fn remove_file(&self, path: &str) -> Result<(), SftpError> {
        self.session
            .remove(path.to_string())
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(path)))
    }

    /// Remove an empty remote directory.
    pub async fn remove_dir(&self, path: &str) -> Result<(), SftpError> {
        self.session
            .rmdir(path.to_string())
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(path)))
    }

    /// Rename a remote file or directory, replacing the destination when it
    /// exists. Uses `posix-rename@openssh.com` when available and falls back to
    /// remove + standard rename otherwise.
    pub async fn rename(&self, from: &str, to: &str) -> Result<(), SftpError> {
        if from == to {
            return Ok(());
        }
        if self.capabilities.posix_rename {
            match self
                .session
                .posix_rename(from.to_string(), to.to_string())
                .await
            {
                Ok(_) => return Ok(()),
                Err(SftpLibError::Status(status))
                    if status.status_code == StatusCode::OpUnsupported => {}
                Err(e) => return Err(SftpError::from_sftp(e, Some(from))),
            }
        }
        match self.session.rename(from.to_string(), to.to_string()).await {
            Ok(_) => Ok(()),
            Err(first) => {
                let overwrite_rejected = matches!(
                    &first,
                    SftpLibError::Status(status) if status.status_code == StatusCode::Failure
                );
                if !overwrite_rejected {
                    return Err(SftpError::from_sftp(first, Some(from)));
                }
                match self.symlink_metadata(to).await {
                    Ok(meta) => {
                        if meta.kind == EntryKind::Dir {
                            self.remove_dir(to).await?;
                        } else {
                            self.remove_file(to).await?;
                        }
                        self.session
                            .rename(from.to_string(), to.to_string())
                            .await
                            .map(|_| ())
                            .map_err(|e| SftpError::from_sftp(e, Some(from)))
                    }
                    Err(_) => Err(SftpError::from_sftp(first, Some(from))),
                }
            }
        }
    }

    /// Set POSIX permission bits on a remote path.
    pub async fn set_permissions(&self, path: &str, mode: u32) -> Result<(), SftpError> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode & 0o7777);
        self.session
            .setstat(path.to_string(), attrs)
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(path)))
    }

    /// Read a remote file up to `max_len` bytes. Fails with
    /// [`SftpError::LimitExceeded`] if the file is larger than `max_len`.
    pub async fn read_file(&self, path: &str, max_len: usize) -> Result<Vec<u8>, SftpError> {
        let handle = self
            .session
            .open(path.to_string(), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?
            .handle;
        let chunk = self.effective_download_chunk.max(1) as u64;
        let max_u64 = max_len as u64;
        let mut offset = 0u64;
        let mut out = Vec::new();
        let mut read_result: Result<(), SftpError> = Ok(());
        loop {
            if offset > max_u64 {
                read_result = Err(SftpError::LimitExceeded(format!(
                    "{path}: file exceeds maximum size of {max_len} bytes"
                )));
                break;
            }
            let remaining = max_u64.saturating_sub(offset);
            let probe = if remaining == 0 {
                1
            } else {
                remaining.saturating_add(1)
            };
            let len = probe.min(chunk).min(u32::MAX as u64).max(1) as u32;
            match self.session.read(handle.clone(), offset, len).await {
                Ok(data) => {
                    if data.data.is_empty() {
                        break;
                    }
                    if out.len() as u64 + data.data.len() as u64 > max_u64 {
                        read_result = Err(SftpError::LimitExceeded(format!(
                            "{path}: file exceeds maximum size of {max_len} bytes"
                        )));
                        break;
                    }
                    offset += data.data.len() as u64;
                    out.extend_from_slice(&data.data);
                }
                Err(SftpLibError::Status(status)) if status.status_code == StatusCode::Eof => {
                    break;
                }
                Err(e) => {
                    read_result = Err(SftpError::from_sftp(e, Some(path)));
                    break;
                }
            }
        }
        let close_res = self
            .session
            .close(handle)
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)));
        match read_result {
            Ok(()) => {
                close_res?;
                Ok(out)
            }
            Err(e) => {
                let _ = close_res;
                Err(e)
            }
        }
    }

    /// Read a remote file up to `max_len` bytes, stopping successfully once
    /// the limit is reached (unlike [`Self::read_file`] which fails when the
    /// file is larger). Used by the built-in editor to preview oversized files.
    pub async fn read_file_prefix(&self, path: &str, max_len: usize) -> Result<Vec<u8>, SftpError> {
        if max_len == 0 {
            return Ok(Vec::new());
        }
        let handle = self
            .session
            .open(path.to_string(), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?
            .handle;
        let chunk = self.effective_download_chunk.max(1) as usize;
        let mut offset = 0u64;
        let mut out: Vec<u8> = Vec::new();
        let mut read_result: Result<(), SftpError> = Ok(());
        loop {
            if out.len() >= max_len {
                break;
            }
            let remaining = max_len - out.len();
            let len = remaining.min(chunk).min(u32::MAX as usize).max(1) as u32;
            match self.session.read(handle.clone(), offset, len).await {
                Ok(data) => {
                    if data.data.is_empty() {
                        break;
                    }
                    offset += data.data.len() as u64;
                    out.extend_from_slice(&data.data);
                }
                Err(SftpLibError::Status(status)) if status.status_code == StatusCode::Eof => {
                    break;
                }
                Err(e) => {
                    read_result = Err(SftpError::from_sftp(e, Some(path)));
                    break;
                }
            }
        }
        let close_res = self
            .session
            .close(handle)
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)));
        match read_result {
            Ok(()) => {
                close_res?;
                Ok(out)
            }
            Err(e) => {
                let _ = close_res;
                Err(e)
            }
        }
    }

    /// Compute a streaming checksum of a remote regular file without
    /// downloading it to local disk. Reads are pipelined using the negotiated
    /// chunk size and in-flight limit, and chunks are hashed in file order.
    pub async fn checksum_file(
        &self,
        path: &str,
        algorithm: ChecksumAlgorithm,
    ) -> Result<String, SftpError> {
        let meta = self.metadata(path).await?;
        if meta.kind != EntryKind::File {
            return Err(SftpError::Transfer(format!("{path}: not a regular file")));
        }
        let total = meta.size;
        let mut hasher = ChecksumHasher::new(algorithm);
        if total == 0 {
            return Ok(hasher.finalize_hex());
        }
        let handle = self
            .session
            .open(path.to_string(), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?
            .handle;
        let result: Result<(), SftpError> = async {
            let chunk_size = self.effective_download_chunk.max(1) as u64;
            let max_in_flight = self.effective_max_in_flight.max(1);
            let session = &self.session;
            let mut next_request = 0u64;
            let mut extra_requests: VecDeque<(u64, u32)> = VecDeque::new();
            let mut inflight = FuturesUnordered::new();
            let mut buffered: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
            let mut consumed = 0u64;

            loop {
                while inflight.len() < max_in_flight {
                    let (off, len) = if let Some(req) = extra_requests.pop_front() {
                        req
                    } else if next_request < total {
                        let remaining = total - next_request;
                        let len = chunk_size.min(remaining).min(u32::MAX as u64) as u32;
                        if len == 0 {
                            break;
                        }
                        let off = next_request;
                        next_request += len as u64;
                        (off, len)
                    } else {
                        break;
                    };
                    let h = handle.clone();
                    inflight.push(async move {
                        let result = session.read(h, off, len).await;
                        (off, len, result)
                    });
                }

                if inflight.is_empty() {
                    if consumed >= total {
                        break;
                    }
                    return Err(SftpError::Transfer(format!(
                        "{path}: checksum read stalled at offset {consumed} of {total}"
                    )));
                }

                let (req_off, req_len, read_result) =
                    inflight.next().await.expect("inflight is non-empty");
                match read_result {
                    Ok(data) => {
                        let bytes = data.data;
                        if bytes.is_empty() {
                            return Err(SftpError::Transfer(format!(
                                "{path}: remote file truncated at offset {req_off}"
                            )));
                        }
                        let got = bytes.len().min(req_len as usize);
                        if got < req_len as usize {
                            extra_requests
                                .push_back((req_off + got as u64, (req_len as usize - got) as u32));
                        }
                        if got > 0 {
                            buffered.insert(req_off, bytes[..got].to_vec());
                        }
                        while let Some(chunk) = buffered.remove(&consumed) {
                            if chunk.is_empty() {
                                continue;
                            }
                            hasher.update(&chunk);
                            consumed += chunk.len() as u64;
                        }
                    }
                    Err(SftpLibError::Status(status)) if status.status_code == StatusCode::Eof => {
                        return Err(SftpError::Transfer(format!(
                            "{path}: remote file truncated at offset {req_off}"
                        )));
                    }
                    Err(e) => return Err(SftpError::from_sftp(e, Some(path))),
                }
            }

            if consumed != total {
                return Err(SftpError::Transfer(format!(
                    "{path}: checksum ended at {consumed} of {total} bytes"
                )));
            }
            Ok(())
        }
        .await;

        let close_result = self
            .session
            .close(handle)
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(path)));
        match result {
            Ok(()) => {
                close_result?;
                Ok(hasher.finalize_hex())
            }
            Err(err) => {
                let _ = close_result;
                Err(err)
            }
        }
    }

    /// Write `data` to a remote file (create/truncate), pipelining chunks and
    /// fsyncing when the server supports `fsync@openssh.com`.
    pub async fn write_file(
        &self,
        path: &str,
        data: &[u8],
        mode: Option<u32>,
    ) -> Result<(), SftpError> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = mode.map(|m| m & 0o7777);
        let handle = self
            .session
            .open(
                path.to_string(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
                attrs,
            )
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(path)))?
            .handle;

        let chunk_size = self.effective_upload_chunk.max(1);
        let max_in_flight = self.effective_max_in_flight.max(1);
        let session = &self.session;
        let supports_fsync = self.capabilities.fsync;
        let write_result: Result<(), SftpError> = async {
            let mut inflight = FuturesUnordered::new();
            let mut offset = 0u64;
            for chunk in data.chunks(chunk_size) {
                let handle_clone = handle.clone();
                let len = chunk.len();
                let buf = chunk.to_vec();
                let off = offset;
                inflight.push(async move {
                    let result = session.write(handle_clone, off, buf).await;
                    (result, len)
                });
                offset += len as u64;
                if inflight.len() >= max_in_flight
                    && let Some((result, _)) = inflight.next().await
                    && let Err(e) = result
                {
                    return Err(SftpError::from_sftp(e, Some(path)));
                }
            }
            while let Some((result, _)) = inflight.next().await {
                if let Err(e) = result {
                    return Err(SftpError::from_sftp(e, Some(path)));
                }
            }
            if supports_fsync {
                session
                    .fsync(handle.clone())
                    .await
                    .map_err(|e| SftpError::from_sftp(e, Some(path)))?;
            }
            Ok(())
        }
        .await;
        let close_res = self
            .session
            .close(handle)
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(path)));
        let result = match write_result {
            Ok(()) => close_res,
            Err(e) => {
                let _ = close_res;
                Err(e)
            }
        };
        if result.is_ok()
            && let Some(m) = mode
        {
            // Some servers ignore attributes passed to OPEN; apply mode best-effort.
            let _ = self.set_permissions(path, m).await;
        }
        result
    }

    /// Stream a remote regular file to `local_path` using the negotiated
    /// pipelined chunk size (no resume journal, always starts from offset 0).
    /// Missing local parent directories are created. Returns the byte count.
    pub async fn download_file_to(
        &self,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<u64, SftpError> {
        let meta = self.metadata(remote_path).await?;
        if meta.kind != EntryKind::File {
            return Err(SftpError::Transfer(format!(
                "{remote_path}: not a regular file"
            )));
        }
        let size = meta.size;
        let local_display = local_path.to_string_lossy().into_owned();
        if let Some(parent) = local_path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| SftpError::from_io(Some(&local_display), e))?;
        }
        let handle = self
            .session
            .open(
                remote_path.to_string(),
                OpenFlags::READ,
                FileAttributes::empty(),
            )
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(remote_path)))?
            .handle;
        let mut file = match tokio::fs::File::create(local_path).await {
            Ok(f) => f,
            Err(e) => {
                let _ = self.session.close(handle).await;
                return Err(SftpError::from_io(Some(&local_display), e));
            }
        };
        let cancel = CancellationToken::new();
        let pump_result = pump_download(
            &self.session,
            handle.clone(),
            &mut file,
            &local_display,
            remote_path,
            size,
            0,
            self.effective_download_chunk,
            self.effective_max_in_flight,
            None,
            &cancel,
            None,
            |_| {},
        )
        .await;
        let flush_result = match &pump_result {
            Ok(()) => file
                .flush()
                .await
                .map_err(|e| SftpError::from_io(Some(&local_display), e)),
            Err(_) => Ok(()),
        };
        drop(file);
        let close_res = self
            .session
            .close(handle)
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(remote_path)));
        match pump_result {
            Ok(()) => {
                flush_result?;
                close_res?;
                Ok(size)
            }
            Err(e) => {
                let _ = close_res;
                let _ = tokio::fs::remove_file(local_path).await;
                Err(match e {
                    PumpError::Cancelled => SftpError::Cancelled,
                    PumpError::SourceChanged(msg) => SftpError::Transfer(msg),
                    PumpError::Sftp(err) => err,
                })
            }
        }
    }

    /// Stream a local file to `remote_path` with the negotiated pipelined chunk
    /// size, creating missing remote parent directories. Returns the byte count.
    pub async fn upload_file_from(
        &self,
        local_path: &Path,
        remote_path: &str,
        mode: Option<u32>,
    ) -> Result<u64, SftpError> {
        let local_display = local_path.to_string_lossy().into_owned();
        let meta = tokio::fs::metadata(local_path)
            .await
            .map_err(|e| SftpError::from_io(Some(&local_display), e))?;
        if !meta.is_file() {
            return Err(SftpError::Transfer(format!(
                "{local_display}: not a regular file"
            )));
        }
        let size = meta.len();
        if let Some(idx) = remote_path.rfind('/') {
            let parent = if idx == 0 { "/" } else { &remote_path[..idx] };
            self.mkdir_all(parent).await?;
        }
        let mut attrs = FileAttributes::empty();
        attrs.permissions = mode.map(|m| m & 0o7777);
        let handle = self
            .session
            .open(
                remote_path.to_string(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
                attrs,
            )
            .await
            .map_err(|e| SftpError::from_sftp(e, Some(remote_path)))?
            .handle;
        let cancel = CancellationToken::new();
        let pump_result = pump_upload(
            &self.session,
            handle.clone(),
            local_path,
            remote_path,
            size,
            0,
            self.effective_upload_chunk,
            self.effective_max_in_flight,
            None,
            &cancel,
            None,
            |_| {},
        )
        .await;
        let fsync_result = match &pump_result {
            Ok(()) if self.capabilities.fsync => self
                .session
                .fsync(handle.clone())
                .await
                .map(|_| ())
                .map_err(|e| SftpError::from_sftp(e, Some(remote_path))),
            _ => Ok(()),
        };
        let close_res = self
            .session
            .close(handle)
            .await
            .map(|_| ())
            .map_err(|e| SftpError::from_sftp(e, Some(remote_path)));
        let result = match pump_result {
            Ok(()) => fsync_result.and(close_res),
            Err(e) => {
                let _ = close_res;
                Err(match e {
                    PumpError::Cancelled => SftpError::Cancelled,
                    PumpError::SourceChanged(msg) => SftpError::Transfer(msg),
                    PumpError::Sftp(err) => err,
                })
            }
        };
        if result.is_ok()
            && let Some(m) = mode
        {
            let _ = self.set_permissions(remote_path, m).await;
        }
        result.map(|_| size)
    }
}

/// Join a remote POSIX directory and a single component.
pub(crate) fn join_remote(dir: &str, name: &str) -> String {
    if name.is_empty() {
        return dir.to_string();
    }
    if dir.is_empty() {
        return name.to_string();
    }
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Last component of a remote POSIX path.
pub(crate) fn remote_file_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
}

/// Remote parent directory of a POSIX path (without trailing slash, except root).
pub(crate) fn remote_parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
        None => String::new(),
    }
}

fn classify_kind(attrs: &FileAttributes, longname: &str, _name: &str) -> (EntryKind, bool) {
    let type_bits = attrs.permissions.map(|p| p & 0o170000).unwrap_or(0);
    let attr_kind = if type_bits != 0 {
        Some(match attrs.file_type() {
            russh_sftp::protocol::FileType::Dir => EntryKind::Dir,
            russh_sftp::protocol::FileType::File => EntryKind::File,
            russh_sftp::protocol::FileType::Symlink => EntryKind::Symlink,
            russh_sftp::protocol::FileType::Other => EntryKind::Other,
        })
    } else {
        None
    };
    let long_kind = longname.chars().next().and_then(|c| match c {
        'd' => Some(EntryKind::Dir),
        '-' => Some(EntryKind::File),
        'l' => Some(EntryKind::Symlink),
        _ => None,
    });
    let mut kind = attr_kind.or(long_kind).unwrap_or(EntryKind::Other);
    let is_symlink = kind == EntryKind::Symlink || longname.starts_with('l');
    if is_symlink {
        kind = EntryKind::Symlink;
    }
    (kind, is_symlink)
}

fn meta_from_attrs(path: &str, attrs: &FileAttributes) -> FileMeta {
    let (kind, is_symlink) = classify_kind(attrs, "", "");
    FileMeta {
        path: path.to_string(),
        kind,
        size: attrs.size.unwrap_or(0),
        modified: attrs.modified().ok(),
        mode: attrs.permissions.map(|p| p & 0o7777),
        is_symlink,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_contract() {
        let c = SftpConfig::default();
        assert_eq!(c.chunk_size, 32 * 1024);
        assert_eq!(c.max_in_flight, 16);
        assert_eq!(c.parallel_files, 3);
        assert_eq!(c.resume_threshold, 100 * 1024);
        assert_eq!(
            c.retries,
            vec![
                Duration::from_secs(1),
                Duration::from_secs(3),
                Duration::from_secs(10)
            ]
        );
    }

    #[test]
    fn remote_path_helpers() {
        assert_eq!(join_remote("/a", "b"), "/a/b");
        assert_eq!(join_remote("/a/", "b"), "/a/b");
        assert_eq!(join_remote("", "b"), "b");
        assert_eq!(join_remote("/", "b"), "/b");
        assert_eq!(join_remote("/a", ""), "/a");
        assert_eq!(remote_file_name("/a/b.txt"), "b.txt");
        assert_eq!(remote_file_name("/a/b/"), "b");
        assert_eq!(remote_file_name("/"), "");
        assert_eq!(remote_parent("/a/b.txt"), "/a");
        assert_eq!(remote_parent("/b.txt"), "/");
        assert_eq!(remote_parent("rel/b.txt"), "rel");
    }

    #[test]
    fn kind_classification_from_attrs_and_longname() {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(0o100644);
        let (k, s) = classify_kind(&attrs, "-rw-r--r-- 1 u g 3 Jan 1 00:00 f", "f");
        assert_eq!(k, EntryKind::File);
        assert!(!s);

        attrs.permissions = Some(0o120777);
        let (k, s) = classify_kind(&attrs, "lrwxrwxrwx 1 u g 3 Jan 1 00:00 l", "l");
        assert_eq!(k, EntryKind::Symlink);
        assert!(s);

        // Attributes without type bits fall back to longname.
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(0o644);
        let (k, s) = classify_kind(&attrs, "drwxr-xr-x 1 u g 3 Jan 1 00:00 d", "d");
        assert_eq!(k, EntryKind::Dir);
        assert!(!s);
        let (k, s) = classify_kind(&attrs, "lrwxrwxrwx 1 u g 3 Jan 1 00:00 l", "l");
        assert_eq!(k, EntryKind::Symlink);
        assert!(s);

        // Missing permissions entirely but longname says symlink.
        let attrs = FileAttributes::empty();
        let (k, s) = classify_kind(&attrs, "lrwxrwxrwx 1 u g 3 Jan 1 00:00 l", "l");
        assert_eq!(k, EntryKind::Symlink);
        assert!(s);
    }
}
