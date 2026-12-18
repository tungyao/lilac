//! Transfer queue, batch planning, conflict handling, resume journaling and
//! progress reporting.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle};
use tokio::io::{AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::client::{EntryKind, SftpClient, join_remote, remote_file_name, remote_parent};
use crate::error::SftpError;
use crate::journal::{
    JOURNAL_VERSION, JournalRecord, JournalWriter, delete_journal, journal_path, load_journal,
    mtime_parts,
};
use crate::pipeline::{PumpError, pump_download, pump_upload};
use crate::speed::{RateLimiter, SpeedMeter, eta_secs};

/// Direction of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TransferDirection {
    /// Local source(s) to a remote destination directory.
    Upload,
    /// Remote source(s) to a local destination directory.
    Download,
}

impl TransferDirection {
    /// Stable string used in journals.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Download => "download",
        }
    }
}

/// Unique identifier of a transfer batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TransferId(pub Uuid);

impl TransferId {
    /// Generate a fresh random transfer id.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TransferId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Identifier of a single file inside a transfer batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub u64);

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A source file or directory to transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferSource {
    /// Local filesystem path (upload source).
    Local(PathBuf),
    /// Remote POSIX path (download source).
    Remote(String),
}

/// Destination directory of a transfer batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferDestination {
    /// Local destination directory (download).
    Local(PathBuf),
    /// Remote destination directory (upload).
    Remote(String),
}

/// Policy applied when the final destination file already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    /// Invoke [`ConflictResolver`]; without a resolver defaults to skipping an
    /// existing final file (but still resumes a valid `.filepart` when the
    /// final destination does not exist).
    #[default]
    Ask,
    /// Overwrite the destination (restart from offset 0 on the first attempt).
    Overwrite,
    /// Skip the file when the destination exists.
    Skip,
    /// Transfer under a unique `name (n)` destination instead.
    Rename,
    /// Resume from a valid `.filepart` (if any), otherwise restart from 0.
    Resume,
}

/// Decision returned by a [`ConflictResolver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictDecision {
    /// Overwrite the existing destination.
    Overwrite,
    /// Skip this file.
    Skip,
    /// Pick a unique destination name.
    Rename,
    /// Resume a valid partial file (or restart from 0 if none is valid).
    Resume,
}

/// Information supplied to a conflict callback.
#[derive(Debug, Clone)]
pub struct ConflictInfo {
    /// Batch id.
    pub request_id: TransferId,
    /// Direction of the transfer.
    pub direction: TransferDirection,
    /// Source path display string.
    pub source: String,
    /// Destination path display string.
    pub target: String,
    /// Size of the existing destination file, if it is a regular file.
    pub existing_size: Option<u64>,
    /// Whether a `.filepart` exists for this transfer.
    pub partial_exists: bool,
    /// Size of the `.filepart`, when present.
    pub resume_offset: Option<u64>,
    /// Size of the source file.
    pub source_size: u64,
}

/// Asynchronous callback used by [`ConflictPolicy::Ask`].
pub trait ConflictResolver: Send + Sync {
    /// Resolve a destination conflict.
    fn resolve<'a>(
        &'a self,
        info: ConflictInfo,
    ) -> Pin<Box<dyn Future<Output = ConflictDecision> + Send + 'a>>;
}

impl<F, Fut> ConflictResolver for F
where
    F: Fn(ConflictInfo) -> Fut + Send + Sync,
    Fut: Future<Output = ConflictDecision> + Send + 'static,
{
    fn resolve<'a>(
        &'a self,
        info: ConflictInfo,
    ) -> Pin<Box<dyn Future<Output = ConflictDecision> + Send + 'a>> {
        let fut: Pin<Box<dyn Future<Output = ConflictDecision> + Send + 'a>> = Box::pin(self(info));
        fut
    }
}

/// A transfer batch request.
#[derive(Clone)]
pub struct TransferRequest {
    /// Unique batch id. Create with [`TransferId::new`] or via constructors.
    pub id: TransferId,
    /// Upload or download.
    pub direction: TransferDirection,
    /// Files/directories to transfer. Upload requires [`TransferSource::Local`],
    /// download requires [`TransferSource::Remote`].
    pub sources: Vec<TransferSource>,
    /// Destination directory. Upload requires [`TransferDestination::Remote`],
    /// download requires [`TransferDestination::Local`].
    pub destination: TransferDestination,
    /// Destination conflict policy.
    pub conflict_policy: ConflictPolicy,
    /// Async conflict callback used with [`ConflictPolicy::Ask`].
    pub conflict_resolver: Option<Arc<dyn ConflictResolver>>,
    /// Optional endpoint fingerprint (host key / host:port) stored in the
    /// resume journal; a mismatch forces a fresh transfer.
    pub endpoint_fingerprint: Option<String>,
    /// Preserve POSIX permission bits across the transfer (best effort).
    pub preserve_permissions: bool,
    /// Preserve modification times across the transfer (best effort).
    pub preserve_mtime: bool,
}

impl fmt::Debug for TransferRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransferRequest")
            .field("id", &self.id)
            .field("direction", &self.direction)
            .field("sources", &self.sources)
            .field("destination", &self.destination)
            .field("conflict_policy", &self.conflict_policy)
            .field("has_resolver", &self.conflict_resolver.is_some())
            .field("endpoint_fingerprint", &self.endpoint_fingerprint)
            .field("preserve_permissions", &self.preserve_permissions)
            .field("preserve_mtime", &self.preserve_mtime)
            .finish()
    }
}

impl TransferRequest {
    /// Construct an upload request (local files/directories -> remote directory).
    pub fn upload<P: Into<PathBuf>>(
        sources: impl IntoIterator<Item = P>,
        remote_dir: impl Into<String>,
    ) -> Self {
        Self::new(
            TransferDirection::Upload,
            sources
                .into_iter()
                .map(|p| TransferSource::Local(p.into()))
                .collect(),
            TransferDestination::Remote(remote_dir.into()),
        )
    }

    /// Construct a download request (remote paths -> local directory).
    pub fn download<S: Into<String>>(
        sources: impl IntoIterator<Item = S>,
        local_dir: impl Into<PathBuf>,
    ) -> Self {
        Self::new(
            TransferDirection::Download,
            sources
                .into_iter()
                .map(|p| TransferSource::Remote(p.into()))
                .collect(),
            TransferDestination::Local(local_dir.into()),
        )
    }

    /// Construct a request with explicit direction, sources and destination.
    pub fn new(
        direction: TransferDirection,
        sources: Vec<TransferSource>,
        destination: TransferDestination,
    ) -> Self {
        Self {
            id: TransferId::new(),
            direction,
            sources,
            destination,
            conflict_policy: ConflictPolicy::default(),
            conflict_resolver: None,
            endpoint_fingerprint: None,
            preserve_permissions: true,
            preserve_mtime: true,
        }
    }

    /// Override the batch id.
    pub fn with_id(mut self, id: TransferId) -> Self {
        self.id = id;
        self
    }

    /// Set the conflict policy.
    pub fn with_conflict_policy(mut self, policy: ConflictPolicy) -> Self {
        self.conflict_policy = policy;
        self
    }

    /// Set the asynchronous conflict resolver callback.
    pub fn with_conflict_resolver(mut self, resolver: Arc<dyn ConflictResolver>) -> Self {
        self.conflict_resolver = Some(resolver);
        self
    }

