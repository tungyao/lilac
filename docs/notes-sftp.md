# lilac-sftp implementation notes

## Why `RawSftpSession` instead of `SftpSession`

`russh-sftp 4.0.0`'s high-level `SftpSession` hides its negotiated features and
limits (private fields, no getters), and `File` owns the pipeline internally.
The transfer contract requires:

- knowing whether `limits@openssh.com` was negotiated and bounding chunk size /
  in-flight requests by the server's `max_packet_len`, `max_read_len`,
  `max_write_len`, `max_open_handles`;
- detecting `posix-rename@openssh.com` and `fsync@openssh.com`;
- explicit offset-based pipelining with `SftpHandle` byte handles.

`SftpClient` therefore wraps `russh_sftp::client::RawSftpSession` (public API of
the same crate) and implements the high-level helpers itself. It performs the
same handshake (`init`, then `limits` if advertised and `set_limits`) and
exposes the negotiated capabilities via `SftpClient::capabilities()`.

## Public API summary (for UI integration)

```rust
SftpClient::new(stream, SftpConfig) -> Result<Self>
SftpConfig { chunk_size, max_in_flight, parallel_files, resume_threshold, journal_dir, retries }
SftpClient::{
    capabilities, config,
    effective_upload_chunk_size, effective_download_chunk_size,
    effective_max_in_flight, effective_parallel_files,
    close,
    list_dir, metadata, symlink_metadata, realpath,
    mkdir, mkdir_all, remove_file, remove_dir, rename, set_permissions,
    read_file, write_file,
}
SftpEntry { name, path, kind, size, modified, mode, is_symlink }
FileMeta  { path, kind, size, modified, mode, is_symlink }
EntryKind { File, Dir, Symlink, Other }
ServerCapabilities { limits: Option<ServerLimits>, posix_rename, fsync }
ServerLimits { max_packet_len, max_read_len, max_write_len, max_open_handles }

TransferManager::new(Arc<SftpClient>)
TransferManager::{
    client, subscribe -> broadcast::Receiver<TransferEvent>,
    enqueue(TransferRequest) -> Result<TransferId>,
    cancel(&TransferId), cancel_all(),
    snapshot() -> Vec<TransferView>, clear_finished(),
    wait_for_finish(&TransferId) -> Option<BatchResult>,
}
TransferRequest {
    id, direction, sources: Vec<TransferSource>, destination: TransferDestination,
    conflict_policy, conflict_resolver, endpoint_fingerprint,
    preserve_permissions, preserve_mtime,
}
// Constructors / builders:
TransferRequest::upload(local_paths, remote_dir)
TransferRequest::download(remote_paths, local_dir)
    .with_id(...).with_conflict_policy(...).with_conflict_resolver(...)
    .with_endpoint_fingerprint(...).with_preserve_permissions(...).with_preserve_mtime(...)
TransferSource { Local(PathBuf), Remote(String) }
TransferDestination { Local(PathBuf), Remote(String) }
ConflictPolicy { Ask, Overwrite, Skip, Rename, Resume }   // Default = Ask
ConflictDecision { Overwrite, Skip, Rename, Resume }
trait ConflictResolver { fn resolve(&self, ConflictInfo) -> Pin<Box<dyn Future<Output = ConflictDecision> + Send + '_>> }
// Blanket impl exists for closures: |info: ConflictInfo| async move { ... }
TransferEvent::{BatchStarted, FileStarted, Progress, FileFinished, FileFailed, BatchFinished}
TransferView / FileTransferView / TransferState / FileState / BatchResult / TransferFailure
SftpError (typed errors + is_retryable/is_cancelled/is_not_found/is_permission_denied/is_connection_lost)
```

## Behaviour details

- Default `SftpConfig`: 32 KiB chunks, 16 in-flight requests, 3 parallel files
  (clamped 1..=10, also capped by server open-handle limit), 100 KiB resume
  threshold, retries `[1s, 3s, 10s]`.
- Upload directory copies the source directory itself under the remote
  destination (`local/tree -> dest/tree/...`); download mirrors that.
- Symlinks are skipped during recursive traversal (and explicit symlink sources
  are skipped), never followed.
- Files `>= resume_threshold` use `<target>.filepart` plus an fsync-ed JSON
  journal in `journal_dir`, keyed by direction/source/target. Journals store
  size, source mtime (secs+nanos for local, secs for remote), mode, target,
  partial path, endpoint fingerprint and contiguous offset.
- Resume requires a matching journal + existing partial; source size/mtime or
  endpoint fingerprint changes restart from offset 0. The resume offset is the
  safe contiguous prefix (`min(journal.offset, partial_size)`); on cancel/error
  the upload partial is truncated best-effort to the journal offset.
- Completion is atomic via `posix-rename@openssh.com` when available, with a
  remove+rename fallback; downloads rename locally after fsync. `fsync` is used
  before close when the extension is advertised.
- Non-resumable files write directly and are removed on failure/cancel.
- Retryable errors (`ConnectionLost`, `Timeout`) resume remaining file work per
  the configured backoff list. Other errors fail immediately.
- `ConflictPolicy::Ask` without a resolver defaults to skipping an existing
  final destination; with no final destination a valid partial is still
  auto-resumed.
- Progress `transferred` values are monotonic per file within a batch and
  throttled to ~30 ms updates plus forced final progress. Speed uses a 2-second
  sliding window; ETA is `None` until speed is known and `Some(0)` when done.

## Tests

Run:

```
CARGO_TARGET_DIR=/tmp/opencode/target-sftp cargo test -p lilac-sftp
CARGO_TARGET_DIR=/tmp/opencode/target-sftp cargo check -p lilac-sftp --target x86_64-pc-windows-gnu
```

- Unit tests: config defaults, path helpers, kind/longname classification,
  error mapping/retry classification, speed/ETA, journal roundtrip and path
  hashing, request validation and filepart naming.
- Integration tests use an in-process `russh_sftp::server` filesystem handler
  over `tokio::io::duplex` (short reads, delays, limits, posix-rename/fsync
  toggles, connection-loss injection, stats). Plus one `#[cfg(unix)]` test that
  spawns `/usr/lib/openssh/sftp-server` if present.

## Limitations / possible follow-ups

- No SFTP-level reconnect factory: the caller supplies/opens the stream (as per
  contract). Retries resume over the same session; reconnect logic belongs to
  the SSH connection layer / UI.
- No server-side tar streaming for many tiny files; no pause/resume control
  beyond cancel + re-enqueue; no recursive permissions chmod API beyond
  `SftpClient::set_permissions`.
- `TransferRequest` uses typed `TransferSource`/`TransferDestination` enums
  rather than raw `Vec<PathBuf>`/`String` to keep remote POSIX paths separate
  from local platform paths.
