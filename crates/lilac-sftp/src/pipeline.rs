//! Chunked, pipelined file pumps shared by the upload and download engine.
//!
//! Both pumps keep up to `max_in_flight` SFTP requests outstanding using
//! `FuturesUnordered`, handle out-of-order completions with contiguous-offset
//! accounting, and tolerate short reads.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use russh_sftp::client::RawSftpSession;
use russh_sftp::client::error::Error as SftpLibError;
use russh_sftp::protocol::{SftpHandle, StatusCode};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio_util::sync::CancellationToken;

use crate::error::SftpError;
use crate::journal::JournalWriter;
use crate::speed::RateLimiter;

/// Internal error from a single transfer attempt.
#[derive(Debug)]
pub(crate) enum PumpError {
    /// The cancellation token fired.
    Cancelled,
    /// The source file changed while it was being transferred.
    SourceChanged(String),
    /// Any other SFTP / local I/O failure.
    Sftp(SftpError),
}

impl From<SftpError> for PumpError {
    fn from(value: SftpError) -> Self {
        Self::Sftp(value)
    }
}

/// Upload `total_size` bytes from a local file at `start_offset` to an open
/// remote handle. `on_progress` receives contiguous acknowledged offsets.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn pump_upload(
    session: &RawSftpSession,
    handle: SftpHandle,
    local_path: &Path,
    remote_display: &str,
    total_size: u64,
    start_offset: u64,
    chunk_size: usize,
    max_in_flight: usize,
    limiter: Option<&RateLimiter>,
    cancel: &CancellationToken,
    mut journal: Option<&mut JournalWriter>,
    mut on_progress: impl FnMut(u64),
) -> Result<(), PumpError> {
    if start_offset >= total_size {
        return Ok(());
    }
    let local_display = local_path.to_string_lossy().into_owned();
    let mut file = tokio::fs::File::open(local_path)
        .await
        .map_err(|e| PumpError::Sftp(SftpError::from_io(Some(&local_display), e)))?;
    file.seek(SeekFrom::Start(start_offset))
        .await
        .map_err(|e| PumpError::Sftp(SftpError::from_io(Some(&local_display), e)))?;

    let chunk_size = chunk_size.max(1) as u64;
    let max_in_flight = max_in_flight.max(1);
    let mut next_offset = start_offset;
    let mut acked_offset = start_offset;
    let mut completed: BTreeMap<u64, u64> = BTreeMap::new();
    let mut inflight = FuturesUnordered::new();

    loop {
        while inflight.len() < max_in_flight && next_offset < total_size {
            if cancel.is_cancelled() {
                return Err(PumpError::Cancelled);
            }
            let want = (total_size - next_offset).min(chunk_size) as usize;
            if let Some(limiter) = limiter {
                limiter
                    .acquire(want as u64, cancel)
                    .await
                    .map_err(|_| PumpError::Cancelled)?;
            }
            let mut buf = vec![0u8; want];
            let mut filled = 0usize;
            while filled < want {
                let n = file
                    .read(&mut buf[filled..])
                    .await
                    .map_err(|e| PumpError::Sftp(SftpError::from_io(Some(&local_display), e)))?;
                if n == 0 {
                    return Err(PumpError::SourceChanged(format!(
                        "source file truncated at offset {}",
                        next_offset + filled as u64
                    )));
                }
                filled += n;
            }
            let off = next_offset;
            next_offset += want as u64;
            let h = handle.clone();
            let session_ref = session;
            let len = want as u64;
            inflight.push(async move {
                let result = session_ref.write(h, off, buf).await;
                (off, len, result)
            });
        }

        if inflight.is_empty() {
            if acked_offset == total_size {
                break;
            }
            return Err(PumpError::Sftp(SftpError::Transfer(format!(
                "upload stalled at offset {acked_offset} of {total_size}"
            ))));
        }

        let (off, len, result) = tokio::select! {
            _ = cancel.cancelled() => return Err(PumpError::Cancelled),
            item = inflight.next() => item.expect("inflight is non-empty"),
        };
        if let Err(e) = result {
            return Err(PumpError::Sftp(SftpError::from_sftp(
                e,
                Some(remote_display),
            )));
        }
        completed.insert(off, len);
        let old = acked_offset;
        while let Some(l) = completed.remove(&acked_offset) {
            acked_offset = acked_offset.saturating_add(l);
        }
        if acked_offset > old {
            if let Some(j) = journal.as_mut() {
                j.set_offset(acked_offset);
                if j.should_save() {
                    j.save().await.map_err(PumpError::Sftp)?;
                }
            }
            on_progress(acked_offset);
        }
    }
    Ok(())
}