    /// Set the endpoint fingerprint stored in the resume journal.
    pub fn with_endpoint_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.endpoint_fingerprint = Some(fingerprint.into());
        self
    }

    /// Enable or disable permission preservation.
    pub fn with_preserve_permissions(mut self, preserve: bool) -> Self {
        self.preserve_permissions = preserve;
        self
    }

    /// Enable or disable modification-time preservation.
    pub fn with_preserve_mtime(mut self, preserve: bool) -> Self {
        self.preserve_mtime = preserve;
        self
    }

    fn validate(&self) -> Result<(), SftpError> {
        if self.sources.is_empty() {
            return Err(SftpError::InvalidConfig(
                "transfer request has no sources".into(),
            ));
        }
        match self.direction {
            TransferDirection::Upload => {
                match &self.destination {
                    TransferDestination::Remote(dir) if !dir.is_empty() => {}
                    TransferDestination::Remote(_) => {
                        return Err(SftpError::InvalidConfig(
                            "remote destination directory must not be empty".into(),
                        ));
                    }
                    TransferDestination::Local(_) => {
                        return Err(SftpError::InvalidConfig(
                            "upload destination must be a remote directory".into(),
                        ));
                    }
                }
                for source in &self.sources {
                    if !matches!(source, TransferSource::Local(_)) {
                        return Err(SftpError::InvalidConfig(
                            "upload sources must be local paths".into(),
                        ));
                    }
                }
            }
            TransferDirection::Download => {
                match &self.destination {
                    TransferDestination::Local(dir) if !dir.as_os_str().is_empty() => {}
                    TransferDestination::Local(_) => {
                        return Err(SftpError::InvalidConfig(
                            "local destination directory must not be empty".into(),
                        ));
                    }
                    TransferDestination::Remote(_) => {
                        return Err(SftpError::InvalidConfig(
                            "download destination must be a local directory".into(),
                        ));
                    }
                }
                for source in &self.sources {
                    match source {
                        TransferSource::Remote(path) if !path.is_empty() => {}
                        TransferSource::Remote(_) => {
                            return Err(SftpError::InvalidConfig(
                                "remote source path must not be empty".into(),
                            ));
                        }
                        TransferSource::Local(_) => {
                            return Err(SftpError::InvalidConfig(
                                "download sources must be remote paths".into(),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// State of a transfer batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    /// Waiting in the FIFO queue.
    Queued,
    /// Planning or transferring.
    Running,
    /// Finished with no failures.
    Completed,
    /// Finished with one or more failures.
    Failed,
    /// Cancelled by the caller.
    Cancelled,
}

/// State of one file in a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// Not started.
    Pending,
    /// Transferring.
    Running,
    /// Successfully transferred.
    Completed,
    /// Failed.
    Failed,
    /// Skipped due to conflict policy.
    Skipped,
    /// Cancelled before completion.
    Cancelled,
}

/// Per-file failure record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferFailure {
    /// File id, when the failure belongs to a concrete file.
    pub file_id: Option<FileId>,
    /// Display name / path.
    pub name: String,
    /// Error message.
    pub error: String,
}

/// Aggregate result of a finished batch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BatchResult {
    /// Total files discovered (including failed plan entries).
    pub files_total: usize,
    /// Files transferred successfully.
    pub files_completed: usize,
    /// Files that failed.
    pub files_failed: usize,
    /// Files skipped by conflict policy or symlink rules.
    pub files_skipped: usize,
    /// Planned total bytes.
    pub bytes_total: u64,
    /// Bytes acknowledged/written (including resumed bytes).
    pub bytes_transferred: u64,
    /// Whether the batch was cancelled.
    pub cancelled: bool,
    /// Failure details (file failures and directory-level errors).
    pub errors: Vec<TransferFailure>,
}

impl BatchResult {
    /// True when the batch was not cancelled and had no file or directory errors.
    pub fn is_success(&self) -> bool {
        !self.cancelled && self.files_failed == 0 && self.errors.is_empty()
    }
}

/// Snapshot of one file in the queue.
#[derive(Debug, Clone)]
pub struct FileTransferView {
    /// File id.
    pub file_id: FileId,
    /// Display name.
    pub name: String,
    /// Source path display.
    pub source: String,
    /// Destination path display.
    pub target: String,
    /// Current file state.
    pub state: FileState,
    /// Bytes transferred (monotonic within a batch).
    pub transferred: u64,
    /// Total file size.
    pub total: u64,
    /// Current file throughput estimate in bytes/second.
    pub speed_bps: f64,
    /// Estimated seconds remaining for this file.
    pub eta_secs: Option<u64>,
    /// Error message when failed.
    pub error: Option<String>,
}

/// Snapshot of one transfer batch in the queue.
#[derive(Debug, Clone)]
pub struct TransferView {
    /// Batch id.
    pub id: TransferId,
    /// Direction.
    pub direction: TransferDirection,
    /// Batch state.
    pub state: TransferState,
    /// Total files in the batch.
    pub total_files: usize,
    /// Completed files.
    pub completed_files: usize,
    /// Failed files.
    pub failed_files: usize,
    /// Skipped files.
    pub skipped_files: usize,
    /// Planned total bytes.
    pub total_bytes: u64,
    /// Bytes transferred so far (monotonic within a batch).
    pub transferred_bytes: u64,
    /// Aggregate throughput estimate in bytes/second.
    pub speed_bps: f64,
    /// Estimated seconds remaining for the batch.
    pub eta_secs: Option<u64>,
    /// Per-file views.
    pub files: Vec<FileTransferView>,
    /// Last batch-level error, if any.
    pub error: Option<String>,
    /// Final result once finished.
    pub result: Option<BatchResult>,
}

/// Events emitted by [`TransferManager`].
#[derive(Debug, Clone, PartialEq)]
pub enum TransferEvent {
    /// Batch started (after planning).
    BatchStarted {
        /// Batch id.
        id: TransferId,
        /// Number of files to transfer.
        total_files: usize,
        /// Total bytes planned.
        total_bytes: u64,
    },
    /// A file started transferring.
    FileStarted {
        /// Batch id.
        id: TransferId,
        /// File id.
        file_id: FileId,
        /// Display name.
        name: String,
        /// File size.
        size: u64,
    },
    /// Progress update for a file (monotonic `transferred` per file).
    Progress {
        /// Batch id.
        id: TransferId,
        /// File id.
        file_id: FileId,
        /// Bytes transferred so far.
        transferred: u64,
        /// Total file size.
        total: u64,
        /// Throughput estimate in bytes/second.
        speed_bps: f64,
        /// Estimated seconds remaining.
        eta_secs: Option<u64>,
    },
    /// A file finished successfully.
    FileFinished {
        /// Batch id.
        id: TransferId,
        /// File id.
        file_id: FileId,
        /// Display name.
        name: String,
    },
    /// A file failed.
    FileFailed {
        /// Batch id.
        id: TransferId,
        /// File id.
        file_id: FileId,
        /// Display name.
        name: String,
        /// Error message.
        error: String,
    },
    /// A batch finished.
    BatchFinished {
        /// Batch id.
        id: TransferId,
        /// Aggregate result.
        result: BatchResult,
    },
}

struct QueueState {
    queue: VecDeque<TransferId>,
    batches: HashMap<TransferId, Arc<BatchState>>,
    order: Vec<TransferId>,
    worker_running: bool,
}

#[derive(Default)]
struct EmitState {
    last_emitted: HashMap<FileId, u64>,
    last_emit_at: HashMap<FileId, Instant>,
}

struct BatchState {
    request: TransferRequest,
    cancel: CancellationToken,
    view: Mutex<TransferView>,
    file_indices: Mutex<HashMap<FileId, usize>>,
    batch_speed: Mutex<SpeedMeter>,
    emit_state: Mutex<EmitState>,
    finish_tx: watch::Sender<Option<BatchResult>>,
}

struct ManagerInner {
    client: Arc<SftpClient>,
    events: broadcast::Sender<TransferEvent>,
    state: Mutex<QueueState>,
    next_file_id: AtomicU64,
    /// Shared token-bucket limiter + pause gate for every pump in this manager.
    limiter: Arc<RateLimiter>,
}

impl ManagerInner {
    fn alloc_file_id(&self) -> FileId {
        FileId(self.next_file_id.fetch_add(1, Ordering::Relaxed))
    }

    fn emit(&self, event: TransferEvent) {
        let _ = self.events.send(event);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Manages a FIFO queue of transfer batches over one shared [`SftpClient`].
///
/// Batches run one at a time in FIFO order; files within a batch run in
/// parallel (bounded by `SftpConfig::parallel_files`). All work runs on the
/// current Tokio runtime, never on the caller's UI thread.
#[derive(Clone)]
pub struct TransferManager {
    inner: Arc<ManagerInner>,
}

impl TransferManager {
    /// Create a manager sharing `client`.
    pub fn new(client: Arc<SftpClient>) -> Self {
        let (events, _) = broadcast::channel(4096);
        Self {
            inner: Arc::new(ManagerInner {
                client,
                events,
                state: Mutex::new(QueueState {
                    queue: VecDeque::new(),
                    batches: HashMap::new(),
                    order: Vec::new(),
                    worker_running: false,
                }),
                next_file_id: AtomicU64::new(1),
                limiter: Arc::new(RateLimiter::new()),
            }),
        }
    }

    /// The shared client used by this manager.
    pub fn client(&self) -> &Arc<SftpClient> {
        &self.inner.client
    }

    /// Subscribe to progress and lifecycle events.
    pub fn subscribe(&self) -> broadcast::Receiver<TransferEvent> {
        self.inner.events.subscribe()
    }

    /// Enqueue a batch. Returns its id; batches start FIFO.
    pub fn enqueue(&self, request: TransferRequest) -> Result<TransferId, SftpError> {
        request.validate()?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            SftpError::InvalidConfig(
                "TransferManager requires a Tokio runtime to enqueue transfers".into(),
            )
        })?;
        let id = request.id;
        let (finish_tx, _) = watch::channel(None);
        let direction = request.direction;
        let view = TransferView {
            id,
            direction,
            state: TransferState::Queued,
            total_files: 0,
            completed_files: 0,
            failed_files: 0,
            skipped_files: 0,
            total_bytes: 0,
            transferred_bytes: 0,
            speed_bps: 0.0,
            eta_secs: None,
            files: Vec::new(),
            error: None,
            result: None,
        };
        let batch = Arc::new(BatchState {
            request,
            cancel: CancellationToken::new(),
            view: Mutex::new(view),
            file_indices: Mutex::new(HashMap::new()),
            batch_speed: Mutex::new(SpeedMeter::new()),
            emit_state: Mutex::new(EmitState::default()),
            finish_tx,
        });

        let spawn_worker = {
            let mut state = lock(&self.inner.state);
            if state.batches.contains_key(&id) {
                return Err(SftpError::InvalidConfig(format!(
                    "duplicate transfer id {id}"
                )));
            }
            state.batches.insert(id, batch.clone());
            state.order.push(id);
            state.queue.push_back(id);
            if !state.worker_running {
                state.worker_running = true;
                true
            } else {
                false
            }
        };
        if spawn_worker {
            let inner = self.inner.clone();
            runtime.spawn(async move {
                worker_loop(inner).await;
            });
        }
        Ok(id)
    }

    /// Cancel a queued or running batch.
    pub fn cancel(&self, id: &TransferId) {
        let batch = {
            let state = lock(&self.inner.state);
            state.batches.get(id).cloned()
        };
        if let Some(batch) = batch {
            batch.cancel.cancel();
        }
    }

    /// Cap aggregate throughput of every pump in this manager
    /// (`None` = unlimited). Takes effect for chunks dispatched after the call.
    pub fn set_rate_limit_bps(&self, bps: Option<u64>) {
        self.inner.limiter.set_limit_bps(bps);
    }

    /// Current throughput cap (`None` = unlimited).
    pub fn rate_limit_bps(&self) -> Option<u64> {
        self.inner.limiter.limit_bps()
    }

    /// Pause or resume all transfers in this manager. Paused pumps hold at
    /// chunk boundaries and resume from the same offsets; no data is lost.
    pub fn set_paused(&self, paused: bool) {
        self.inner.limiter.set_paused(paused);
    }

    /// Whether transfers in this manager are paused.
    pub fn is_paused(&self) -> bool {
        self.inner.limiter.is_paused()
    }

    /// Cancel every queued and running batch.
    pub fn cancel_all(&self) {
        let batches: Vec<Arc<BatchState>> = {
            let state = lock(&self.inner.state);
            state.batches.values().cloned().collect()
        };
        for batch in batches {
            batch.cancel.cancel();
        }
    }

    /// Return a snapshot of all known batches in enqueue order.
    pub fn snapshot(&self) -> Vec<TransferView> {
        let batches: Vec<Arc<BatchState>> = {
            let state = lock(&self.inner.state);
            state
                .order
                .iter()
                .filter_map(|id| state.batches.get(id).cloned())
                .collect()
        };
        batches.into_iter().map(|b| lock(&b.view).clone()).collect()
    }

    /// Remove finished batches from the manager's history/snapshot.
    pub fn clear_finished(&self) {
        let mut state = lock(&self.inner.state);
        let keep: BTreeSet<TransferId> = state
            .batches
            .iter()
            .filter_map(|(id, batch)| {
                let view = lock(&batch.view);
                matches!(view.state, TransferState::Queued | TransferState::Running).then_some(*id)
            })
            .collect();
        state.batches.retain(|id, _| keep.contains(id));
        state.order.retain(|id| keep.contains(id));
        let queue_keep = state
            .queue
            .iter()
            .copied()
            .filter(|id| keep.contains(id))
            .collect();
        state.queue = queue_keep;
    }

    /// Wait until the batch finishes and return its result. Returns `None` if
    /// the batch id is not known.
    pub async fn wait_for_finish(&self, id: &TransferId) -> Option<BatchResult> {
        let rx = {
            let state = lock(&self.inner.state);
            state.batches.get(id).map(|b| b.finish_tx.subscribe())
        };
        let mut rx = rx?;
        let guard = rx.wait_for(|value| value.is_some()).await.ok()?;
        guard.as_ref().cloned()
    }
}

async fn worker_loop(inner: Arc<ManagerInner>) {
    loop {
        let next = {
            let mut state = lock(&inner.state);
            match state.queue.pop_front() {
                Some(id) => state.batches.get(&id).cloned(),
                None => {
                    state.worker_running = false;
                    return;
                }
            }
        };
        if let Some(batch) = next {
            run_batch(inner.clone(), batch).await;
        }
    }
}

fn finish_early_cancelled(inner: &ManagerInner, batch: &BatchState) {
    let result = BatchResult {
        cancelled: true,
        ..Default::default()
    };
    {
        let mut view = lock(&batch.view);
        view.state = TransferState::Cancelled;
        view.result = Some(result.clone());
    }
    let _ = batch.finish_tx.send_replace(Some(result.clone()));
    inner.emit(TransferEvent::BatchFinished {
        id: batch.request.id,
        result,
    });
}

async fn run_batch(inner: Arc<ManagerInner>, batch: Arc<BatchState>) {
    if batch.cancel.is_cancelled() {
        finish_early_cancelled(&inner, &batch);
        return;
    }
    {
        let mut view = lock(&batch.view);
        view.state = TransferState::Running;
    }
    lock(&batch.batch_speed).update(0, Instant::now());

    let plan = match plan_batch(&inner, &batch).await {
        Ok(plan) => plan,
        Err(()) => {
            finish_early_cancelled(&inner, &batch);
            return;
        }
    };

    let total_files = plan.files.len() + plan.errors.len();
    let total_bytes: u64 = plan.files.iter().map(|f| f.size).sum();
    {
        let mut view = lock(&batch.view);
        view.total_files = total_files;
        view.total_bytes = total_bytes;
        view.files.clear();
        let mut indices = HashMap::new();
        for file in &plan.files {
            let idx = view.files.len();
            indices.insert(file.file_id, idx);
            view.files.push(FileTransferView {
                file_id: file.file_id,
                name: file.name.clone(),
                source: file.source_display.clone(),
                target: file.target_display.clone(),
                state: FileState::Pending,
                transferred: 0,
                total: file.size,
                speed_bps: 0.0,
                eta_secs: None,
                error: None,
            });
        }
        for err in &plan.errors {
            let idx = view.files.len();
            indices.insert(err.file_id, idx);
            view.files.push(FileTransferView {
                file_id: err.file_id,
                name: err.name.clone(),
                source: String::new(),
                target: String::new(),
                state: FileState::Pending,
                transferred: 0,
                total: 0,
                speed_bps: 0.0,
                eta_secs: None,
                error: None,
            });
        }
        *lock(&batch.file_indices) = indices;
    }

    inner.emit(TransferEvent::BatchStarted {
        id: batch.request.id,
        total_files,
        total_bytes,
    });

    let mut errors: Vec<TransferFailure> = Vec::new();
    for err in &plan.errors {
        reporter_file_failed(&inner, &batch, err.file_id, &err.name, &err.error);
        errors.push(TransferFailure {
            file_id: Some(err.file_id),
            name: err.name.clone(),
            error: err.error.clone(),
        });
    }

    let mut cancelled = false;
    for dir in &plan.dirs {
        if batch.cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        match dir {
            PlanDir::Remote(dir) => {
                if let Err(e) = inner.client.mkdir_all(dir).await {
                    tracing::warn!("failed to create remote directory {dir}: {e}");
                    errors.push(TransferFailure {
                        file_id: None,
                        name: dir.clone(),
                        error: e.to_string(),
                    });
                }
            }
            PlanDir::Local(dir) => {
                if let Err(e) = tokio::fs::create_dir_all(dir).await {
                    let dir_display = dir.to_string_lossy().into_owned();
                    let err = SftpError::from_io(Some(&dir_display), e);
                    tracing::warn!("failed to create local directory {}: {}", dir_display, err);
                    errors.push(TransferFailure {
                        file_id: None,
                        name: dir_display,
                        error: err.to_string(),
                    });
                }
            }
        }
    }

    let planned_ids: Vec<FileId> = plan.files.iter().map(|f| f.file_id).collect();
    if !cancelled {
        let parallel = inner.client.effective_parallel_files().max(1);
        let mut pending = plan.files.into_iter();
        let mut futs = FuturesUnordered::new();
        loop {
            if batch.cancel.is_cancelled() {
                cancelled = true;
            }
            if !cancelled {
                while futs.len() < parallel {
                    match pending.next() {
                        Some(file) => {
                            let f = run_planned_file(inner.clone(), batch.clone(), file);
                            futs.push(f);
                        }
                        None => break,
                    }
                }
            }
            if futs.is_empty() {
                break;
            }
            if let Some(result) = futs.next().await
                && let FileOutcome::Failed(error) = result.outcome
            {
                errors.push(TransferFailure {
                    file_id: Some(result.file_id),
                    name: result.name,
                    error,
                });
            }
        }
    }
    if batch.cancel.is_cancelled() {
        cancelled = true;
    }
    if cancelled {
        let mut view = lock(&batch.view);
        for id in &planned_ids {
            if let Some(&idx) = lock(&batch.file_indices).get(id)
                && view.files[idx].state == FileState::Pending
            {
                view.files[idx].state = FileState::Cancelled;
            }
        }
    }

    let (files_completed, files_failed, files_skipped, bytes_transferred, bytes_total_now) = {
        let view = lock(&batch.view);
        (
            view.completed_files,
            view.failed_files,
            view.skipped_files,
            view.transferred_bytes,
            view.total_bytes,
        )
    };
    let result = BatchResult {
        files_total: total_files,
        files_completed,
        files_failed,
        files_skipped,
        bytes_total: bytes_total_now,
        bytes_transferred,
        cancelled,
        errors,
    };

    {
        let mut view = lock(&batch.view);
        view.completed_files = result.files_completed;
        view.failed_files = result.files_failed;
        view.skipped_files = result.files_skipped;
        view.transferred_bytes = result.bytes_transferred;
        view.state = if result.cancelled {
            TransferState::Cancelled
        } else if result.files_failed > 0 || !result.errors.is_empty() {
            TransferState::Failed
        } else {
            TransferState::Completed
        };
        view.error = result.errors.first().map(|e| e.error.clone());
        view.eta_secs = if result.cancelled { None } else { Some(0) };
        view.speed_bps = 0.0;
        view.result = Some(result.clone());
    }
    let _ = batch.finish_tx.send_replace(Some(result.clone()));
    inner.emit(TransferEvent::BatchFinished {
        id: batch.request.id,
        result,
    });
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

struct PlannedFile {
    file_id: FileId,
    name: String,
    source_display: String,
    target_display: String,
    local_path: Option<PathBuf>,
    remote_path: Option<String>,
    size: u64,
}

enum PlanDir {
    Remote(String),
    Local(PathBuf),
}

struct PlanError {
    file_id: FileId,
    name: String,
    error: String,
}

struct TransferPlan {
    files: Vec<PlannedFile>,
    dirs: Vec<PlanDir>,
    errors: Vec<PlanError>,
}

async fn plan_batch(inner: &ManagerInner, batch: &BatchState) -> Result<TransferPlan, ()> {
    let request = &batch.request;
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut errors = Vec::new();

    match request.direction {
        TransferDirection::Upload => {
            let dest = match &request.destination {
                TransferDestination::Remote(d) => d.clone(),
                TransferDestination::Local(_) => String::new(),
            };
            dirs.push(PlanDir::Remote(dest.clone()));
            for source in &request.sources {
                if batch.cancel.is_cancelled() {
                    return Err(());
                }
                let path = match source {
                    TransferSource::Local(p) => p.clone(),
                    TransferSource::Remote(_) => continue,
                };
                let display = path.to_string_lossy().into_owned();
                let meta = match tokio::fs::symlink_metadata(&path).await {
                    Ok(m) => m,
                    Err(e) => {
                        errors.push(PlanError {
                            file_id: inner.alloc_file_id(),
                            name: display.clone(),
                            error: SftpError::from_io(Some(&display), e).to_string(),
                        });
                        continue;
                    }
                };
                let ft = meta.file_type();
                let basename = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if basename.is_empty() {
                    errors.push(PlanError {
                        file_id: inner.alloc_file_id(),
                        name: display.clone(),
                        error: "invalid local source path".to_string(),
                    });
                    continue;
                }
                if ft.is_symlink() {
                    // Do not follow symlinks.
                    continue;
                }
                if ft.is_file() {
                    let target = join_remote(&dest, &basename);
                    files.push(PlannedFile {
                        file_id: inner.alloc_file_id(),
                        name: basename.clone(),
                        source_display: display,
                        target_display: target.clone(),
                        local_path: Some(path),
                        remote_path: Some(target),
                        size: meta.len(),
                    });
                } else if ft.is_dir() {
                    let root_remote = join_remote(&dest, &basename);
                    dirs.push(PlanDir::Remote(root_remote.clone()));
                    let mut stack = vec![(path.clone(), root_remote, basename.clone())];
                    while let Some((dir_path, rem_dir, rel_prefix)) = stack.pop() {
                        if batch.cancel.is_cancelled() {
                            return Err(());
                        }
                        let dir_display = dir_path.to_string_lossy().into_owned();
                        let mut rd = match tokio::fs::read_dir(&dir_path).await {
                            Ok(rd) => rd,
                            Err(e) => {
                                errors.push(PlanError {
                                    file_id: inner.alloc_file_id(),
                                    name: rel_prefix,
                                    error: SftpError::from_io(Some(&dir_display), e).to_string(),
                                });
                                continue;
                            }
                        };
                        let mut entries = Vec::new();
                        loop {
                            match rd.next_entry().await {
                                Ok(Some(entry)) => entries.push(entry),
                                Ok(None) => break,
                                Err(e) => {
                                    errors.push(PlanError {
                                        file_id: inner.alloc_file_id(),
                                        name: rel_prefix.clone(),
                                        error: SftpError::from_io(Some(&dir_display), e)
                                            .to_string(),
                                    });
                                    break;
                                }
                            }
                        }
                        entries.sort_by_key(|e| e.file_name());
                        for entry in entries {
                            let entry_path = entry.path();
                            let entry_name = entry.file_name().to_string_lossy().into_owned();
                            let entry_display = entry_path.to_string_lossy().into_owned();
                            let entry_meta = match tokio::fs::symlink_metadata(&entry_path).await {
                                Ok(m) => m,
                                Err(e) => {
                                    errors.push(PlanError {
                                        file_id: inner.alloc_file_id(),
                                        name: format!("{rel_prefix}/{entry_name}"),
                                        error: SftpError::from_io(Some(&entry_display), e)
                                            .to_string(),
                                    });
                                    continue;
                                }
                            };
                            let eft = entry_meta.file_type();
                            if eft.is_symlink() {
                                continue;
                            }
                            let rel_display = format!("{rel_prefix}/{entry_name}");
                            let rem_child = join_remote(&rem_dir, &entry_name);
                            if eft.is_dir() {
                                dirs.push(PlanDir::Remote(rem_child.clone()));
                                stack.push((entry_path, rem_child, rel_display));
                            } else if eft.is_file() {
                                files.push(PlannedFile {
                                    file_id: inner.alloc_file_id(),
                                    name: rel_display,
                                    source_display: entry_display,
                                    target_display: rem_child.clone(),
                                    local_path: Some(entry_path),
                                    remote_path: Some(rem_child),
                                    size: entry_meta.len(),
                                });
                            }
                        }
                    }
                }
            }
        }
        TransferDirection::Download => {
            let local_dest = match &request.destination {
                TransferDestination::Local(p) => p.clone(),
                TransferDestination::Remote(_) => PathBuf::new(),
            };
            dirs.push(PlanDir::Local(local_dest.clone()));
            for source in &request.sources {
                if batch.cancel.is_cancelled() {
                    return Err(());
                }
                let remote = match source {
                    TransferSource::Remote(p) => p.clone(),
                    TransferSource::Local(_) => continue,
                };
                let basename = remote_file_name(&remote);
                if basename.is_empty() || basename == "." || basename == ".." {
                    errors.push(PlanError {
                        file_id: inner.alloc_file_id(),
                        name: remote.clone(),
                        error: "invalid remote source path".to_string(),
                    });
                    continue;
                }
                let meta = match inner.client.symlink_metadata(&remote).await {
                    Ok(m) => m,
                    Err(e) => {
                        errors.push(PlanError {
                            file_id: inner.alloc_file_id(),
                            name: remote.clone(),
                            error: e.to_string(),
                        });
                        continue;
                    }
                };
                if meta.is_symlink || meta.kind == EntryKind::Symlink {
                    continue;
                }
                if meta.kind == EntryKind::File {
                    let target = local_dest.join(&basename);
                    files.push(PlannedFile {
                        file_id: inner.alloc_file_id(),
                        name: basename.clone(),
                        source_display: remote.clone(),
                        target_display: target.to_string_lossy().into_owned(),
                        local_path: Some(target),
                        remote_path: Some(remote),
                        size: meta.size,
                    });
                } else if meta.kind == EntryKind::Dir {
                    let root_local = local_dest.join(&basename);
                    dirs.push(PlanDir::Local(root_local.clone()));
                    let mut stack = vec![(remote.clone(), root_local, basename.clone())];
                    while let Some((rem_dir, loc_dir, rel_prefix)) = stack.pop() {
                        if batch.cancel.is_cancelled() {
                            return Err(());
                        }
                        let entries = match inner.client.list_dir(&rem_dir).await {
                            Ok(entries) => entries,
                            Err(e) => {
                                errors.push(PlanError {
                                    file_id: inner.alloc_file_id(),
                                    name: rel_prefix,
                                    error: e.to_string(),
                                });
                                continue;
                            }
                        };
                        for entry in entries {
                            let rel_display = format!("{rel_prefix}/{}", entry.name);
                            if entry.is_symlink || entry.kind == EntryKind::Symlink {
                                continue;
                            }
                            if entry.kind == EntryKind::Dir {
                                let child_local = loc_dir.join(&entry.name);
                                dirs.push(PlanDir::Local(child_local.clone()));
                                stack.push((entry.path.clone(), child_local, rel_display));
                            } else if entry.kind == EntryKind::File {
                                let child_local = loc_dir.join(&entry.name);
                                files.push(PlannedFile {
                                    file_id: inner.alloc_file_id(),
                                    name: rel_display,
                                    source_display: entry.path.clone(),
                                    target_display: child_local.to_string_lossy().into_owned(),
                                    local_path: Some(child_local),
                                    remote_path: Some(entry.path),
                                    size: entry.size,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    files.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.target_display.cmp(&b.target_display))
    });

    // Deduplicate directories and order parents before children.
    let mut seen_remote: BTreeSet<String> = BTreeSet::new();
    let mut seen_local: BTreeSet<PathBuf> = BTreeSet::new();
    let mut deduped_dirs = Vec::new();
    for dir in dirs {
        match dir {
            PlanDir::Remote(d) => {
                if seen_remote.insert(d.clone()) {
                    deduped_dirs.push(PlanDir::Remote(d));
                }
            }
            PlanDir::Local(p) => {
                if seen_local.insert(p.clone()) {
                    deduped_dirs.push(PlanDir::Local(p));
                }
            }
        }
    }
    deduped_dirs.sort_by_key(|d| match d {
        PlanDir::Remote(s) => s.split('/').filter(|p| !p.is_empty()).count(),
        PlanDir::Local(p) => p.components().count(),
    });

    Ok(TransferPlan {
        files,
        dirs: deduped_dirs,
        errors,
    })
}

fn mode_from_metadata(meta: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

// ---------------------------------------------------------------------------
// Reporting helpers
// ---------------------------------------------------------------------------

fn file_index(batch: &BatchState, file_id: FileId) -> Option<usize> {
    lock(&batch.file_indices).get(&file_id).copied()
}

fn reporter_file_started(
    inner: &ManagerInner,
    batch: &BatchState,
    file_id: FileId,
    name: &str,
    size: u64,
) {
    if let Some(idx) = file_index(batch, file_id) {
        let mut view = lock(&batch.view);
        let old_total = view.files[idx].total;
        view.files[idx].state = FileState::Running;
        view.files[idx].total = size;
        view.files[idx].transferred = 0;
        view.files[idx].error = None;
        if size != old_total {
            adjust_total(&mut view, old_total, size);
        }
    }
    inner.emit(TransferEvent::FileStarted {
        id: batch.request.id,
        file_id,
        name: name.to_string(),
        size,
    });
}

fn reporter_total_changed(batch: &BatchState, file_id: FileId, size: u64) {
    if let Some(idx) = file_index(batch, file_id) {
        let mut view = lock(&batch.view);
        let old_total = view.files[idx].total;
        if size != old_total {
            view.files[idx].total = size;
            adjust_total(&mut view, old_total, size);
        }
    }
}

fn adjust_total(view: &mut TransferView, old_total: u64, new_total: u64) {
    if new_total >= old_total {
        view.total_bytes = view.total_bytes.saturating_add(new_total - old_total);
    } else {
        view.total_bytes = view.total_bytes.saturating_sub(old_total - new_total);
    }
}

#[allow(clippy::too_many_arguments)]
fn reporter_progress(
    inner: &ManagerInner,
    batch: &BatchState,
    file_id: FileId,
    transferred: u64,
    total: u64,
    speed_bps: f64,
    now: Instant,
    force: bool,
) {
    let Some(idx) = file_index(batch, file_id) else {
        return;
    };
    let emitted = {
        let mut view = lock(&batch.view);
        let old_total = view.files[idx].total;
        if total != old_total {
            view.files[idx].total = total;
            adjust_total(&mut view, old_total, total);
        }
        let old_transferred = view.files[idx].transferred;
        let mut new_transferred = transferred.max(old_transferred);
        if new_transferred > total && total >= old_transferred {
            new_transferred = total;
        }
        let delta = new_transferred.saturating_sub(old_transferred);
        view.files[idx].transferred = new_transferred;
        view.files[idx].speed_bps = speed_bps;
        let file_remaining = total.saturating_sub(new_transferred);
        let file_eta = eta_secs(file_remaining, speed_bps);
        view.files[idx].eta_secs = file_eta;
        view.transferred_bytes = view.transferred_bytes.saturating_add(delta);

        let batch_speed = {
            let mut meter = lock(&batch.batch_speed);
            meter.update(view.transferred_bytes, now)
        };
        let remaining = view.total_bytes.saturating_sub(view.transferred_bytes);
        view.speed_bps = batch_speed;
        view.eta_secs = eta_secs(remaining, batch_speed);

        let mut emit_state = lock(&batch.emit_state);
        let last = emit_state.last_emitted.get(&file_id).copied();
        let time_ok = emit_state
            .last_emit_at
            .get(&file_id)
            .map(|t| now.saturating_duration_since(*t) >= Duration::from_millis(30))
            .unwrap_or(true);
        let should_emit = match last {
            None => true,
            Some(prev) if new_transferred > prev => force || time_ok,
            Some(_) => false,
        };
        if should_emit {
            emit_state.last_emitted.insert(file_id, new_transferred);
            emit_state.last_emit_at.insert(file_id, now);
            Some((new_transferred, total, speed_bps, file_eta))
        } else {
            None
        }
    };
    if let Some((transferred, total, speed_bps, eta_secs)) = emitted {
        inner.emit(TransferEvent::Progress {
            id: batch.request.id,
            file_id,
            transferred,
            total,
            speed_bps,
            eta_secs,
        });
    }
}

fn reporter_file_finished(inner: &ManagerInner, batch: &BatchState, file_id: FileId, name: &str) {
    if let Some(idx) = file_index(batch, file_id) {
        let mut view = lock(&batch.view);
        let total = view.files[idx].total;
        let old = view.files[idx].transferred;
        if total > old {
            view.transferred_bytes = view.transferred_bytes.saturating_add(total - old);
        }
        view.files[idx].transferred = total;
        view.files[idx].state = FileState::Completed;
        view.files[idx].eta_secs = Some(0);
        view.files[idx].speed_bps = 0.0;
        view.completed_files += 1;
    }
    inner.emit(TransferEvent::FileFinished {
        id: batch.request.id,
        file_id,
        name: name.to_string(),
    });
}

fn reporter_file_failed(
    inner: &ManagerInner,
    batch: &BatchState,
    file_id: FileId,
    name: &str,
    error: &str,
) {
    if let Some(idx) = file_index(batch, file_id) {
        let mut view = lock(&batch.view);
        view.files[idx].state = FileState::Failed;
        view.files[idx].error = Some(error.to_string());
        view.files[idx].speed_bps = 0.0;
        view.failed_files += 1;
    }
    inner.emit(TransferEvent::FileFailed {
        id: batch.request.id,
        file_id,
        name: name.to_string(),
        error: error.to_string(),
    });
}

fn reporter_file_skipped(batch: &BatchState, file_id: FileId) {
    if let Some(idx) = file_index(batch, file_id) {
        let mut view = lock(&batch.view);
        view.files[idx].state = FileState::Skipped;
        view.files[idx].speed_bps = 0.0;
        view.files[idx].eta_secs = Some(0);
        view.skipped_files += 1;
    }
}

fn reporter_file_cancelled(batch: &BatchState, file_id: FileId) {
    if let Some(idx) = file_index(batch, file_id) {
        let mut view = lock(&batch.view);
        view.files[idx].state = FileState::Cancelled;
        view.files[idx].speed_bps = 0.0;
        view.files[idx].error = Some("cancelled".to_string());
    }
}

fn reporter_target_changed(batch: &BatchState, file_id: FileId, target: &str) {
    if let Some(idx) = file_index(batch, file_id) {
        let mut view = lock(&batch.view);
        view.files[idx].target = target.to_string();
    }
}

// ---------------------------------------------------------------------------
// Per-file execution
// ---------------------------------------------------------------------------

struct FileRunResult {
    file_id: FileId,
    name: String,
    outcome: FileOutcome,
}

enum FileOutcome {
    Completed,
    Skipped,
    Failed(String),
    Cancelled,
}

async fn run_planned_file(
    inner: Arc<ManagerInner>,
    batch: Arc<BatchState>,
    file: PlannedFile,
) -> FileRunResult {
    match batch.request.direction {
        TransferDirection::Upload => run_upload_file(inner, batch, file).await,
        TransferDirection::Download => run_download_file(inner, batch, file).await,
    }
}

enum AttemptOutcome {
    Completed(u64),
    Cancelled,
    SourceChanged,
    Failed(SftpError),
}

const MAX_SOURCE_RESTARTS: usize = 3;

async fn wait_or_cancel(cancel: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

struct UploadConflict {
    skip: bool,
    target: String,
    allow_resume: bool,
}

async fn resolve_upload_conflict(
    client: &SftpClient,
    request: &TransferRequest,
    file: &PlannedFile,
    initial_target: &str,
) -> Result<UploadConflict, SftpError> {
    let existing = match client.symlink_metadata(initial_target).await {
        Ok(meta) => Some(meta),
        Err(SftpError::NotFound(_)) => None,
        Err(e) => return Err(e),
    };
    let partial_path = format!("{initial_target}.filepart");
    let partial_meta = match client.symlink_metadata(&partial_path).await {
        Ok(meta) => Some(meta),
        Err(SftpError::NotFound(_)) => None,
        Err(e) => return Err(e),
    };
    if existing.is_some() {
        let policy = match request.conflict_policy {
            ConflictPolicy::Ask => match &request.conflict_resolver {
                Some(resolver) => {
                    let decision = resolver
                        .resolve(ConflictInfo {
                            request_id: request.id,
                            direction: request.direction,
                            source: file.source_display.clone(),
                            target: initial_target.to_string(),
                            existing_size: existing
                                .as_ref()
                                .filter(|m| m.kind != EntryKind::Dir)
                                .map(|m| m.size),
                            partial_exists: partial_meta.is_some(),
                            resume_offset: partial_meta.as_ref().map(|m| m.size),
                            source_size: file.size,
                        })
                        .await;
                    match decision {
                        ConflictDecision::Overwrite => ConflictPolicy::Overwrite,
                        ConflictDecision::Skip => ConflictPolicy::Skip,
                        ConflictDecision::Rename => ConflictPolicy::Rename,
                        ConflictDecision::Resume => ConflictPolicy::Resume,
                    }
                }
                None => ConflictPolicy::Skip,
            },
            other => other,
        };
        match policy {
            ConflictPolicy::Skip => Ok(UploadConflict {
                skip: true,
                target: initial_target.to_string(),
                allow_resume: false,
            }),
            ConflictPolicy::Rename => {
                let target = unique_remote_path(client, initial_target).await?;
                Ok(UploadConflict {
                    skip: false,
                    target,
                    allow_resume: false,
                })
            }
            ConflictPolicy::Overwrite => Ok(UploadConflict {
                skip: false,
                target: initial_target.to_string(),
                allow_resume: false,
            }),
            ConflictPolicy::Resume | ConflictPolicy::Ask => Ok(UploadConflict {
                skip: false,
                target: initial_target.to_string(),
                allow_resume: true,
            }),
        }
    } else {
        Ok(UploadConflict {
            skip: false,
            target: initial_target.to_string(),
            allow_resume: request.conflict_policy != ConflictPolicy::Overwrite,
        })
    }
}

struct DownloadConflict {
    skip: bool,
    target: PathBuf,
    allow_resume: bool,
}

async fn resolve_download_conflict(
    request: &TransferRequest,
    file: &PlannedFile,
    initial_target: &Path,
) -> Result<DownloadConflict, SftpError> {
    let existing = match tokio::fs::symlink_metadata(initial_target).await {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(SftpError::from_io(
                Some(&initial_target.to_string_lossy()),
                e,
            ));
        }
    };
    let partial_path = append_filepart(initial_target);
    let partial_size = match tokio::fs::symlink_metadata(&partial_path).await {
        Ok(meta) if meta.is_file() => Some(meta.len()),
        _ => None,
    };
    if let Some(meta) = existing {
        let policy = match request.conflict_policy {
            ConflictPolicy::Ask => match &request.conflict_resolver {
                Some(resolver) => {
                    let decision = resolver
                        .resolve(ConflictInfo {
                            request_id: request.id,
                            direction: request.direction,
                            source: file.source_display.clone(),
                            target: initial_target.to_string_lossy().into_owned(),
                            existing_size: meta.is_file().then_some(meta.len()),
                            partial_exists: partial_size.is_some(),
                            resume_offset: partial_size,
                            source_size: file.size,
                        })
                        .await;
                    match decision {
                        ConflictDecision::Overwrite => ConflictPolicy::Overwrite,
                        ConflictDecision::Skip => ConflictPolicy::Skip,
                        ConflictDecision::Rename => ConflictPolicy::Rename,
                        ConflictDecision::Resume => ConflictPolicy::Resume,
                    }
                }
                None => ConflictPolicy::Skip,
            },
            other => other,
        };
        match policy {
            ConflictPolicy::Skip => Ok(DownloadConflict {
                skip: true,
                target: initial_target.to_path_buf(),
                allow_resume: false,
            }),
            ConflictPolicy::Rename => {
                let target = unique_local_path(initial_target).await?;
                Ok(DownloadConflict {
                    skip: false,
                    target,
                    allow_resume: false,
                })
            }
            ConflictPolicy::Overwrite => Ok(DownloadConflict {
                skip: false,
                target: initial_target.to_path_buf(),
                allow_resume: false,
            }),
            ConflictPolicy::Resume | ConflictPolicy::Ask => Ok(DownloadConflict {
                skip: false,
                target: initial_target.to_path_buf(),
                allow_resume: true,
            }),
        }
    } else {
        Ok(DownloadConflict {
            skip: false,
            target: initial_target.to_path_buf(),
            allow_resume: request.conflict_policy != ConflictPolicy::Overwrite,
        })
    }
}

async fn run_upload_file(
    inner: Arc<ManagerInner>,
    batch: Arc<BatchState>,
    file: PlannedFile,
) -> FileRunResult {
    let file_id = file.file_id;
    let name = file.name.clone();
    if batch.cancel.is_cancelled() {
        reporter_file_cancelled(&batch, file_id);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Cancelled,
        };
    }
    let Some(source_path) = file.local_path.clone() else {
        let msg = "internal error: upload entry missing local path".to_string();
        reporter_file_failed(&inner, &batch, file_id, &name, &msg);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Failed(msg),
        };
    };
    let Some(initial_target) = file.remote_path.clone() else {
        let msg = "internal error: upload entry missing remote path".to_string();
        reporter_file_failed(&inner, &batch, file_id, &name, &msg);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Failed(msg),
        };
    };

    let mut pre_retries = 0usize;
    let conflict = loop {
        match resolve_upload_conflict(&inner.client, &batch.request, &file, &initial_target).await {
            Ok(choice) => break choice,
            Err(e) => {
                if e.is_retryable()
                    && let Some(delay) = inner.client.config().retries.get(pre_retries).copied()
                {
                    pre_retries += 1;
                    if wait_or_cancel(&batch.cancel, delay).await {
                        reporter_file_cancelled(&batch, file_id);
                        return FileRunResult {
                            file_id,
                            name,
                            outcome: FileOutcome::Cancelled,
                        };
                    }
                    continue;
                }
                let msg = e.to_string();
                reporter_file_failed(&inner, &batch, file_id, &name, &msg);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Failed(msg),
                };
            }
        }
    };
    if conflict.skip {
        reporter_file_skipped(&batch, file_id);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Skipped,
        };
    }
    let target = conflict.target;
    if target != initial_target {
        reporter_target_changed(&batch, file_id, &target);
    }
    let mut allow_resume = conflict.allow_resume;

    // Capture current size for FileStarted.
    let source_display = source_path.to_string_lossy().into_owned();
    let initial_meta = match tokio::fs::symlink_metadata(&source_path).await {
        Ok(meta) => meta,
        Err(e) => {
            let msg = SftpError::from_io(Some(&source_display), e).to_string();
            reporter_file_failed(&inner, &batch, file_id, &name, &msg);
            return FileRunResult {
                file_id,
                name,
                outcome: FileOutcome::Failed(msg),
            };
        }
    };
    if initial_meta.file_type().is_symlink() || !initial_meta.is_file() {
        let msg = format!("local source is not a regular file: {source_display}");
        reporter_file_failed(&inner, &batch, file_id, &name, &msg);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Failed(msg),
        };
    }
    let initial_size = initial_meta.len();
    reporter_file_started(&inner, &batch, file_id, &name, initial_size);

    let mut file_speed = SpeedMeter::new();
    file_speed.update(0, Instant::now());
    let mut retries_used = 0usize;
    let mut restarts = 0usize;

    loop {
        if batch.cancel.is_cancelled() {
            reporter_file_cancelled(&batch, file_id);
            return FileRunResult {
                file_id,
                name,
                outcome: FileOutcome::Cancelled,
            };
        }
        let outcome = attempt_upload_file(
            &inner,
            &batch,
            &file,
            &source_path,
            &target,
            allow_resume,
            &mut file_speed,
        )
        .await;
        match outcome {
            AttemptOutcome::Completed(total) => {
                let now = Instant::now();
                let speed = file_speed.speed_bps();
                reporter_progress(&inner, &batch, file_id, total, total, speed, now, true);
                reporter_file_finished(&inner, &batch, file_id, &name);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Completed,
                };
            }
            AttemptOutcome::Cancelled => {
                reporter_file_cancelled(&batch, file_id);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Cancelled,
                };
            }
            AttemptOutcome::SourceChanged => {
                restarts += 1;
                if restarts > MAX_SOURCE_RESTARTS {
                    let msg = "source file kept changing during upload".to_string();
                    reporter_file_failed(&inner, &batch, file_id, &name, &msg);
                    return FileRunResult {
                        file_id,
                        name,
                        outcome: FileOutcome::Failed(msg),
                    };
                }
                allow_resume = false;
            }
            AttemptOutcome::Failed(err) => {
                if err.is_retryable() {
                    let retry_delay = inner.client.config().retries.get(retries_used).copied();
                    if let Some(delay) = retry_delay {
                        retries_used += 1;
                        if wait_or_cancel(&batch.cancel, delay).await {
                            reporter_file_cancelled(&batch, file_id);
                            return FileRunResult {
                                file_id,
                                name,
                                outcome: FileOutcome::Cancelled,
                            };
                        }
                        allow_resume = true;
                        continue;
                    }
                }
                let msg = err.to_string();
                reporter_file_failed(&inner, &batch, file_id, &name, &msg);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Failed(msg),
                };
            }
        }
    }
}

async fn close_handle_best_effort(session: &RawSftpSession, handle: SftpHandle) {
    let _ = tokio::time::timeout(Duration::from_secs(2), session.close(handle)).await;
}

async fn truncate_remote_best_effort(client: &SftpClient, path: &str, size: u64) {
    let mut attrs = FileAttributes::empty();
    attrs.size = Some(size);
    if let Err(e) = client.raw().setstat(path.to_string(), attrs).await {
        tracing::debug!("failed to truncate partial {path} to {size}: {e}");
    }
}

fn upload_journal_matches(
    record: &JournalRecord,
    source: &str,
    target: &str,
    partial_path: &str,
    size: u64,
    mtime: Option<SystemTime>,
    endpoint: &Option<String>,
) -> bool {
    let (secs, nanos) = mtime_parts(mtime);
    record.version == JOURNAL_VERSION
        && record.direction == "upload"
        && record.source == source
        && record.target == target
        && record.partial_path == partial_path
        && record.total_size == size
        && record.source_mtime_secs == secs
        && record.source_mtime_nanos == nanos
        && record.endpoint_fingerprint.as_deref() == endpoint.as_deref()
}

async fn attempt_upload_file(
    inner: &ManagerInner,
    batch: &BatchState,
    file: &PlannedFile,
    source_path: &Path,
    target: &str,
    allow_resume: bool,
    file_speed: &mut SpeedMeter,
) -> AttemptOutcome {
    let client = &inner.client;
    let cfg = client.config();
    let file_id = file.file_id;
    let source_display = source_path.to_string_lossy().into_owned();

    let meta = match tokio::fs::symlink_metadata(source_path).await {
        Ok(m) => m,
        Err(e) => return AttemptOutcome::Failed(SftpError::from_io(Some(&source_display), e)),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return AttemptOutcome::Failed(SftpError::Transfer(format!(
            "local source is not a regular file: {source_display}"
        )));
    }
    let size = meta.len();
    let mtime = meta.modified().ok();
    let mode = mode_from_metadata(&meta);
    let resumable = size >= cfg.resume_threshold;
    reporter_total_changed(batch, file_id, size);

    let partial_path = format!("{target}.filepart");
    let journal_file = journal_path(&cfg.journal_dir, "upload", &source_display, target);
    let mut journal_writer: Option<JournalWriter> = None;
    let mut start_offset = 0u64;

    if resumable {
        let partial_meta = match client.symlink_metadata(&partial_path).await {
            Ok(m) => Some(m),
            Err(SftpError::NotFound(_)) => None,
            Err(e) => return AttemptOutcome::Failed(e),
        };
        let existing_journal = load_journal(&journal_file).await;
        let valid = allow_resume
            && partial_meta.is_some()
            && existing_journal.as_ref().is_some_and(|record| {
                upload_journal_matches(
                    record,
                    &source_display,
                    target,
                    &partial_path,
                    size,
                    mtime,
                    &batch.request.endpoint_fingerprint,
                )
            });
        if valid {
            let actual = partial_meta.as_ref().map(|m| m.size).unwrap_or(0);
            let journal_offset = existing_journal
                .as_ref()
                .map(|record| record.offset)
                .unwrap_or(0);
            if actual <= size {
                // The journal offset is the contiguous acknowledged prefix. It
                // is normally equal to the partial size, but can be lower after
                // a crash or an out-of-order/failed pipelined write (which may
                // leave a hole inside a larger partial file). Never skip past
                // unacknowledged bytes.
                start_offset = journal_offset.min(actual);
            } else {
                start_offset = 0;
                if let Err(e) = client.remove_file(&partial_path).await
                    && !e.is_not_found()
                {
                    return AttemptOutcome::Failed(e);
                }
                delete_journal(&journal_file).await;
            }
        } else {
            if partial_meta.is_some()
                && let Err(e) = client.remove_file(&partial_path).await
                && !e.is_not_found()
            {
                return AttemptOutcome::Failed(e);
            }
            delete_journal(&journal_file).await;
            start_offset = 0;
        }
        let (secs, nanos) = mtime_parts(mtime);
        let record = JournalRecord {
            version: JOURNAL_VERSION,
            direction: "upload".to_string(),
            source: source_display.clone(),
            target: target.to_string(),
            partial_path: partial_path.clone(),
            total_size: size,
            source_mtime_secs: secs,
            source_mtime_nanos: nanos,
            source_mode: mode,
            endpoint_fingerprint: batch.request.endpoint_fingerprint.clone(),
            offset: start_offset,
        };
        let mut writer = JournalWriter::new(journal_file.clone(), record);
        if let Err(e) = writer.save_now().await {
            return AttemptOutcome::Failed(e);
        }
        journal_writer = Some(writer);
    } else {
        delete_journal(&journal_file).await;
    }

    if start_offset > 0 {
        let now = Instant::now();
        let speed = file_speed.update(start_offset, now);
        reporter_progress(inner, batch, file_id, start_offset, size, speed, now, false);
    }

    let work_path = if resumable {
        partial_path.clone()
    } else {
        target.to_string()
    };
    let mut flags = OpenFlags::WRITE | OpenFlags::CREATE;
    if start_offset == 0 {
        flags |= OpenFlags::TRUNCATE;
    }
    let mut attrs = FileAttributes::empty();
    if batch.request.preserve_permissions
        && let Some(m) = mode
    {
        attrs.permissions = Some(m & 0o7777);
    }

    let handle = match client.raw().open(work_path.clone(), flags, attrs).await {
        Ok(h) => h.handle,
        Err(e) => {
            let err = SftpError::from_sftp(e, Some(&work_path));
            if resumable && start_offset == 0 {
                delete_journal(&journal_file).await;
            }
            return AttemptOutcome::Failed(err);
        }
    };

    let session = client.raw();
    let mut last_offset = start_offset;
    let pump_result = pump_upload(
        session,
        handle.clone(),
        source_path,
        &work_path,
        size,
        start_offset,
        client.effective_upload_chunk_size(),
        client.effective_max_in_flight(),
        Some(&inner.limiter),
        &batch.cancel,
        journal_writer.as_mut(),
        |offset| {
            last_offset = offset;
            let now = Instant::now();
            let speed = file_speed.update(offset, now);
            reporter_progress(inner, batch, file_id, offset, size, speed, now, false);
        },
    )
    .await;

    match pump_result {
        Ok(()) => {
            if client.capabilities().fsync
                && let Err(e) = session.fsync(handle.clone()).await
            {
                close_handle_best_effort(session, handle.clone()).await;
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(last_offset);
                    truncate_remote_best_effort(client, &work_path, last_offset).await;
                    let _ = j.save_now().await;
                } else {
                    let _ = client.remove_file(&work_path).await;
                }
                return AttemptOutcome::Failed(SftpError::from_sftp(e, Some(&work_path)));
            }
            if let Err(e) = session.close(handle.clone()).await {
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(last_offset);
                    truncate_remote_best_effort(client, &work_path, last_offset).await;
                    let _ = j.save_now().await;
                } else {
                    let _ = client.remove_file(&work_path).await;
                }
                return AttemptOutcome::Failed(SftpError::from_sftp(e, Some(&work_path)));
            }

            // Verify the source did not change while it was being uploaded.
            let unchanged = match tokio::fs::symlink_metadata(source_path).await {
                Ok(m) => {
                    m.is_file()
                        && !m.file_type().is_symlink()
                        && m.len() == size
                        && m.modified().ok() == mtime
                }
                Err(_) => false,
            };
            if !unchanged {
                if resumable {
                    let _ = client.remove_file(&partial_path).await;
                    delete_journal(&journal_file).await;
                } else {
                    let _ = client.remove_file(&work_path).await;
                }
                return AttemptOutcome::SourceChanged;
            }

            if resumable {
                if let Err(e) = client.rename(&partial_path, target).await {
                    if let Some(j) = journal_writer.as_mut() {
                        j.set_offset(last_offset);
                        let _ = j.save_now().await;
                    }
                    return AttemptOutcome::Failed(e);
                }
                delete_journal(&journal_file).await;
            }
            apply_remote_attrs(
                client,
                target,
                batch.request.preserve_permissions,
                mode,
                batch.request.preserve_mtime,
                mtime,
            )
            .await;
            AttemptOutcome::Completed(size)
        }
        Err(PumpError::Cancelled) => {
            close_handle_best_effort(session, handle.clone()).await;
            if resumable {
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(last_offset);
                    truncate_remote_best_effort(client, &work_path, last_offset).await;
                    let _ = j.save_now().await;
                }
            } else {
                let _ = client.remove_file(&work_path).await;
            }
            AttemptOutcome::Cancelled
        }
        Err(PumpError::SourceChanged(reason)) => {
            tracing::debug!("upload source changed for {source_display}: {reason}");
            close_handle_best_effort(session, handle.clone()).await;
            if resumable {
                let _ = client.remove_file(&partial_path).await;
                delete_journal(&journal_file).await;
            } else {
                let _ = client.remove_file(&work_path).await;
            }
            AttemptOutcome::SourceChanged
        }
        Err(PumpError::Sftp(e)) => {
            close_handle_best_effort(session, handle.clone()).await;
            if resumable {
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(last_offset);
                    truncate_remote_best_effort(client, &work_path, last_offset).await;
                    let _ = j.save_now().await;
                }
            } else {
                let _ = client.remove_file(&work_path).await;
            }
            AttemptOutcome::Failed(e)
        }
    }
}

