//! # lilac-sftp
//!
//! Production-oriented SFTP client and transfer engine for Lilac, built on
//! `russh-sftp 4.0` (SFTP v3, byte handles `SftpHandle`, pipelined reads/writes
//! and OpenSSH extensions `limits@openssh.com`, `posix-rename@openssh.com`,
//! `fsync@openssh.com`).
//!
//! The crate is UI-agnostic and works on any `AsyncRead + AsyncWrite` stream
//! (an SSH SFTP subsystem channel or an in-process duplex stream). All transfer
//! work runs inside Tokio tasks; queue operations only take short locks.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::sync::Arc;
//! use lilac_sftp::{SftpClient, SftpConfig, TransferManager, TransferRequest};
//!
//! # async fn demo(stream: tokio::io::DuplexStream) -> Result<(), lilac_sftp::SftpError> {
//! let client = Arc::new(SftpClient::new(stream, SftpConfig::default()).await?);
//! let manager = TransferManager::new(client);
//! let mut events = manager.subscribe();
//!
//! let request = TransferRequest::upload(["/local/file.bin"], "/remote/dir");
//! let id = manager.enqueue(request)?;
//! // UI: drain `events.recv().await` or poll `manager.snapshot()`.
//! # let _ = (id, &mut events);
//! # Ok(())
//! # }
//! ```

mod checksum;
mod client;
mod error;
mod journal;
mod pipeline;
mod speed;
mod transfer;

pub use checksum::{ChecksumAlgorithm, ChecksumHasher};
pub use client::{
    EntryKind, FileMeta, ServerCapabilities, ServerLimits, SftpClient, SftpConfig, SftpEntry,
};
pub use error::SftpError;
pub use speed::RateLimiter;
pub use transfer::{
    BatchResult, ConflictDecision, ConflictInfo, ConflictPolicy, ConflictResolver, FileId,
    FileState, FileTransferView, TransferDestination, TransferDirection, TransferEvent,
    TransferFailure, TransferId, TransferManager, TransferRequest, TransferSource, TransferState,
    TransferView,
};

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, SftpError>;