/// Download `total_size` bytes from an open remote handle starting at
/// `start_offset`, writing sequentially into `local_file`. `on_progress`
/// receives contiguous written offsets.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn pump_download(
    session: &RawSftpSession,
    handle: SftpHandle,
    local_file: &mut tokio::fs::File,
    local_display: &str,
    remote_display: &str,
    total_size: u64,
    start_offset: u64,
    chunk_size: usize,
    max_in_flight: usize,
    limiter: Option<&RateLimiter>,
    cancel: &CancellationToken,
    mut journal: Option<&mut JournalWriter>,
    mut on_progress: impl FnMut(u64),
) -> Result<(), PumpError> {
    if start_offset >= total_size {
        return Ok(());
    }
    let chunk_size = chunk_size.max(1) as u64;
    let max_in_flight = max_in_flight.max(1);
    let mut next_request = start_offset;
    let mut extra_requests: VecDeque<(u64, u32)> = VecDeque::new();
    let mut inflight = FuturesUnordered::new();
    let mut buffered: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let mut written = start_offset;

    loop {
        while inflight.len() < max_in_flight {
            let (off, len) = if let Some(req) = extra_requests.pop_front() {
                req
            } else if next_request < total_size {
                let remaining = total_size - next_request;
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
            if cancel.is_cancelled() {
                return Err(PumpError::Cancelled);
            }
            if let Some(limiter) = limiter {
                limiter
                    .acquire(len as u64, cancel)
                    .await
                    .map_err(|_| PumpError::Cancelled)?;
            }
            let h = handle.clone();
            let session_ref = session;
            inflight.push(async move {
                let result = session_ref.read(h, off, len).await;
                (off, len, result)
            });
        }

        if inflight.is_empty() {
            if written >= total_size {
                break;
            }
            return Err(PumpError::Sftp(SftpError::Transfer(format!(
                "download stalled at offset {written} of {total_size}"
            ))));
        }

        let (req_off, req_len, result) = tokio::select! {
            _ = cancel.cancelled() => return Err(PumpError::Cancelled),
            item = inflight.next() => item.expect("inflight is non-empty"),
        };
        match result {
            Ok(data) => {
                let bytes = data.data;
                if bytes.is_empty() {
                    return Err(PumpError::SourceChanged(format!(
                        "remote file truncated at offset {req_off}"
                    )));
                }
                let got = bytes.len().min(req_len as usize);
                if got < req_len as usize {
                    let missing = (req_len as usize - got) as u32;
                    extra_requests.push_back((req_off + got as u64, missing));
                }
                if got > 0 {
                    buffered.insert(req_off, bytes[..got].to_vec());
                }
                let old = written;
                while let Some(chunk) = buffered.remove(&written) {
                    if chunk.is_empty() {
                        continue;
                    }
                    local_file
                        .write_all(&chunk)
                        .await
                        .map_err(|e| PumpError::Sftp(SftpError::from_io(Some(local_display), e)))?;
                    written += chunk.len() as u64;
                }
                if written > old {
                    if let Some(j) = journal.as_mut() {
                        j.set_offset(written);
                        if j.should_save() {
                            local_file.sync_data().await.map_err(|e| {
                                PumpError::Sftp(SftpError::from_io(Some(local_display), e))
                            })?;
                            j.save().await.map_err(PumpError::Sftp)?;
                        }
                    }
                    on_progress(written);
                }
            }
            Err(SftpLibError::Status(status)) if status.status_code == StatusCode::Eof => {
                return Err(PumpError::SourceChanged(format!(
                    "remote file truncated at offset {req_off}"
                )));
            }
            Err(e) => {
                return Err(PumpError::Sftp(SftpError::from_sftp(
                    e,
                    Some(remote_display),
                )));
            }
        }
    }

    if written != total_size {
        return Err(PumpError::Sftp(SftpError::Transfer(format!(
            "download ended at {written} of {total_size} bytes"
        ))));
    }
    Ok(())
}