async fn run_download_file(
    inner: Arc<ManagerInner>,
    batch: Arc<BatchState>,
    file: PlannedFile,
) -> FileRunResult {
    let file_id = file.file_id;
    let name = file.name.clone();
    if batch.cancel.is_cancelled() {
        reporter_file_cancelled(&batch, file_id);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Cancelled,
        };
    }
    let Some(remote_path) = file.remote_path.clone() else {
        let msg = "internal error: download entry missing remote path".to_string();
        reporter_file_failed(&inner, &batch, file_id, &name, &msg);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Failed(msg),
        };
    };
    let Some(initial_target) = file.local_path.clone() else {
        let msg = "internal error: download entry missing local path".to_string();
        reporter_file_failed(&inner, &batch, file_id, &name, &msg);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Failed(msg),
        };
    };

    let conflict = match resolve_download_conflict(&batch.request, &file, &initial_target).await {
        Ok(choice) => choice,
        Err(e) => {
            let msg = e.to_string();
            reporter_file_failed(&inner, &batch, file_id, &name, &msg);
            return FileRunResult {
                file_id,
                name,
                outcome: FileOutcome::Failed(msg),
            };
        }
    };
    if conflict.skip {
        reporter_file_skipped(&batch, file_id);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Skipped,
        };
    }
    let target = conflict.target;
    if target != initial_target {
        reporter_target_changed(&batch, file_id, &target.to_string_lossy());
    }
    let mut allow_resume = conflict.allow_resume;

    let mut initial_retries = 0usize;
    let initial_meta = loop {
        match inner.client.symlink_metadata(&remote_path).await {
            Ok(meta) => break meta,
            Err(e) => {
                if e.is_retryable()
                    && let Some(delay) = inner.client.config().retries.get(initial_retries).copied()
                {
                    initial_retries += 1;
                    if wait_or_cancel(&batch.cancel, delay).await {
                        reporter_file_cancelled(&batch, file_id);
                        return FileRunResult {
                            file_id,
                            name,
                            outcome: FileOutcome::Cancelled,
                        };
                    }
                    continue;
                }
                let msg = e.to_string();
                reporter_file_failed(&inner, &batch, file_id, &name, &msg);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Failed(msg),
                };
            }
        }
    };
    if initial_meta.is_symlink || initial_meta.kind != EntryKind::File {
        let msg = format!("remote source is not a regular file: {remote_path}");
        reporter_file_failed(&inner, &batch, file_id, &name, &msg);
        return FileRunResult {
            file_id,
            name,
            outcome: FileOutcome::Failed(msg),
        };
    }
    let initial_size = initial_meta.size;
    reporter_file_started(&inner, &batch, file_id, &name, initial_size);

    let mut file_speed = SpeedMeter::new();
    file_speed.update(0, Instant::now());
    let mut retries_used = 0usize;
    let mut restarts = 0usize;
    loop {
        if batch.cancel.is_cancelled() {
            reporter_file_cancelled(&batch, file_id);
            return FileRunResult {
                file_id,
                name,
                outcome: FileOutcome::Cancelled,
            };
        }
        let outcome = attempt_download_file(
            &inner,
            &batch,
            &file,
            &remote_path,
            &target,
            allow_resume,
            &mut file_speed,
        )
        .await;
        match outcome {
            AttemptOutcome::Completed(total) => {
                let now = Instant::now();
                let speed = file_speed.speed_bps();
                reporter_progress(&inner, &batch, file_id, total, total, speed, now, true);
                reporter_file_finished(&inner, &batch, file_id, &name);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Completed,
                };
            }
            AttemptOutcome::Cancelled => {
                reporter_file_cancelled(&batch, file_id);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Cancelled,
                };
            }
            AttemptOutcome::SourceChanged => {
                restarts += 1;
                if restarts > MAX_SOURCE_RESTARTS {
                    let msg = "remote source file kept changing during download".to_string();
                    reporter_file_failed(&inner, &batch, file_id, &name, &msg);
                    return FileRunResult {
                        file_id,
                        name,
                        outcome: FileOutcome::Failed(msg),
                    };
                }
                allow_resume = false;
            }
            AttemptOutcome::Failed(err) => {
                if err.is_retryable() {
                    let retry_delay = inner.client.config().retries.get(retries_used).copied();
                    if let Some(delay) = retry_delay {
                        retries_used += 1;
                        if wait_or_cancel(&batch.cancel, delay).await {
                            reporter_file_cancelled(&batch, file_id);
                            return FileRunResult {
                                file_id,
                                name,
                                outcome: FileOutcome::Cancelled,
                            };
                        }
                        allow_resume = true;
                        continue;
                    }
                }
                let msg = err.to_string();
                reporter_file_failed(&inner, &batch, file_id, &name, &msg);
                return FileRunResult {
                    file_id,
                    name,
                    outcome: FileOutcome::Failed(msg),
                };
            }
        }
    }
}

fn download_journal_matches(
    record: &JournalRecord,
    source: &str,
    target: &str,
    partial_path: &str,
    size: u64,
    mtime: Option<SystemTime>,
    endpoint: &Option<String>,
) -> bool {
    let (secs, nanos) = mtime_parts(mtime);
    record.version == JOURNAL_VERSION
        && record.direction == "download"
        && record.source == source
        && record.target == target
        && record.partial_path == partial_path
        && record.total_size == size
        && record.source_mtime_secs == secs
        && record.source_mtime_nanos == nanos
        && record.endpoint_fingerprint.as_deref() == endpoint.as_deref()
}

async fn attempt_download_file(
    inner: &ManagerInner,
    batch: &BatchState,
    file: &PlannedFile,
    remote_path: &str,
    target: &Path,
    allow_resume: bool,
    file_speed: &mut SpeedMeter,
) -> AttemptOutcome {
    let client = &inner.client;
    let cfg = client.config();
    let file_id = file.file_id;
    let target_display = target.to_string_lossy().into_owned();

    let meta = match client.symlink_metadata(remote_path).await {
        Ok(m) => m,
        Err(e) => return AttemptOutcome::Failed(e),
    };
    if meta.is_symlink || meta.kind != EntryKind::File {
        return AttemptOutcome::Failed(SftpError::Transfer(format!(
            "remote source is not a regular file: {remote_path}"
        )));
    }
    let size = meta.size;
    let mtime = meta.modified;
    let mode = meta.mode;
    let resumable = size >= cfg.resume_threshold;
    reporter_total_changed(batch, file_id, size);

    let partial_path = append_filepart(target);
    let partial_display = partial_path.to_string_lossy().into_owned();
    let journal_file = journal_path(&cfg.journal_dir, "download", remote_path, &target_display);
    let mut journal_writer: Option<JournalWriter> = None;
    let mut start_offset = 0u64;

    if resumable {
        let partial_size = match tokio::fs::symlink_metadata(&partial_path).await {
            Ok(m) if m.is_file() => Some(m.len()),
            Ok(_) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return AttemptOutcome::Failed(SftpError::from_io(Some(&partial_display), e));
            }
        };
        let existing_journal = load_journal(&journal_file).await;
        let valid = allow_resume
            && partial_size.is_some()
            && existing_journal.as_ref().is_some_and(|record| {
                download_journal_matches(
                    record,
                    remote_path,
                    &target_display,
                    &partial_display,
                    size,
                    mtime,
                    &batch.request.endpoint_fingerprint,
                )
            });
        if valid {
            let actual = partial_size.unwrap_or(0);
            if actual <= size {
                start_offset = actual;
            } else {
                start_offset = 0;
                let _ = tokio::fs::remove_file(&partial_path).await;
                delete_journal(&journal_file).await;
            }
        } else {
            if partial_size.is_some() {
                let _ = tokio::fs::remove_file(&partial_path).await;
            }
            delete_journal(&journal_file).await;
            start_offset = 0;
        }
    } else {
        // Old partial/journal from an earlier larger version or threshold change.
        let _ = tokio::fs::remove_file(&partial_path).await;
        delete_journal(&journal_file).await;
    }

    let work_path = if resumable {
        partial_path.clone()
    } else {
        target.to_path_buf()
    };
    let work_display = work_path.to_string_lossy().into_owned();

    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).read(true).create(true);
    if !resumable || start_offset == 0 {
        opts.truncate(true);
    }
    let mut local_file = match opts.open(&work_path).await {
        Ok(f) => f,
        Err(e) => return AttemptOutcome::Failed(SftpError::from_io(Some(&work_display), e)),
    };
    if resumable
        && start_offset > 0
        && let Err(e) = local_file.set_len(start_offset).await
    {
        drop(local_file);
        return AttemptOutcome::Failed(SftpError::from_io(Some(&work_display), e));
    }
    if let Err(e) = local_file.seek(SeekFrom::Start(start_offset)).await {
        drop(local_file);
        return AttemptOutcome::Failed(SftpError::from_io(Some(&work_display), e));
    }

    if resumable {
        let (secs, nanos) = mtime_parts(mtime);
        let record = JournalRecord {
            version: JOURNAL_VERSION,
            direction: "download".to_string(),
            source: remote_path.to_string(),
            target: target_display.clone(),
            partial_path: partial_display.clone(),
            total_size: size,
            source_mtime_secs: secs,
            source_mtime_nanos: nanos,
            source_mode: mode,
            endpoint_fingerprint: batch.request.endpoint_fingerprint.clone(),
            offset: start_offset,
        };
        let mut writer = JournalWriter::new(journal_file.clone(), record);
        if let Err(e) = writer.save_now().await {
            drop(local_file);
            return AttemptOutcome::Failed(e);
        }
        journal_writer = Some(writer);
    }

    if start_offset > 0 {
        let now = Instant::now();
        let speed = file_speed.update(start_offset, now);
        reporter_progress(inner, batch, file_id, start_offset, size, speed, now, false);
    }

    let handle = match client
        .raw()
        .open(
            remote_path.to_string(),
            OpenFlags::READ,
            FileAttributes::empty(),
        )
        .await
    {
        Ok(h) => h.handle,
        Err(e) => {
            let err = SftpError::from_sftp(e, Some(remote_path));
            drop(local_file);
            if resumable {
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(start_offset);
                    let _ = j.save_now().await;
                }
            } else {
                let _ = tokio::fs::remove_file(&work_path).await;
            }
            return AttemptOutcome::Failed(err);
        }
    };

    let session = client.raw();
    let mut last_offset = start_offset;
    let pump_result = pump_download(
        session,
        handle.clone(),
        &mut local_file,
        &work_display,
        remote_path,
        size,
        start_offset,
        client.effective_download_chunk_size(),
        client.effective_max_in_flight(),
        Some(&inner.limiter),
        &batch.cancel,
        journal_writer.as_mut(),
        |offset| {
            last_offset = offset;
            let now = Instant::now();
            let speed = file_speed.update(offset, now);
            reporter_progress(inner, batch, file_id, offset, size, speed, now, false);
        },
    )
    .await;

    match pump_result {
        Ok(()) => {
            if let Err(e) = session.close(handle.clone()).await {
                let _ = local_file.flush().await;
                let _ = local_file.sync_data().await;
                drop(local_file);
                if resumable {
                    if let Some(j) = journal_writer.as_mut() {
                        j.set_offset(last_offset);
                        let _ = j.save_now().await;
                    }
                } else {
                    let _ = tokio::fs::remove_file(&work_path).await;
                }
                return AttemptOutcome::Failed(SftpError::from_sftp(e, Some(remote_path)));
            }
            // Verify the remote source did not change.
            let verify = match client.symlink_metadata(remote_path).await {
                Ok(m) => m,
                Err(e) => {
                    let _ = local_file.flush().await;
                    let _ = local_file.sync_data().await;
                    drop(local_file);
                    if resumable {
                        if let Some(j) = journal_writer.as_mut() {
                            j.set_offset(last_offset);
                            let _ = j.save_now().await;
                        }
                    } else {
                        let _ = tokio::fs::remove_file(&work_path).await;
                    }
                    return AttemptOutcome::Failed(e);
                }
            };
            let unchanged = !verify.is_symlink
                && verify.kind == EntryKind::File
                && verify.size == size
                && verify.modified == mtime;
            if !unchanged {
                drop(local_file);
                if resumable {
                    let _ = tokio::fs::remove_file(&partial_path).await;
                    delete_journal(&journal_file).await;
                } else {
                    let _ = tokio::fs::remove_file(&work_path).await;
                }
                return AttemptOutcome::SourceChanged;
            }
            if let Err(e) = local_file.flush().await {
                drop(local_file);
                if resumable {
                    if let Some(j) = journal_writer.as_mut() {
                        j.set_offset(last_offset);
                        let _ = j.save_now().await;
                    }
                } else {
                    let _ = tokio::fs::remove_file(&work_path).await;
                }
                return AttemptOutcome::Failed(SftpError::from_io(Some(&work_display), e));
            }
            if let Err(e) = local_file.sync_data().await {
                drop(local_file);
                if resumable {
                    if let Some(j) = journal_writer.as_mut() {
                        j.set_offset(last_offset);
                        let _ = j.save_now().await;
                    }
                } else {
                    let _ = tokio::fs::remove_file(&work_path).await;
                }
                return AttemptOutcome::Failed(SftpError::from_io(Some(&work_display), e));
            }
            drop(local_file);
            if resumable {
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(last_offset);
                }
                if let Err(e) = rename_replace_local(&partial_path, target).await {
                    if let Some(j) = journal_writer.as_mut() {
                        let _ = j.save_now().await;
                    }
                    return AttemptOutcome::Failed(e);
                }
                delete_journal(&journal_file).await;
            }
            apply_local_attrs(
                target,
                batch.request.preserve_permissions,
                mode,
                batch.request.preserve_mtime,
                mtime,
            )
            .await;
            AttemptOutcome::Completed(size)
        }
        Err(PumpError::Cancelled) => {
            close_handle_best_effort(session, handle.clone()).await;
            let _ = local_file.flush().await;
            let _ = local_file.sync_data().await;
            if resumable {
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(last_offset);
                    let _ = j.save_now().await;
                }
                drop(local_file);
            } else {
                let _ = local_file.flush().await;
                drop(local_file);
                let _ = tokio::fs::remove_file(&work_path).await;
            }
            AttemptOutcome::Cancelled
        }
        Err(PumpError::SourceChanged(_)) => {
            close_handle_best_effort(session, handle.clone()).await;
            drop(local_file);
            if resumable {
                let _ = tokio::fs::remove_file(&partial_path).await;
                delete_journal(&journal_file).await;
            } else {
                let _ = tokio::fs::remove_file(&work_path).await;
            }
            AttemptOutcome::SourceChanged
        }
        Err(PumpError::Sftp(e)) => {
            close_handle_best_effort(session, handle.clone()).await;
            let _ = local_file.flush().await;
            let _ = local_file.sync_data().await;
            if resumable {
                if let Some(j) = journal_writer.as_mut() {
                    j.set_offset(last_offset);
                    let _ = j.save_now().await;
                }
                drop(local_file);
            } else {
                drop(local_file);
                let _ = tokio::fs::remove_file(&work_path).await;
            }
            AttemptOutcome::Failed(e)
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn append_filepart(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".filepart");
    PathBuf::from(os)
}

fn split_name_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(idx) if idx > 0 => (&name[..idx], &name[idx..]),
        _ => (name, ""),
    }
}

async fn unique_remote_path(client: &SftpClient, target: &str) -> Result<String, SftpError> {
    let parent = remote_parent(target);
    let name = remote_file_name(target);
    let (stem, ext) = split_name_extension(&name);
    for i in 1..=10_000u32 {
        let candidate_name = format!("{stem} ({i}){ext}");
        let candidate = if parent.is_empty() {
            candidate_name
        } else {
            join_remote(&parent, &candidate_name)
        };
        match client.symlink_metadata(&candidate).await {
            Ok(_) => continue,
            Err(SftpError::NotFound(_)) => return Ok(candidate),
            Err(e) => return Err(e),
        }
    }
    Err(SftpError::Transfer(format!(
        "could not find a unique remote name for {target}"
    )))
}

async fn unique_local_path(target: &Path) -> Result<PathBuf, SftpError> {
    let parent = target.parent().map(|p| p.to_path_buf());
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = split_name_extension(&name);
    for i in 1..=10_000u32 {
        let candidate_name = format!("{stem} ({i}){ext}");
        let candidate = match &parent {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(&candidate_name),
            _ => PathBuf::from(&candidate_name),
        };
        match tokio::fs::symlink_metadata(&candidate).await {
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => {
                return Err(SftpError::from_io(Some(&candidate.to_string_lossy()), e));
            }
        }
    }
    Err(SftpError::Transfer(format!(
        "could not find a unique local name for {}",
        target.display()
    )))
}

async fn rename_replace_local(from: &Path, to: &Path) -> Result<(), SftpError> {
    match tokio::fs::rename(from, to).await {
        Ok(()) => Ok(()),
        Err(first) => {
            if tokio::fs::symlink_metadata(to).await.is_ok() {
                let _ = tokio::fs::remove_file(to).await;
                tokio::fs::rename(from, to)
                    .await
                    .map_err(|e| SftpError::from_io(Some(&to.to_string_lossy()), e))
            } else {
                Err(SftpError::from_io(Some(&to.to_string_lossy()), first))
            }
        }
    }
}

async fn apply_remote_attrs(
    client: &SftpClient,
    path: &str,
    preserve_permissions: bool,
    mode: Option<u32>,
    preserve_mtime: bool,
    mtime: Option<SystemTime>,
) {
    let mut attrs = FileAttributes::empty();
    let mut any = false;
    if preserve_permissions && let Some(m) = mode {
        attrs.permissions = Some(m & 0o7777);
        any = true;
    }
    if preserve_mtime && let Some(t) = mtime {
        let (secs, _) = mtime_parts(Some(t));
        let secs = secs.min(u32::MAX as u64) as u32;
        attrs.mtime = Some(secs);
        attrs.atime = Some(secs);
        any = true;
    }
    if !any {
        return;
    }
    if let Err(e) = client.raw().setstat(path.to_string(), attrs).await {
        tracing::debug!("failed to preserve remote attributes on {path}: {e}");
    }
}

async fn apply_local_attrs(
    path: &Path,
    preserve_permissions: bool,
    mode: Option<u32>,
    preserve_mtime: bool,
    mtime: Option<SystemTime>,
) {
    let path_display = path.to_string_lossy().into_owned();
    if preserve_mtime && let Some(t) = mtime {
        match tokio::fs::OpenOptions::new().write(true).open(path).await {
            Ok(file) => {
                if let Err(e) = file.set_modified(t).await {
                    tracing::debug!("failed to preserve local mtime on {}: {}", path_display, e);
                }
            }
            Err(e) => {
                tracing::debug!("failed to open {} to preserve mtime: {}", path_display, e);
            }
        }
    }
    #[cfg(unix)]
    if preserve_permissions && let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(m & 0o7777);
        if let Err(e) = tokio::fs::set_permissions(path, perms).await {
            tracing::debug!(
                "failed to preserve local permissions on {}: {}",
                path_display,
                e
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path_display, preserve_permissions, mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_validation_covers_directions() {
        let ok = TransferRequest::upload(["/tmp/a"], "/remote");
        assert!(ok.validate().is_ok());
        let ok = TransferRequest::download(["/remote/a"], "/tmp/out");
        assert!(ok.validate().is_ok());

        let bad = TransferRequest::upload(["/tmp/a"], "/remote").with_endpoint_fingerprint("x");
        assert!(bad.validate().is_ok());

        let mut bad = TransferRequest::upload(["/tmp/a"], "/remote");
        bad.destination = TransferDestination::Local(PathBuf::from("/tmp"));
        assert!(matches!(bad.validate(), Err(SftpError::InvalidConfig(_))));

        let mut bad = TransferRequest::download(["/remote/a"], "/tmp");
        bad.sources = vec![TransferSource::Local(PathBuf::from("/tmp/a"))];
        assert!(matches!(bad.validate(), Err(SftpError::InvalidConfig(_))));

        let mut empty = TransferRequest::upload(["/tmp/a"], "/remote");
        empty.sources.clear();
        assert!(matches!(empty.validate(), Err(SftpError::InvalidConfig(_))));
    }

    #[test]
    fn name_split_and_filepart_helpers() {
        assert_eq!(split_name_extension("foo.bin"), ("foo", ".bin"));
        assert_eq!(split_name_extension("foo"), ("foo", ""));
        assert_eq!(split_name_extension(".hidden"), (".hidden", ""));
        assert_eq!(
            append_filepart(Path::new("/a/foo.bin")),
            PathBuf::from("/a/foo.bin.filepart")
        );
    }
}
