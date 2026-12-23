//! SFTP 后台工作器：通过 `lilac_ssh::Connection::open_sftp` 打开 SFTP 子系统通道，
//! 交给 `lilac_sftp::SftpClient` 做目录/文件操作，并使用 `TransferManager` 执行
//! 分块并行、可断点续传的上传/下载队列。
//!
//! 工作器运行在全局 Tokio 运行时上，通过命令/事件通道与 `SftpView` 通信；
//! 主机密钥确认、缺失密码等交互复用 `ssh_backend::ChannelPrompts`（经应用级对话框）。

use crate::models::VerifyState;
use crate::ssh_backend::{ChannelPrompts, PreparedConnection, UiEvent, describe_ssh_error};
use crate::sync_records::{self, SyncDirection, SyncRecord, SyncRecordFile, SyncSessionMeta};
use crate::toast::ToastKind;
use base64::Engine as _;
use lilac_sftp::{
    ChecksumAlgorithm, ChecksumHasher, ConflictPolicy, EntryKind, FileState, SftpClient,
    SftpConfig, SftpEntry, TransferDirection, TransferEvent, TransferId, TransferManager,
    TransferRequest, TransferView,
};
use lilac_ssh::{Connection, Prompts};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// UI → SFTP 工作器命令。
pub enum SftpWorkerCommand {
    ListDir {
        path: String,
    },
    Mkdir {
        path: String,
    },
    Rename {
        from: String,
        to: String,
    },
    Remove {
        path: String,
        is_dir: bool,
    },
    Upload {
        sources: Vec<PathBuf>,
        dest_dir: String,
        local_dir: PathBuf,
        backup: bool,
        /// 传输完成后自动校验（两端 SHA-256 比对）。
        verify: bool,
    },
    Download {
        sources: Vec<String>,
        local_dir: PathBuf,
        remote_dir: String,
        backup: bool,
        /// 传输完成后自动校验（两端 SHA-256 比对）。
        verify: bool,
    },
    /// 将本地备份文件恢复到远端原始目标路径。
    RestoreFile {
        record_id: String,
        file_index: usize,
        local_path: PathBuf,
        remote_path: String,
    },
    /// 计算一个或多个远端文件/目录的校验值。优先在远端服务器直接计算，
    /// 仅在远端缺少可用工具时回退 SFTP 流式读取。
    Checksum {
        request_id: u64,
        targets: Vec<ChecksumTarget>,
        algorithm: ChecksumAlgorithm,
    },
    CancelBatch {
        id: TransferId,
    },
    CancelAll,
    ClearFinished,
    /// 全局传输中心：设置本会话聚合限速（`None` = 不限速）。
    SetRateLimit {
        bps: Option<u64>,
    },
    /// 全局传输中心：暂停/继续本会话全部传输。
    SetPaused {
        paused: bool,
    },
    Retry,
    /// 读取远端文件到内存供内置编辑器/外部打开（所有类型；超过上限只回前缀）。
    ReadTextFile {
        request_id: u64,
        path: String,
    },
    /// 读取远端文件到内存供图片/Markdown 预览（原始字节，上限见 MAX_PREVIEW_FILE_BYTES）。
    ReadPreviewFile {
        request_id: u64,
        path: String,
    },
    /// 打包上传：本地把选中项打成 tar.gz，单个文件走现有传输管线上传，
    /// 校验一致后在远端当前目录解压并删除压缩包。`job_id` 与进度/完成事件配对。
    PackUpload {
        job_id: u64,
        sources: Vec<PathBuf>,
        remote_dir: String,
        archive_name: String,
        /// 解压后位于远端目录下的顶层条目名（解压成功与否的落点校验用）。
        top_names: Vec<String>,
    },
    /// 把编辑后的文本写回远端文件（可选先备份将被覆盖的旧文件）。
    WriteTextFile {
        request_id: u64,
        path: String,
        content: Vec<u8>,
        backup: bool,
        /// 同步记录中的本地目录标记（与上传一致，取当前本地面板目录）。
        local_dir: PathBuf,
    },
}

/// 内置编辑器可完整载入编辑的最大远端/本地文件字节数；更大的文件只载入
/// 前缀作只读预览（二进制文件则以十六进制只读预览）。
pub const MAX_TEXT_FILE_BYTES: usize = 5 * 1024 * 1024;

/// 图片/Markdown 预览最多载入的字节数（本地与远端一致；超过只回前缀并标记截断）。
pub const MAX_PREVIEW_FILE_BYTES: usize = 32 * 1024 * 1024;

/// 编辑器读取远端文件的结果：原始字节（最多 [`MAX_TEXT_FILE_BYTES`] 字节）
/// 及是否被截断（远端文件比返回内容更大）。分类（可编辑文本/二进制预览）
/// 由 UI 层根据字节内容判断。
#[derive(Clone, Debug)]
pub struct EditorFileContent {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// 一个待计算校验值的目标（文件或目录）。
#[derive(Clone, Debug)]
pub struct ChecksumTarget {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

/// 校验值计算方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChecksumMethod {
    /// 在远端服务器上直接计算，仅回传摘要。
    Remote,
    /// 远端缺少系统校验工具，已上传并调用内置 `~/.local/bin/lilac-sum` 助手。
    RemoteHelper,
    /// 远端缺少可用工具且无法上传助手，回退为 SFTP 流式读取（会消耗带宽）。
    SftpStream,
}

/// 单个文件校验值计算结果。
#[derive(Clone, Debug)]
pub struct ChecksumFileResult {
    pub name: String,
    pub path: String,
    pub size: Option<u64>,
    pub digest: Option<String>,
    pub error: Option<String>,
    /// 文件所属的选中目录名（用于计算/展示目录汇总校验值）。
    pub folder: Option<String>,
    /// 是否为选中目录的汇总校验值。
    pub folder_summary: bool,
}

/// 远端目录项（已转换为 UI 友好格式）。
#[derive(Clone, Debug)]
pub struct RemoteEntryRow {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified_ms: Option<i64>,
    pub mode: Option<u32>,
    pub type_label: String,
}

/// SFTP 工作器 → UI 事件。
pub enum SftpWorkerEvent {
    Connected {
        home: String,
    },
    ConnectFailed {
        message: String,
    },
    /// 已建立的连接被远端关闭（或底层连接失效）；工作器已清理会话等待重试。
    Disconnected {
        message: String,
    },
    Listing {
        path: String,
        entries: Vec<RemoteEntryRow>,
        error: Option<String>,
    },
    OperationDone {
        /// `None` 表示刷新当前远端目录；`Some("")` 表示不刷新。
        refresh_path: Option<String>,
        toast: Option<(ToastKind, String, String)>,
    },
    Transfers {
        snapshot: Vec<TransferView>,
    },
    /// 单个文件的传输后校验状态更新（Checking → 终态）。
    TransferVerified {
        batch: TransferId,
        file_key: u64,
        state: VerifyState,
    },
    /// 同步记录索引发生变化（新建记录 / 恢复完成）。
    SyncRecordsChanged,
    /// 最近一次 keepalive 往返测得的延迟（`None` = 尚未测得/本次失败/已断开）。
    Latency {
        latency_ms: Option<u32>,
    },
    /// 远程恢复单个备份文件的结果。
    RecordRestoreFinished {
        record_id: String,
        file_index: usize,
        result: Result<(), String>,
    },
    /// 远端文件校验值计算完成。
    ChecksumFinished {
        request_id: u64,
        algorithm: ChecksumAlgorithm,
        method: ChecksumMethod,
        results: Vec<ChecksumFileResult>,
    },
    /// 内置编辑器读取远端文件完成（原始字节；分类由 UI 层判断）。
    TextLoaded {
        request_id: u64,
        path: String,
        result: Result<EditorFileContent, String>,
    },
    /// 图片/Markdown 预览读取远端文件完成（原始字节）。
    PreviewLoaded {
        request_id: u64,
        path: String,
        result: Result<EditorFileContent, String>,
    },
    /// 内置编辑器写回远端文本完成。
    TextSaved {
        request_id: u64,
        path: String,
        result: Result<(), String>,
    },
    /// 打包上传进度（阶段文案；`percent` 仅本地打包阶段有）。
    PackProgress {
        job_id: u64,
        message: String,
        percent: Option<u32>,
    },
    /// 打包上传结束：`Ok` 为完成统计文案，`Err` 为失败原因（远端压缩包去留见文案）。
    PackFinished {
        job_id: u64,
        result: Result<String, String>,
    },
    /// 本地临时文件被外部编辑器修改（由 SftpView 的监听线程投递），需写回远端。
    ExternalFileEdited {
        remote_path: String,
        content: Vec<u8>,
    },
}

fn system_time_to_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn entry_type_label(entry: &SftpEntry) -> String {
    let kind = match entry.kind {
        EntryKind::Dir => "文件夹",
        EntryKind::File => "文件",
        EntryKind::Symlink => "链接",
        EntryKind::Other => "其他",
    };
    match entry.mode {
        Some(mode) => format!("{kind} {:o}", mode & 0o777),
        None => kind.to_string(),
    }
}

fn convert_entries(entries: Vec<SftpEntry>) -> Vec<RemoteEntryRow> {
    let mut rows: Vec<RemoteEntryRow> = entries
        .into_iter()
        .filter(|e| e.name != "." && e.name != "..")
        .map(|e| {
            let type_label = entry_type_label(&e);
            RemoteEntryRow {
                is_dir: e.kind == EntryKind::Dir,
                is_symlink: e.is_symlink || e.kind == EntryKind::Symlink,
                size: e.size,
                modified_ms: e.modified.map(system_time_to_ms),
                mode: e.mode,
                type_label,
                name: e.name,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    rows
}

async fn establish(
    prepared: &PreparedConnection,
    prompts: Arc<dyn Prompts>,
    config: SftpConfig,
) -> Result<(Connection, Arc<SftpClient>, String), String> {
    let mut connection = Connection::connect(
        prepared.route.clone(),
        prepared.options.clone(),
        prompts.clone(),
    )
    .await
    .map_err(|e| describe_ssh_error(&e))?;

    match connection
        .authenticate(&prepared.username, &prepared.methods, prompts)
        .await
    {
        Ok(outcome) if outcome.is_success() => {}
        Ok(outcome) => {
            let _ = connection.disconnect().await;
            let allowed = if outcome.remaining_methods.is_empty() {
                String::new()
            } else {
                format!("（服务器允许：{}）", outcome.remaining_methods.join(", "))
            };
            return Err(format!(
                "认证失败：用户名、密码或凭据被服务器拒绝。{allowed}"
            ));
        }
        Err(err) => {
            let message = describe_ssh_error(&err);
            let _ = connection.disconnect().await;
            return Err(message);
        }
    }

    let channel = match connection.open_sftp().await {
        Ok(channel) => channel,
        Err(err) => {
            let message = format!("打开 SFTP 子系统失败：{err}");
            let _ = connection.disconnect().await;
            return Err(message);
        }
    };
    let stream = channel.into_stream();
    let client = match SftpClient::new(stream, config).await {
        Ok(client) => Arc::new(client),
        Err(err) => {
            let message = format!("启动 SFTP 会话失败：{err}");
            let _ = connection.disconnect().await;
            return Err(message);
        }
    };
    let home = client
        .realpath(".")
        .await
        .unwrap_or_else(|_| "/".to_string());
    Ok((connection, client, home))
}

/// 列目录并回发 `Listing` 事件；返回是否成功（失败时调用方可检查连接是否已断开）。
async fn list_dir(
    client: &Arc<SftpClient>,
    path: &str,
    event_tx: &UnboundedSender<SftpWorkerEvent>,
) -> bool {
    match client.list_dir(path).await {
        Ok(entries) => {
            let _ = event_tx.send(SftpWorkerEvent::Listing {
                path: path.to_string(),
                entries: convert_entries(entries),
                error: None,
            });
            true
        }
        Err(err) => {
            let _ = event_tx.send(SftpWorkerEvent::Listing {
                path: path.to_string(),
                entries: Vec::new(),
                error: Some(format!("无法读取远程目录：{err}")),
            });
            false
        }
    }
}

/// 读取远端文件供编辑器打开：任意类型均可，多读 1 字节探测是否超限，
/// 超限时只返回上限内的前缀并标记 `truncated`（由 UI 显示只读预览）。
async fn read_remote_editor_file(
    client: &Arc<SftpClient>,
    path: &str,
) -> Result<EditorFileContent, String> {
    let mut bytes = client
        .read_file_prefix(path, MAX_TEXT_FILE_BYTES + 1)
        .await
        .map_err(|e| format!("读取远端文件失败：{e}"))?;
    let truncated = bytes.len() > MAX_TEXT_FILE_BYTES;
    if truncated {
        bytes.truncate(MAX_TEXT_FILE_BYTES);
    }
    Ok(EditorFileContent { bytes, truncated })
}

/// 读取远端文件供预览（上限 [`MAX_PREVIEW_FILE_BYTES`]，超过只回前缀并标记截断）。
async fn read_remote_preview_file(
    client: &Arc<SftpClient>,
    path: &str,
) -> Result<EditorFileContent, String> {
    let mut bytes = client
        .read_file_prefix(path, MAX_PREVIEW_FILE_BYTES + 1)
        .await
        .map_err(|e| format!("读取远端文件失败：{e}"))?;
    let truncated = bytes.len() > MAX_PREVIEW_FILE_BYTES;
    if truncated {
        bytes.truncate(MAX_PREVIEW_FILE_BYTES);
    }
    Ok(EditorFileContent { bytes, truncated })
}

/// 把编辑后的文本写回远端：可选先按同步记录规则备份将被覆盖的旧文件，
/// 再经临时本地文件上传（与远端恢复相同的 `upload_file_from` 路径）。
async fn write_remote_text(
    client: &Arc<SftpClient>,
    sync_meta: &SyncSessionMeta,
    path: &str,
    content: &[u8],
    backup: bool,
    local_dir: &Path,
    event_tx: &UnboundedSender<SftpWorkerEvent>,
) -> Result<(), String> {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    // 临时文件名与目标文件名一致，使上传备份按正确目标判定/备份。
    let base = path.rsplit('/').next().unwrap_or("file.txt");
    let temp_dir = std::env::temp_dir().join(format!("lilac-editor-save-{suffix}"));
    let temp_local = temp_dir.join(base);
    let cleanup = |dir: PathBuf, file: PathBuf| async move {
        let _ = tokio::fs::remove_file(&file).await;
        let _ = tokio::fs::remove_dir(&dir).await;
    };
    if tokio::fs::create_dir_all(&temp_dir).await.is_err()
        || tokio::fs::write(&temp_local, content).await.is_err()
    {
        return Err("写入临时文件失败，无法保存。".into());
    }
    let dest_dir = match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => path[..idx].to_string(),
    };
    if backup {
        match prepare_upload_backup(
            client,
            sync_meta,
            std::slice::from_ref(&temp_local),
            &dest_dir,
            local_dir,
        )
        .await
        {
            Ok(Some(record)) => {
                if let Err(err) = sync_records::append_record(&sync_meta.data_dir, record) {
                    cleanup(temp_dir.clone(), temp_local.clone()).await;
                    return Err(format!("已取消保存：同步记录写入失败：{err}"));
                }
                let _ = event_tx.send(SftpWorkerEvent::SyncRecordsChanged);
            }
            Ok(None) => {}
            Err(err) => {
                cleanup(temp_dir.clone(), temp_local.clone()).await;
                return Err(format!("备份失败，已取消保存：{err}"));
            }
        }
    }
    let result = client
        .upload_file_from(&temp_local, path, None)
        .await
        .map(|_| ())
        .map_err(|e| format!("写回远端文件失败：{e}"));
    cleanup(temp_dir.clone(), temp_local.clone()).await;
    result
}

/// 拆除当前会话：停转发器、停延迟探测、取消未完成传输、断开 SSH（重复调用安全）。
async fn teardown_sftp_session(
    conn: &mut Option<Arc<Connection>>,
    client: &mut Option<Arc<SftpClient>>,
    manager: &mut Option<TransferManager>,
    forwarder_stop: &mut Option<tokio::sync::oneshot::Sender<()>>,
    verifier_stop: &mut Option<tokio::sync::oneshot::Sender<()>>,
    latency_handle: &mut Option<tokio::task::JoinHandle<()>>,
) {
    if let Some(handle) = latency_handle.take() {
        handle.abort();
    }
    if let Some(stop) = verifier_stop.take() {
        let _ = stop.send(());
    }
    if let Some(stop) = forwarder_stop.take() {
        let _ = stop.send(());
    }
    if let Some(mgr) = manager.take() {
        mgr.cancel_all();
    }
    *client = None;
    if let Some(connection) = conn.take() {
        let _ = connection.disconnect().await;
    }
}

const DISCONNECTED_MESSAGE: &str =
    "与远端主机的连接已断开（服务器已关闭连接）。可点击右上角「重新连接」再次连接。";

fn operation_toast(
    result: Result<(), lilac_sftp::SftpError>,
    success_title: &str,
    success_message: String,
    error_title: &str,
) -> (Option<String>, Option<(ToastKind, String, String)>) {
    match result {
        Ok(()) => (
            None,
            Some((
                ToastKind::Success,
                success_title.to_string(),
                success_message,
            )),
        ),
        Err(err) => (
            Some(String::new()),
            Some((ToastKind::Error, error_title.to_string(), format!("{err}"))),
        ),
    }
}

/// 启动本连接的延迟探测任务（状态栏显示；会话拆除时 abort，UI 接收端关闭时自停）。
fn spawn_sftp_latency_reporter(
    conn: Arc<Connection>,
    event_tx: UnboundedSender<SftpWorkerEvent>,
) -> tokio::task::JoinHandle<()> {
    crate::ssh_backend::spawn_latency_reporter(conn, move |latency_ms| {
        event_tx
            .send(SftpWorkerEvent::Latency { latency_ms })
            .is_ok()
    })
}

fn spawn_transfer_forwarder(
    manager: TransferManager,
    event_tx: UnboundedSender<SftpWorkerEvent>,
    app_event_tx: UnboundedSender<UiEvent>,
    session_id: u64,
    session_label: String,
    verify_enabled: Arc<AtomicBool>,
) -> tokio::sync::oneshot::Sender<()> {
    let mut rx = manager.subscribe();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let mut dirty = true;
        let mut ticker = tokio::time::interval(Duration::from_millis(120));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                event = rx.recv() => {
                    match event {
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            dirty = true;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = ticker.tick() => {
                    if dirty {
                        dirty = false;
                        let snapshot = manager.snapshot();
                        // 双写：SftpView 队列面板一份（标签关了就失败，无妨），
                        // App 全局传输中心一份（失败 = App 已退出，才停止）。
                        let _ = event_tx.send(SftpWorkerEvent::Transfers {
                            snapshot: snapshot.clone(),
                        });
                        let sent = app_event_tx.send(UiEvent::TransfersUpdated {
                            session_id,
                            label: session_label.clone(),
                            verify_enabled: verify_enabled.load(Ordering::Relaxed),
                            snapshot,
                        });
                        if sent.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });
    stop_tx
}

/// 纯函数：由两端摘要得出校验结果（便于单测）。
fn verify_outcome(
    local: Option<String>,
    remote: Option<String>,
    remote_error: Option<String>,
) -> VerifyState {
    match (local, remote) {
        (Some(l), Some(r)) if l == r => VerifyState::Ok { digest: r },
        (Some(l), Some(r)) => VerifyState::Mismatch {
            local: l,
            remote: r,
        },
        (_, None) => {
            VerifyState::Unavailable(remote_error.unwrap_or_else(|| "远端未返回文件摘要".into()))
        }
        (None, _) => VerifyState::Unavailable("无法读取本地文件计算摘要".into()),
    }
}

/// 流式计算本地文件 SHA-256（不把整文件载入内存）。
async fn local_file_sha256(path: &str) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut hasher = ChecksumHasher::new(ChecksumAlgorithm::Sha256);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return None,
        }
    }
    Some(hasher.finalize_hex())
}

/// 校验单个已完成文件：本地流式算摘要 + 远端摘要（优先服务器直算，
/// 工具缺失时回退 `lilac-sum` 助手或 SFTP 流式，见 `checksum_remote_or_fallback`）。
async fn verify_completed_file(
    conn: Option<&Connection>,
    client: &Arc<SftpClient>,
    direction: TransferDirection,
    source: &str,
    target: &str,
) -> VerifyState {
    let (local_path, remote_path) = match direction {
        // 上传：源是本地、目标是远端；下载反之。
        TransferDirection::Upload => (source, target),
        TransferDirection::Download => (target, source),
    };
    let local = local_file_sha256(local_path).await;
    let name = remote_path
        .rsplit('/')
        .next()
        .unwrap_or(remote_path)
        .to_string();
    let (_method, results) = checksum_remote_or_fallback(
        conn,
        client,
        vec![ChecksumTarget {
            name,
            path: remote_path.to_string(),
            is_dir: false,
        }],
        ChecksumAlgorithm::Sha256,
    )
    .await;
    let (remote, remote_error) = match results.into_iter().next() {
        Some(r) => (r.digest, r.error),
        None => (None, None),
    };
    verify_outcome(local, remote, remote_error)
}

/// 监听批次完成事件，为每个成功文件做传输后校验；结果同时发给 SftpView
/// （队列面板徽标）与 App 级 UiEvent 通道（全局传输中心镜像）。
fn spawn_transfer_verifier(
    manager: TransferManager,
    conn: Option<Arc<Connection>>,
    client: Arc<SftpClient>,
    verify_enabled: Arc<AtomicBool>,
    event_tx: UnboundedSender<SftpWorkerEvent>,
    app_event_tx: UnboundedSender<UiEvent>,
    session_id: u64,
) -> tokio::sync::oneshot::Sender<()> {
    let mut rx = manager.subscribe();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                _ = &mut stop_rx => break,
                event = rx.recv() => match event {
                    Ok(e) => e,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            };
            let TransferEvent::BatchFinished { id, result } = event else {
                continue;
            };
            if !verify_enabled.load(Ordering::Relaxed) || result.files_completed == 0 {
                continue;
            }
            let Some(view) = manager.snapshot().into_iter().find(|v| v.id == id) else {
                continue;
            };
            let direction = view.direction;
            for file in view.files {
                if file.state != FileState::Completed {
                    continue;
                }
                let file_key = file.file_id.0;
                let _ = event_tx.send(SftpWorkerEvent::TransferVerified {
                    batch: id,
                    file_key,
                    state: VerifyState::Checking,
                });
                let _ = app_event_tx.send(UiEvent::TransferVerified {
                    session_id,
                    batch: id,
                    file_key,
                    state: VerifyState::Checking,
                });
                let state = verify_completed_file(
                    conn.as_deref(),
                    &client,
                    direction,
                    &file.source,
                    &file.target,
                )
                .await;
                let _ = event_tx.send(SftpWorkerEvent::TransferVerified {
                    batch: id,
                    file_key,
                    state: state.clone(),
                });
                let _ = app_event_tx.send(UiEvent::TransferVerified {
                    session_id,
                    batch: id,
                    file_key,
                    state,
                });
            }
        }
    });
    stop_tx
}

fn join_remote_dir(dir: &str, name: &str) -> String {
    let dir = dir.trim_end_matches('/');
    if name.starts_with('/') {
        name.to_string()
    } else if dir.is_empty() {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn remote_basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
}

fn local_join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in rel.split('/') {
        if !part.is_empty() {
            out.push(part);
        }
    }
    out
}

/// 枚举一次上传在远端的目标路径：(本地文件, 记录显示名, 远端目标路径)。
fn collect_upload_targets(
    local_path: &Path,
    dest_dir: &str,
    out: &mut Vec<(PathBuf, String, String)>,
) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(local_path)
        .map_err(|e| format!("无法读取本地文件 {}：{e}", local_path.display()))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Ok(());
    }
    let root_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if root_name.is_empty() {
        return Err(format!("无效的本地路径：{}", local_path.display()));
    }
    if ft.is_file() {
        out.push((
            local_path.to_path_buf(),
            root_name.clone(),
            join_remote_dir(dest_dir, &root_name),
        ));
        return Ok(());
    }
    if !ft.is_dir() {
        return Ok(());
    }
    let mut stack = vec![(local_path.to_path_buf(), root_name)];
    while let Some((dir_path, rel_prefix)) = stack.pop() {
        let read = std::fs::read_dir(&dir_path)
            .map_err(|e| format!("无法读取本地目录 {}：{e}", dir_path.display()))?;
        let mut entries: Vec<_> = read.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if out.len() >= 20_000 {
                return Err("文件数量超过 20000，已取消备份以防占用过多空间。".into());
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            let rel = format!("{rel_prefix}/{name}");
            if ft.is_dir() {
                stack.push((path, rel));
            } else if ft.is_file() {
                let target = join_remote_dir(dest_dir, &rel);
                out.push((path, rel, target));
            }
        }
    }
    Ok(())
}

/// 枚举一次下载会写入的本地目标路径：(远端文件, 记录显示名, 本地目标路径, 远端大小)。
async fn collect_remote_targets(
    client: &Arc<SftpClient>,
    remote_path: &str,
    local_dir: &Path,
    out: &mut Vec<(String, String, String, u64)>,
) -> Result<(), String> {
    let meta = client
        .symlink_metadata(remote_path)
        .await
        .map_err(|e| format!("无法读取远端路径 {remote_path}：{e}"))?;
    if meta.is_symlink || meta.kind == EntryKind::Symlink {
        return Ok(());
    }
    let root_name = remote_basename(remote_path);
    if root_name.is_empty() || root_name == "." || root_name == ".." {
        return Err(format!("无效的远端路径：{remote_path}"));
    }
    if meta.kind == EntryKind::File {
        let target = local_dir.join(&root_name);
        out.push((
            remote_path.to_string(),
            root_name,
            target.to_string_lossy().into_owned(),
            meta.size,
        ));
        return Ok(());
    }
    if meta.kind != EntryKind::Dir {
        return Ok(());
    }
    let mut stack = vec![(remote_path.to_string(), root_name)];
    while let Some((dir_path, rel_prefix)) = stack.pop() {
        let mut entries = client
            .list_dir(&dir_path)
            .await
            .map_err(|e| format!("无法列出远端目录 {dir_path}：{e}"))?;
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            if out.len() >= 20_000 {
                return Err("文件数量超过 20000，已取消备份以防占用过多空间。".into());
            }
            if entry.is_symlink || entry.kind == EntryKind::Symlink {
                continue;
            }
            let name = entry.name.clone();
            let rel = format!("{rel_prefix}/{name}");
            let child_remote = join_remote_dir(&dir_path, &name);
            if entry.kind == EntryKind::Dir {
                stack.push((child_remote, rel));
            } else if entry.kind == EntryKind::File {
                let target = local_join_rel(local_dir, &rel);
                out.push((
                    child_remote,
                    rel,
                    target.to_string_lossy().into_owned(),
                    entry.size,
                ));
            }
        }
    }
    Ok(())
}

async fn prepare_upload_backup(
    client: &Arc<SftpClient>,
    meta: &SyncSessionMeta,
    sources: &[PathBuf],
    dest_dir: &str,
    local_dir: &Path,
) -> Result<Option<SyncRecord>, String> {
    let mut targets = Vec::new();
    for source in sources {
        collect_upload_targets(source, dest_dir, &mut targets)?;
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let record_id = sync_records::new_record_id();
    let rec_dir = sync_records::record_dir(&meta.data_dir, &record_id);
    let mut files = Vec::with_capacity(targets.len());
    let mut backup_bytes = 0u64;
    let mut backup_idx = 0usize;
    for (local_path, rel_name, remote_target) in targets {
        let size = tokio::fs::metadata(&local_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let existing = match client.metadata(&remote_target).await {
            Ok(m) => m.kind == EntryKind::File,
            Err(e) if e.is_not_found() => false,
            Err(e) => {
                let _ = tokio::fs::remove_dir_all(&rec_dir).await;
                return Err(format!("检查远端目标 {remote_target} 失败：{e}"));
            }
        };
        let mut backed_up = false;
        let mut backup_rel = None;
        let mut backup_size = None;
        if existing {
            let basename = remote_basename(&remote_target);
            let rel = format!("files/{backup_idx:03}/{basename}");
            backup_idx += 1;
            let abs = rec_dir.join(&rel);
            if let Err(e) = client.download_file_to(&remote_target, &abs).await {
                let _ = tokio::fs::remove_dir_all(&rec_dir).await;
                return Err(format!("备份远端文件 {remote_target} 失败：{e}"));
            }
            let bsize = tokio::fs::metadata(&abs)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            backup_bytes += bsize;
            backed_up = true;
            backup_rel = Some(rel);
            backup_size = Some(bsize);
        }
        files.push(SyncRecordFile {
            name: rel_name,
            source: local_path.to_string_lossy().into_owned(),
            target: remote_target,
            size,
            backed_up,
            backup_rel,
            backup_size,
            restored_at: None,
        });
    }
    Ok(Some(SyncRecord {
        id: record_id,
        created_at: sync_records::now_ms(),
        direction: SyncDirection::Upload,
        host_id: meta.host_id.clone(),
        host_label: meta.host_label.clone(),
        address: meta.address.clone(),
        port: meta.port,
        username: meta.username.clone(),
        remote_dir: dest_dir.to_string(),
        local_dir: local_dir.to_string_lossy().into_owned(),
        files,
        backup_bytes,
        restored_at: None,
    }))
}

async fn prepare_download_backup(
    client: &Arc<SftpClient>,
    meta: &SyncSessionMeta,
    sources: &[String],
    local_dir: &Path,
    remote_dir: &str,
) -> Result<Option<SyncRecord>, String> {
    let mut targets = Vec::new();
    for source in sources {
        collect_remote_targets(client, source, local_dir, &mut targets).await?;
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let record_id = sync_records::new_record_id();
    let rec_dir = sync_records::record_dir(&meta.data_dir, &record_id);
    let mut files = Vec::with_capacity(targets.len());
    let mut backup_bytes = 0u64;
    let mut backup_idx = 0usize;
    for (remote_path, rel_name, local_target, remote_size) in targets {
        let local_path = PathBuf::from(&local_target);
        let (existing, _) = match tokio::fs::symlink_metadata(&local_path).await {
            Ok(m) if m.is_file() => (true, m.len()),
            Ok(_) => (false, 0),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, 0),
            Err(e) => {
                let _ = tokio::fs::remove_dir_all(&rec_dir).await;
                return Err(format!("检查本地目标 {} 失败：{e}", local_path.display()));
            }
        };
        let mut backed_up = false;
        let mut backup_rel = None;
        let mut backup_size = None;
        if existing {
            let basename = local_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| remote_basename(&remote_path));
            let rel = format!("files/{backup_idx:03}/{basename}");
            backup_idx += 1;
            let abs = rec_dir.join(&rel);
            if let Some(parent) = abs.parent() {
                if let Err(e) = tokio::fs::create_dir_all(parent).await {
                    let _ = tokio::fs::remove_dir_all(&rec_dir).await;
                    return Err(format!("无法创建备份目录：{e}"));
                }
            }
            if let Err(e) = tokio::fs::copy(&local_path, &abs).await {
                let _ = tokio::fs::remove_dir_all(&rec_dir).await;
                return Err(format!("备份本地文件 {} 失败：{e}", local_path.display()));
            }
            let bsize = tokio::fs::metadata(&abs)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            backup_bytes += bsize;
            backed_up = true;
            backup_rel = Some(rel);
            backup_size = Some(bsize);
        }
        files.push(SyncRecordFile {
            name: rel_name,
            source: remote_path,
            target: local_target,
            size: remote_size,
            backed_up,
            backup_rel,
            backup_size,
            restored_at: None,
        });
    }
    Ok(Some(SyncRecord {
        id: record_id,
        created_at: sync_records::now_ms(),
        direction: SyncDirection::Download,
        host_id: meta.host_id.clone(),
        host_label: meta.host_label.clone(),
        address: meta.address.clone(),
        port: meta.port,
        username: meta.username.clone(),
        remote_dir: remote_dir.to_string(),
        local_dir: local_dir.to_string_lossy().into_owned(),
        files,
        backup_bytes,
        restored_at: None,
    }))
}

// ------------------------------------------------------------------ 校验值：远端命令优先

const REMOTE_HELPER_VERSION: &str = concat!("lilac-sum ", env!("CARGO_PKG_VERSION"));

/// Embedded static helpers uploaded to remotes that have no system checksum tools.
const HELPER_LINUX_X86_64: &[u8] = include_bytes!("../packaging/remote/lilac-sum-linux-x86_64");
const HELPER_LINUX_AARCH64: &[u8] = include_bytes!("../packaging/remote/lilac-sum-linux-aarch64");

#[derive(Clone, Debug, PartialEq, Eq)]
enum PosixHashTool {
    Gnu(&'static str),
    Shasum(&'static str),
    BsdMd5,
    /// 上传到远端 `~/.local/bin/lilac-sum` 的内置校验助手。
    Uploaded(String),
}

impl PosixHashTool {
    fn single_file_command(&self, quoted_path: &str, algorithm: ChecksumAlgorithm) -> String {
        match self {
            PosixHashTool::Gnu(tool) => format!("{tool} -- {quoted_path}"),
            PosixHashTool::Shasum(flag) => format!("shasum -a {flag} -- {quoted_path}"),
            PosixHashTool::BsdMd5 => format!("md5 -r {quoted_path}"),
            PosixHashTool::Uploaded(path) => format!(
                "{} --algo {} -- {quoted_path}",
                shell_quote(path),
                algorithm_key(algorithm)
            ),
        }
    }

    fn dir_command(&self, quoted_dir: &str, algorithm: ChecksumAlgorithm) -> String {
        match self {
            PosixHashTool::Gnu(tool) => {
                format!("find {quoted_dir} -type f -exec {tool} -- {{}} +")
            }
            PosixHashTool::Shasum(flag) => {
                format!("find {quoted_dir} -type f -exec shasum -a {flag} -- {{}} +")
            }
            PosixHashTool::BsdMd5 => {
                format!("find {quoted_dir} -type f -exec md5 -r {{}} +")
            }
            PosixHashTool::Uploaded(path) => format!(
                "{} --algo {} -- {quoted_dir}",
                shell_quote(path),
                algorithm_key(algorithm)
            ),
        }
    }
}

fn algorithm_key(algorithm: ChecksumAlgorithm) -> &'static str {
    match algorithm {
        ChecksumAlgorithm::Md5 => "md5",
        ChecksumAlgorithm::Sha1 => "sha1",
        ChecksumAlgorithm::Sha256 => "sha256",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteHelperPlatform {
    LinuxX8664,
    LinuxAarch64,
}

impl RemoteHelperPlatform {
    fn binary(self) -> &'static [u8] {
        match self {
            RemoteHelperPlatform::LinuxX8664 => HELPER_LINUX_X86_64,
            RemoteHelperPlatform::LinuxAarch64 => HELPER_LINUX_AARCH64,
        }
    }
}

fn parse_remote_platform(stdout: &str) -> Option<RemoteHelperPlatform> {
    let mut lines = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let os = lines.next()?.to_ascii_lowercase();
    let arch = lines.next()?.to_ascii_lowercase();
    match (os.as_str(), arch.as_str()) {
        ("linux", "x86_64" | "amd64") => Some(RemoteHelperPlatform::LinuxX8664),
        ("linux", "aarch64" | "arm64") => Some(RemoteHelperPlatform::LinuxAarch64),
        _ => None,
    }
}

async fn detect_remote_platform(conn: &Connection) -> Option<RemoteHelperPlatform> {
    let output = conn
        .execute("uname -s 2>/dev/null; uname -m 2>/dev/null")
        .await
        .ok()?;
    parse_remote_platform(&String::from_utf8_lossy(&output.stdout))
}

async fn ensure_remote_helper(
    conn: &Connection,
    client: &Arc<SftpClient>,
    platform: RemoteHelperPlatform,
) -> Option<String> {
    let home = client
        .realpath(".")
        .await
        .unwrap_or_else(|_| "/".to_string());
    let home = home.trim().trim_end_matches('/');
    let remote_path = if home.is_empty() {
        "/.local/bin/lilac-sum".to_string()
    } else {
        format!("{home}/.local/bin/lilac-sum")
    };
    let quoted = shell_quote(&remote_path);

    // Reuse an already-uploaded helper when its version matches.
    let check = format!("if [ -x {quoted} ]; then {quoted} --version; fi");
    let existing = conn
        .execute(&check)
        .await
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    if existing
        .lines()
        .any(|line| line.trim() == REMOTE_HELPER_VERSION)
    {
        return Some(remote_path);
    }

    // Upload to a unique temporary name, then atomically move into place.
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let temp_remote = format!("{remote_path}.tmp-{suffix}");
    let temp_local = std::env::temp_dir().join(format!("lilac-sum-upload-{suffix}"));
    if tokio::fs::write(&temp_local, platform.binary())
        .await
        .is_err()
    {
        return None;
    }
    let upload_result = client
        .upload_file_from(&temp_local, &temp_remote, Some(0o700))
        .await;
    let _ = tokio::fs::remove_file(&temp_local).await;
    if upload_result.is_err() {
        let _ = conn
            .execute(&format!("rm -f {}", shell_quote(&temp_remote)))
            .await;
        return None;
    }
    let temp_quoted = shell_quote(&temp_remote);
    let finalize = format!("chmod 700 {temp_quoted} && mv -f {temp_quoted} {quoted}");
    // Some SSH servers do not report exit-status consistently; always verify
    // the helper by executing `--version` at its final path instead.
    let _ = conn.execute(&finalize).await;
    // A freshly uploaded executable can briefly fail with ETXTBSY on some
    // filesystems; retry verification a few times.
    for attempt in 0..5 {
        if let Ok(verify) = conn.execute(&format!("{quoted} --version")).await
            && String::from_utf8_lossy(&verify.stdout)
                .lines()
                .any(|line| line.trim() == REMOTE_HELPER_VERSION)
        {
            return Some(remote_path);
        }
        if attempt < 4 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let _ = conn.execute(&format!("rm -f {temp_quoted}")).await;
    None
}

#[derive(Clone, Default)]
struct TargetHashOutput {
    hashes: Vec<(String, String)>,
    error: Option<String>,
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn powershell_encoded_command(script: &str) -> String {
    let mut utf16 = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

fn windows_sftp_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if path.starts_with('/')
        && bytes.len() >= 4
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes[3] == b'/' || bytes[3] == b'\\')
    {
        path[1..].replace('/', "\\")
    } else {
        path.replace('/', "\\")
    }
}

fn algorithm_hex_len(algorithm: ChecksumAlgorithm) -> usize {
    match algorithm {
        ChecksumAlgorithm::Md5 => 32,
        ChecksumAlgorithm::Sha1 => 40,
        ChecksumAlgorithm::Sha256 => 64,
    }
}

fn parse_hash_line(line: &str, algorithm: ChecksumAlgorithm) -> Option<(String, String)> {
    let line = line.trim_end_matches('\r');
    // GNU coreutils prefixes lines for filenames containing backslash/newline
    // with a backslash. Strip the marker; normal paths are unaffected.
    let line = line.strip_prefix('\\').unwrap_or(line);
    let hex_len = algorithm_hex_len(algorithm);
    if line.len() < hex_len + 2 {
        return None;
    }
    let (digest, rest) = line.split_at(hex_len);
    if !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if !rest.chars().next()?.is_whitespace() {
        return None;
    }
    let path = rest
        .strip_prefix("  ")
        .or_else(|| rest.strip_prefix('\t'))
        .or_else(|| rest.strip_prefix(' '))
        .unwrap_or(rest)
        .to_string();
    if path.is_empty() {
        return None;
    }
    Some((digest.to_ascii_lowercase(), path))
}

fn parse_target_hash_output(
    stdout: &[u8],
    targets: &[ChecksumTarget],
    algorithm: ChecksumAlgorithm,
) -> (Vec<TargetHashOutput>, bool) {
    let mut outputs = vec![TargetHashOutput::default(); targets.len()];
    let mut current: Option<usize> = None;
    let mut saw_marker = false;
    let text = String::from_utf8_lossy(stdout);
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("__LILAC_BEGIN__:") {
            saw_marker = true;
            current = rest.trim().parse::<usize>().ok();
            continue;
        }
        if let Some(rest) = line.strip_prefix("__LILAC_END__:") {
            saw_marker = true;
            let _ = rest;
            current = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("__LILAC_ERROR__:") {
            saw_marker = true;
            if let Some((idx, msg)) = rest.split_once(':')
                && let Ok(idx) = idx.parse::<usize>()
                && let Some(output) = outputs.get_mut(idx)
            {
                output.error = Some(msg.trim().to_string());
            }
            continue;
        }
        if let Some(idx) = current
            && let Some(output) = outputs.get_mut(idx)
            && let Some((digest, path)) = parse_hash_line(line, algorithm)
        {
            output.hashes.push((digest, path));
        }
    }
    (outputs, saw_marker)
}

fn parse_posix_tools(stdout: &str, algorithm: ChecksumAlgorithm) -> Option<PosixHashTool> {
    let has = |name: &str| stdout.lines().any(|line| line.trim() == name);
    match algorithm {
        ChecksumAlgorithm::Md5 => {
            if has("md5sum") {
                Some(PosixHashTool::Gnu("md5sum"))
            } else if has("md5") {
                Some(PosixHashTool::BsdMd5)
            } else {
                None
            }
        }
        ChecksumAlgorithm::Sha1 => {
            if has("sha1sum") {
                Some(PosixHashTool::Gnu("sha1sum"))
            } else if has("shasum") {
                Some(PosixHashTool::Shasum("1"))
            } else {
                None
            }
        }
        ChecksumAlgorithm::Sha256 => {
            if has("sha256sum") {
                Some(PosixHashTool::Gnu("sha256sum"))
            } else if has("shasum") {
                Some(PosixHashTool::Shasum("256"))
            } else {
                None
            }
        }
    }
}

fn posix_probe_command() -> &'static str {
    "for c in md5sum sha1sum sha256sum shasum md5; do command -v \"$c\" >/dev/null 2>&1 && printf '%s\\n' \"$c\"; done"
}

fn build_posix_checksum_command(
    targets: &[ChecksumTarget],
    tool: &PosixHashTool,
    algorithm: ChecksumAlgorithm,
) -> String {
    let mut script = String::from("set +e\n");
    for (index, target) in targets.iter().enumerate() {
        let quoted = shell_quote(&target.path);
        script.push_str(&format!("printf '__LILAC_BEGIN__:{index}\\n'\n"));
        if target.is_dir {
            script.push_str(&format!(
                "if [ -d {quoted} ]; then {} || printf '__LILAC_ERROR__:{index}:哈希命令执行失败或目录不可读\\n'; else printf '__LILAC_ERROR__:{index}:目录不存在或不是目录\\n'; fi\n",
                tool.dir_command(&quoted, algorithm)
            ));
        } else {
            script.push_str(&format!(
                "if [ -f {quoted} ]; then {} || printf '__LILAC_ERROR__:{index}:哈希命令执行失败或文件不可读\\n'; else printf '__LILAC_ERROR__:{index}:文件不存在或不是普通文件\\n'; fi\n",
                tool.single_file_command(&quoted, algorithm)
            ));
        }
        script.push_str(&format!("printf '__LILAC_END__:{index}\\n'\n"));
    }
    script
}

fn build_powershell_checksum_script(
    targets: &[ChecksumTarget],
    algorithm: ChecksumAlgorithm,
) -> String {
    let algorithm_name = match algorithm {
        ChecksumAlgorithm::Md5 => "MD5",
        ChecksumAlgorithm::Sha1 => "SHA1",
        ChecksumAlgorithm::Sha256 => "SHA256",
    };
    let mut script = String::from("$ErrorActionPreference = 'Stop'\n");
    for (index, target) in targets.iter().enumerate() {
        let path = windows_sftp_path(&target.path);
        let quoted = ps_quote(&path);
        script.push_str(&format!("Write-Output '__LILAC_BEGIN__:{index}'\n"));
        if target.is_dir {
            script.push_str("try { Get-ChildItem -LiteralPath ");
            script.push_str(&quoted);
            script.push_str(
                " -File -Recurse -Force -ErrorAction Stop | ForEach-Object { $h = Get-FileHash -LiteralPath $_.FullName -Algorithm ",
            );
            script.push_str(algorithm_name);
            script.push_str(
                " -ErrorAction Stop; Write-Output ($h.Hash.ToLower() + '  ' + $_.FullName) } } catch { Write-Output ('__LILAC_ERROR__:",
            );
            script.push_str(&index.to_string());
            script.push_str(":' + ($_.Exception.Message -replace '\\r|\\n',' ')) }\n");
        } else {
            script.push_str("try { $h = Get-FileHash -LiteralPath ");
            script.push_str(&quoted);
            script.push_str(" -Algorithm ");
            script.push_str(algorithm_name);
            script.push_str(" -ErrorAction Stop; Write-Output ($h.Hash.ToLower() + '  ' + ");
            script.push_str(&quoted);
            script.push_str(") } catch { Write-Output ('__LILAC_ERROR__:");
            script.push_str(&index.to_string());
            script.push_str(":' + ($_.Exception.Message -replace '\\r|\\n',' ')) }\n");
        }
        script.push_str(&format!("Write-Output '__LILAC_END__:{index}'\n"));
    }
    script
}

fn powershell_command(script: &str) -> String {
    format!(
        "powershell -NoProfile -NonInteractive -EncodedCommand {}",
        powershell_encoded_command(script)
    )
}

fn build_checksum_results(
    targets: &[ChecksumTarget],
    outputs: &[TargetHashOutput],
    windows_paths: bool,
) -> Vec<ChecksumFileResult> {
    let mut results = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let output = outputs.get(index).cloned().unwrap_or_default();
        if let Some(err) = &output.error {
            results.push(ChecksumFileResult {
                name: target.name.clone(),
                path: target.path.clone(),
                size: None,
                digest: None,
                error: Some(err.clone()),
                folder: if target.is_dir {
                    Some(target.name.clone())
                } else {
                    None
                },
                folder_summary: false,
            });
        }
        if target.is_dir {
            if output.hashes.is_empty() {
                if output.error.is_none() {
                    results.push(ChecksumFileResult {
                        name: target.name.clone(),
                        path: target.path.clone(),
                        size: None,
                        digest: None,
                        error: Some("目录为空或没有普通文件。".into()),
                        folder: Some(target.name.clone()),
                        folder_summary: false,
                    });
                }
                continue;
            }
            let root = if windows_paths {
                windows_sftp_path(&target.path).replace('\\', "/")
            } else {
                target.path.clone()
            };
            let root = root.trim_end_matches('/').to_string();
            let prefix = format!("{root}/");
            for (digest, path) in &output.hashes {
                let normalized = if windows_paths {
                    path.replace('\\', "/")
                } else {
                    path.clone()
                };
                let rel = if target.path == "/" {
                    normalized.trim_start_matches('/').to_string()
                } else {
                    normalized
                        .strip_prefix(&prefix)
                        .unwrap_or(&normalized)
                        .trim_start_matches('/')
                        .to_string()
                };
                let rel = if rel.is_empty() {
                    normalized.clone()
                } else {
                    rel
                };
                let display = format!("{}/{}", target.name.trim_end_matches('/'), rel);
                results.push(ChecksumFileResult {
                    name: display,
                    path: path.clone(),
                    size: None,
                    digest: Some(digest.clone()),
                    error: None,
                    folder: Some(target.name.clone()),
                    folder_summary: false,
                });
            }
        } else if output.hashes.is_empty() {
            if output.error.is_none() {
                results.push(ChecksumFileResult {
                    name: target.name.clone(),
                    path: target.path.clone(),
                    size: None,
                    digest: None,
                    error: Some("远端未返回摘要。".into()),
                    folder: None,
                    folder_summary: false,
                });
            }
        } else {
            let digest = output.hashes[0].0.clone();
            results.push(ChecksumFileResult {
                name: target.name.clone(),
                path: target.path.clone(),
                size: None,
                digest: Some(digest),
                error: None,
                folder: None,
                folder_summary: false,
            });
        }
    }
    results
}

async fn probe_posix_hash_tool(
    conn: &Connection,
    algorithm: ChecksumAlgorithm,
) -> Option<PosixHashTool> {
    let output = conn.execute(posix_probe_command()).await.ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    parse_posix_tools(&text, algorithm)
}

async fn probe_powershell_hash(conn: &Connection) -> bool {
    let script =
        "if (Get-Command Get-FileHash -ErrorAction SilentlyContinue) { Write-Output 'LILAC_OK' }";
    match conn.execute(&powershell_command(script)).await {
        Ok(output) => String::from_utf8_lossy(&output.stdout).contains("LILAC_OK"),
        Err(_) => false,
    }
}

async fn try_remote_checksum(
    conn: &Connection,
    client: &Arc<SftpClient>,
    targets: &[ChecksumTarget],
    algorithm: ChecksumAlgorithm,
) -> Option<(ChecksumMethod, Vec<ChecksumFileResult>)> {
    if let Some(tool) = probe_posix_hash_tool(conn, algorithm).await {
        let command = build_posix_checksum_command(targets, &tool, algorithm);
        let output = conn.execute(&command).await.ok()?;
        let (parsed, saw_marker) = parse_target_hash_output(&output.stdout, targets, algorithm);
        if !saw_marker {
            return None;
        }
        return Some((
            ChecksumMethod::Remote,
            build_checksum_results(targets, &parsed, false),
        ));
    }
    // No system hash tool on a POSIX-like remote: upload/use embedded helper.
    if let Some(platform) = detect_remote_platform(conn).await {
        let helper_path = ensure_remote_helper(conn, client, platform).await?;
        let tool = PosixHashTool::Uploaded(helper_path);
        let command = build_posix_checksum_command(targets, &tool, algorithm);
        for attempt in 0..3 {
            let output = conn.execute(&command).await.ok()?;
            let (parsed, saw_marker) = parse_target_hash_output(&output.stdout, targets, algorithm);
            if !saw_marker {
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    continue;
                }
                return None;
            }
            let transient = parsed.iter().any(|entry| {
                entry
                    .error
                    .as_deref()
                    .is_some_and(|err| err.contains("哈希命令执行失败"))
            });
            if transient && attempt < 2 {
                tokio::time::sleep(Duration::from_millis(120)).await;
                continue;
            }
            return Some((
                ChecksumMethod::RemoteHelper,
                build_checksum_results(targets, &parsed, false),
            ));
        }
        return None;
    }
    if probe_powershell_hash(conn).await {
        let script = build_powershell_checksum_script(targets, algorithm);
        let output = conn.execute(&powershell_command(&script)).await.ok()?;
        let (parsed, saw_marker) = parse_target_hash_output(&output.stdout, targets, algorithm);
        if !saw_marker {
            return None;
        }
        return Some((
            ChecksumMethod::Remote,
            build_checksum_results(targets, &parsed, true),
        ));
    }
    None
}

async fn sftp_stream_checksum(
    client: &Arc<SftpClient>,
    targets: Vec<ChecksumTarget>,
    algorithm: ChecksumAlgorithm,
) -> Vec<ChecksumFileResult> {
    let mut results = Vec::new();
    for target in targets {
        if target.is_dir {
            let folder_name = target.name.clone();
            let normal_root = if target.path == "/" {
                "/".to_string()
            } else {
                target.path.trim_end_matches('/').to_string()
            };
            let mut stack = vec![(normal_root.clone(), String::new())];
            let mut found_file = false;
            let mut had_error = false;
            while let Some((dir, rel_prefix)) = stack.pop() {
                match client.list_dir(&dir).await {
                    Ok(mut entries) => {
                        entries.sort_by(|a, b| a.name.cmp(&b.name));
                        let mut subdirs = Vec::new();
                        for entry in entries {
                            if entry.name == "." || entry.name == ".." {
                                continue;
                            }
                            if entry.is_symlink || entry.kind == EntryKind::Symlink {
                                continue;
                            }
                            let child = join_remote_dir(&dir, &entry.name);
                            let rel = if rel_prefix.is_empty() {
                                entry.name.clone()
                            } else {
                                format!("{rel_prefix}/{}", entry.name)
                            };
                            match entry.kind {
                                EntryKind::Dir => subdirs.push((child, rel)),
                                EntryKind::File => {
                                    found_file = true;
                                    let display =
                                        format!("{}/{}", folder_name.trim_end_matches('/'), rel);
                                    match client.checksum_file(&child, algorithm).await {
                                        Ok(digest) => results.push(ChecksumFileResult {
                                            name: display,
                                            path: child,
                                            size: Some(entry.size),
                                            digest: Some(digest),
                                            error: None,
                                            folder: Some(folder_name.clone()),
                                            folder_summary: false,
                                        }),
                                        Err(err) => results.push(ChecksumFileResult {
                                            name: display,
                                            path: child,
                                            size: Some(entry.size),
                                            digest: None,
                                            error: Some(format!("计算校验值失败：{err}")),
                                            folder: Some(folder_name.clone()),
                                            folder_summary: false,
                                        }),
                                    }
                                }
                                _ => {}
                            }
                        }
                        subdirs.reverse();
                        stack.extend(subdirs);
                    }
                    Err(err) => {
                        had_error = true;
                        let name = if rel_prefix.is_empty() {
                            folder_name.clone()
                        } else {
                            format!("{}/{}", folder_name.trim_end_matches('/'), rel_prefix)
                        };
                        results.push(ChecksumFileResult {
                            name,
                            path: dir,
                            size: None,
                            digest: None,
                            error: Some(format!("无法读取远端目录：{err}")),
                            folder: Some(folder_name.clone()),
                            folder_summary: false,
                        });
                    }
                }
            }
            if !found_file && !had_error {
                results.push(ChecksumFileResult {
                    name: folder_name.clone(),
                    path: target.path,
                    size: None,
                    digest: None,
                    error: Some("目录为空或没有普通文件。".into()),
                    folder: Some(folder_name),
                    folder_summary: false,
                });
            }
        } else {
            match client.checksum_file(&target.path, algorithm).await {
                Ok(digest) => results.push(ChecksumFileResult {
                    name: target.name,
                    path: target.path,
                    size: None,
                    digest: Some(digest),
                    error: None,
                    folder: None,
                    folder_summary: false,
                }),
                Err(err) => results.push(ChecksumFileResult {
                    name: target.name,
                    path: target.path,
                    size: None,
                    digest: None,
                    error: Some(format!("计算校验值失败：{err}")),
                    folder: None,
                    folder_summary: false,
                }),
            }
        }
    }
    results
}

async fn checksum_remote_or_fallback(
    conn: Option<&Connection>,
    client: &Arc<SftpClient>,
    targets: Vec<ChecksumTarget>,
    algorithm: ChecksumAlgorithm,
) -> (ChecksumMethod, Vec<ChecksumFileResult>) {
    if let Some(conn) = conn
        && let Some((method, results)) =
            try_remote_checksum(conn, client, &targets, algorithm).await
    {
        return (method, results);
    }
    let results = sftp_stream_checksum(client, targets, algorithm).await;
    (ChecksumMethod::SftpStream, results)
}

// ------------------------------------------------------------------ 打包上传

/// 本地打包统计（文件数 = 普通文件 + 符号链接条目数）。
#[derive(Clone, Copy, Debug, Default)]
struct PackStats {
    files: u64,
    bytes_in: u64,
    bytes_out: u64,
}

fn pack_entry_mode(meta: &std::fs::Metadata, is_dir: bool) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o7777;
        if mode != 0 {
            return mode;
        }
    }
    if is_dir { 0o755 } else { 0o644 }
}

fn pack_count_entries(path: &Path, count: &mut u64) -> Result<(), String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("无法读取 {}：{e}", path.display()))?;
    let ft = meta.file_type();
    if ft.is_symlink() || ft.is_file() {
        *count += 1;
        return Ok(());
    }
    if ft.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .map_err(|e| format!("无法读取目录 {}：{e}", path.display()))?
            .flatten()
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            pack_count_entries(&entry.path(), count)?;
        }
    }
    Ok(())
}

fn pack_report_progress(stats: &PackStats, total_files: u64, on_progress: &mut dyn FnMut(u32)) {
    if total_files > 0 {
        on_progress(((stats.files.saturating_mul(100)) / total_files) as u32);
    }
}

/// 递归写入一个条目（文件/目录/符号链接；空目录保留，符号链接原样存链不跟随）。
fn pack_append_recursive(
    builder: &mut tar::Builder<flate2::write::GzEncoder<std::fs::File>>,
    path: &Path,
    entry_name: &str,
    stats: &mut PackStats,
    total_files: u64,
    on_progress: &mut dyn FnMut(u32),
) -> Result<(), String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("无法读取 {}：{e}", path.display()))?;
    let ft = meta.file_type();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if ft.is_symlink() {
        let target = std::fs::read_link(path)
            .map_err(|e| format!("无法读取符号链接 {}：{e}", path.display()))?;
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_mtime(mtime);
        header
            .set_link_name(&target)
            .map_err(|e| format!("符号链接目标无效 {}：{e}", path.display()))?;
        // 路径（含超长名）由 append_data 通过 GNU 长名条目处理，不要手动 set_path。
        builder
            .append_data(&mut header, entry_name, std::io::empty())
            .map_err(|e| format!("写入压缩包失败：{e}"))?;
        stats.files += 1;
        pack_report_progress(stats, total_files, on_progress);
        return Ok(());
    }
    if ft.is_dir() {
        let dir_entry = format!("{entry_name}/");
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(pack_entry_mode(&meta, true));
        header.set_mtime(mtime);
        builder
            .append_data(&mut header, &dir_entry, std::io::empty())
            .map_err(|e| format!("写入压缩包失败：{e}"))?;
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .map_err(|e| format!("无法读取目录 {}：{e}", path.display()))?
            .flatten()
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let child_name = format!("{entry_name}/{}", entry.file_name().to_string_lossy());
            pack_append_recursive(
                builder,
                &entry.path(),
                &child_name,
                stats,
                total_files,
                on_progress,
            )?;
        }
        return Ok(());
    }
    if ft.is_file() {
        let mut file =
            std::fs::File::open(path).map_err(|e| format!("无法打开 {}：{e}", path.display()))?;
        let mut header = tar::Header::new_gnu();
        header.set_size(meta.len());
        header.set_mode(pack_entry_mode(&meta, false));
        header.set_mtime(mtime);
        builder
            .append_data(&mut header, entry_name, &mut file)
            .map_err(|e| format!("写入压缩包失败：{e}"))?;
        stats.files += 1;
        stats.bytes_in += meta.len();
        pack_report_progress(stats, total_files, on_progress);
        return Ok(());
    }
    Err(format!("不支持打包的条目类型：{}", path.display()))
}

/// 把多个本地选中项打成 tar.gz（gzip 快速档）。条目名 = 各选中项文件名起的相对路径。
fn pack_selection(
    sources: &[PathBuf],
    archive_path: &Path,
    on_progress: &mut dyn FnMut(u32),
) -> Result<PackStats, String> {
    let mut total_files = 0u64;
    for src in sources {
        pack_count_entries(src, &mut total_files)?;
    }
    if total_files == 0 {
        return Err("所选内容为空，没有可打包的文件。".into());
    }
    if let Some(parent) = archive_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("无法创建临时目录 {}：{e}", parent.display()))?;
    }
    let file = std::fs::File::create(archive_path)
        .map_err(|e| format!("无法创建压缩包 {}：{e}", archive_path.display()))?;
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    let mut stats = PackStats::default();
    for src in sources {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.is_empty() {
            return Err(format!("无效的本地路径：{}", src.display()));
        }
        pack_append_recursive(
            &mut builder,
            src,
            &name,
            &mut stats,
            total_files,
            on_progress,
        )?;
    }
    builder.finish().map_err(|e| format!("打包失败：{e}"))?;
    let encoder = builder.into_inner().map_err(|e| format!("打包失败：{e}"))?;
    encoder.finish().map_err(|e| format!("打包失败：{e}"))?;
    stats.bytes_out = std::fs::metadata(archive_path)
        .map(|m| m.len())
        .unwrap_or(0);
    Ok(stats)
}

fn posix_unpack_command(archive: &str, dir: &str) -> String {
    format!("tar -xzf {} -C {}", shell_quote(archive), shell_quote(dir))
}

fn windows_unpack_script(archive: &str, dir: &str) -> String {
    format!(
        "tar.exe -xzf {} -C {}",
        ps_quote(&windows_sftp_path(archive)),
        ps_quote(&windows_sftp_path(dir))
    )
}

/// 在远端解压压缩包到目标目录；失败时压缩包保留并给出原因。
async fn unpack_archive_remote(
    conn: &Connection,
    client: &Arc<SftpClient>,
    remote_archive: &str,
    remote_dir: &str,
    top_names: &[String],
) -> Result<(), String> {
    let (output, is_windows) = if probe_powershell_hash(conn).await {
        let script = windows_unpack_script(remote_archive, remote_dir);
        (conn.execute(&powershell_command(&script)).await, true)
    } else {
        (
            conn.execute(&posix_unpack_command(remote_archive, remote_dir))
                .await,
            false,
        )
    };
    let output = output
        .map_err(|e| format!("远端解压命令执行失败：{e}。压缩包保留在 {remote_archive}。"))?;
    if output.success() {
        return Ok(());
    }
    // 部分服务器不报告 exit-status：以顶层条目是否落盘为准。
    if output.exit_status.is_none() {
        for top in top_names {
            let marker = join_remote_dir(remote_dir, top);
            if client.symlink_metadata(&marker).await.is_ok() {
                return Ok(());
            }
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = if stderr.trim().is_empty() {
        format!("退出码 {:?}", output.exit_status)
    } else {
        stderr.trim().chars().take(300).collect()
    };
    let tool_hint = if is_windows {
        "（远端需有 tar.exe）"
    } else {
        "（远端需安装 tar 与 gzip）"
    };
    Err(format!(
        "远端解压失败{tool_hint}：{detail}。压缩包保留在 {remote_archive}，可手动解压。"
    ))
}

/// 打包管线单个远端阶段（校验/解压）的超时：约 1 秒/MB，下限 60 秒、上限 1 小时。
/// 正常远端直算/解压速度远高于 1MB/s，该上限只用于避免连接异常时无限等待。
fn pack_stage_timeout(bytes: u64) -> Duration {
    let secs = 60u64.saturating_add(bytes / 1_000_000).min(3600);
    Duration::from_secs(secs)
}

/// 打包上传编排（独立任务）：本地打包 → 现有传输管线上传 → 两端 SHA-256 校验 →
/// 远端解压 → 清理两端压缩包。本地临时目录必删；远端压缩包仅在解压成功后删除。
async fn run_pack_upload(
    job_id: u64,
    sources: Vec<PathBuf>,
    remote_dir: String,
    archive_name: String,
    top_names: Vec<String>,
    conn: Option<Arc<Connection>>,
    client: Arc<SftpClient>,
    manager: TransferManager,
    event_tx: UnboundedSender<SftpWorkerEvent>,
) {
    let temp_dir = std::env::temp_dir().join(format!("lilac-pack-{job_id}"));
    let archive_local = temp_dir.join(&archive_name);
    let remote_archive = join_remote_dir(&remote_dir, &archive_name);

    let send_progress = |message: &str, percent: Option<u32>| {
        let _ = event_tx.send(SftpWorkerEvent::PackProgress {
            job_id,
            message: message.to_string(),
            percent,
        });
    };
    let send_finished = |result: Result<String, String>| {
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = event_tx.send(SftpWorkerEvent::PackFinished { job_id, result });
    };

    send_progress("正在本地打包…", Some(0));
    let pack_result = {
        let progress_tx = event_tx.clone();
        let archive_local = archive_local.clone();
        let sources = sources.clone();
        tokio::task::spawn_blocking(move || {
            let mut last_pct: i32 = -1;
            pack_selection(&sources, &archive_local, &mut |pct| {
                if pct as i32 != last_pct {
                    last_pct = pct as i32;
                    let _ = progress_tx.send(SftpWorkerEvent::PackProgress {
                        job_id,
                        message: "正在本地打包…".into(),
                        percent: Some(pct),
                    });
                }
            })
        })
        .await
    };
    let stats = match pack_result {
        Ok(Ok(stats)) => stats,
        Ok(Err(err)) => {
            send_finished(Err(err));
            return;
        }
        Err(err) => {
            send_finished(Err(format!("打包任务执行失败：{err}")));
            return;
        }
    };

    send_progress("正在上传压缩包…", None);
    let request = TransferRequest::upload([archive_local.clone()], remote_dir.clone())
        .with_conflict_policy(ConflictPolicy::Overwrite);
    let batch_id = match manager.enqueue(request) {
        Ok(id) => id,
        Err(err) => {
            send_finished(Err(format!("压缩包上传入队失败：{err}")));
            return;
        }
    };
    // 用 watch 通道等批次结束（wait_for_finish）：完成结果不会因广播通道
    // 溢出（Lagged 时 BatchFinished 可能被丢弃）而丢失，避免永久等待。
    let upload_outcome: Result<(), String> = match manager.wait_for_finish(&batch_id).await {
        Some(result) if result.cancelled => Err("压缩包上传已取消。".into()),
        Some(result) if result.is_success() => Ok(()),
        Some(result) => Err(format!(
            "压缩包上传失败：{} 个文件未完成。",
            result.files_failed
        )),
        None => Err("传输队列已关闭。".into()),
    };
    if let Err(err) = upload_outcome {
        send_finished(Err(err));
        return;
    }

    send_progress("校验远端压缩包…", None);
    let local_str = archive_local.to_string_lossy().into_owned();
    let state = match tokio::time::timeout(
        pack_stage_timeout(stats.bytes_out),
        verify_completed_file(
            conn.as_deref(),
            &client,
            TransferDirection::Upload,
            &local_str,
            &remote_archive,
        ),
    )
    .await
    {
        Ok(state) => state,
        Err(_) => {
            send_finished(Err(format!(
                "校验远端压缩包超时。压缩包保留在 {remote_archive}，确认完整性后可手动解压。"
            )));
            return;
        }
    };
    match state {
        VerifyState::Ok { .. } => {}
        VerifyState::Mismatch { .. } => {
            send_finished(Err(format!(
                "远端压缩包校验不一致，已中止解压。压缩包保留在 {remote_archive}，请勿直接解压使用。"
            )));
            return;
        }
        VerifyState::Unavailable(reason) => {
            send_finished(Err(format!(
                "无法校验远端压缩包：{reason}。已中止解压，压缩包保留在 {remote_archive}，确认完整性后可手动解压。"
            )));
            return;
        }
        other => {
            send_finished(Err(format!(
                "无法校验远端压缩包（{}）。已中止解压，压缩包保留在 {remote_archive}。",
                other.label()
            )));
            return;
        }
    }

    send_progress("远端解压中…", None);
    let Some(conn_ref) = conn.as_ref() else {
        send_finished(Err(format!(
            "无 SSH 连接，无法解压。压缩包保留在 {remote_archive}。"
        )));
        return;
    };
    if let Err(err) = match tokio::time::timeout(
        pack_stage_timeout(stats.bytes_out),
        unpack_archive_remote(conn_ref, &client, &remote_archive, &remote_dir, &top_names),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(format!(
            "远端解压超时（可能仍在后台解压）。压缩包保留在 {remote_archive}，可待其完成后手动清理。"
        )),
    } {
        send_finished(Err(err));
        return;
    }

    let remote_note = match client.remove_file(&remote_archive).await {
        Ok(()) => String::new(),
        Err(err) => format!("（远端压缩包删除失败：{err}，可手动删除 {remote_archive}）"),
    };
    send_finished(Ok(format!(
        "已打包 {} 个文件（{} → {}），上传校验通过并已解压。{remote_note}",
        stats.files,
        crate::models::format_size(stats.bytes_in),
        crate::models::format_size(stats.bytes_out)
    )));
}

/// 运行 SFTP 后台工作器（在全局 Tokio 运行时中 spawn）。
pub async fn run_sftp_worker(
    prepared: PreparedConnection,
    app_event_tx: UnboundedSender<UiEvent>,
    event_tx: UnboundedSender<SftpWorkerEvent>,
    mut command_rx: UnboundedReceiver<SftpWorkerCommand>,
    journal_dir: PathBuf,
    parallel_files: usize,
    sync_meta: SyncSessionMeta,
    session_id: u64,
    session_label: String,
) {
    let app_event_tx_clone = app_event_tx.clone();
    let prompts: Arc<dyn Prompts> = Arc::new(ChannelPrompts {
        term_id: "sftp".into(),
        event_tx: app_event_tx,
    });
    let mut config = SftpConfig::default();
    config.parallel_files = parallel_files.clamp(1, 10);
    config.journal_dir = journal_dir;

    let mut conn: Option<Arc<Connection>> = None;
    let mut client: Option<Arc<SftpClient>> = None;
    let mut manager: Option<TransferManager> = None;
    let mut forwarder_stop: Option<tokio::sync::oneshot::Sender<()>> = None;
    let mut verifier_stop: Option<tokio::sync::oneshot::Sender<()>> = None;
    let mut latency_handle: Option<tokio::task::JoinHandle<()>> = None;
    // 当前传输是否在完成后做自动校验（由 Upload/Download 命令携带的开关更新）。
    let verify_enabled = Arc::new(AtomicBool::new(true));
    // 全局限速/暂停的待应用值（连接建立前收到命令时先存这里，建管理器时套用）。
    let mut pending_rate: Option<u64> = None;
    let mut pending_paused = false;

    // 首次连接（Connected 后由 UI 按当前/主目录发起 ListDir，以便重连时保目录）
    match establish(&prepared, prompts.clone(), config.clone()).await {
        Ok((connection, client_arc, home)) => {
            let conn_arc = Arc::new(connection);
            latency_handle = Some(spawn_sftp_latency_reporter(
                conn_arc.clone(),
                event_tx.clone(),
            ));
            conn = Some(conn_arc.clone());
            client = Some(client_arc.clone());
            let mgr = TransferManager::new(client_arc.clone());
            manager = Some(mgr.clone());
            forwarder_stop = Some(spawn_transfer_forwarder(
                mgr.clone(),
                event_tx.clone(),
                app_event_tx_clone.clone(),
                session_id,
                session_label.clone(),
                verify_enabled.clone(),
            ));
            verifier_stop = Some(spawn_transfer_verifier(
                mgr.clone(),
                Some(conn_arc.clone()),
                client_arc.clone(),
                verify_enabled.clone(),
                event_tx.clone(),
                app_event_tx_clone.clone(),
                session_id,
            ));
            mgr.set_rate_limit_bps(pending_rate);
            mgr.set_paused(pending_paused);
            let _ = event_tx.send(SftpWorkerEvent::Connected { home });
        }
        Err(message) => {
            let _ = event_tx.send(SftpWorkerEvent::ConnectFailed { message });
        }
    }

    loop {
        let command = tokio::select! {
            maybe = command_rx.recv() => match maybe {
                Some(command) => command,
                None => break,
            },
            // 空闲时轮询底层连接是否被远端关闭，及时向上层报告断开并清理，
            // 使「重新连接」按钮在远端主动 close 之后始终可用。
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                if conn.as_ref().is_some_and(|c| c.is_closed()) {
                    teardown_sftp_session(&mut conn, &mut client, &mut manager, &mut forwarder_stop, &mut verifier_stop, &mut latency_handle).await;
                    let _ = event_tx.send(SftpWorkerEvent::Disconnected {
                        message: DISCONNECTED_MESSAGE.into(),
                    });
                }
                continue;
            }
        };
        match command {
            SftpWorkerCommand::Retry => {
                // 强制重连：无论旧会话是否已失效都先拆除，再建立新连接，
                // 避免远端已关闭连接时重试被「已有连接」拦截而无响应。
                teardown_sftp_session(
                    &mut conn,
                    &mut client,
                    &mut manager,
                    &mut forwarder_stop,
                    &mut verifier_stop,
                    &mut latency_handle,
                )
                .await;
                match establish(&prepared, prompts.clone(), config.clone()).await {
                    Ok((connection, client_arc, home)) => {
                        let conn_arc = Arc::new(connection);
                        latency_handle = Some(spawn_sftp_latency_reporter(
                            conn_arc.clone(),
                            event_tx.clone(),
                        ));
                        conn = Some(conn_arc.clone());
                        client = Some(client_arc.clone());
                        let mgr = TransferManager::new(client_arc.clone());
                        manager = Some(mgr.clone());
                        forwarder_stop = Some(spawn_transfer_forwarder(
                            mgr.clone(),
                            event_tx.clone(),
                            app_event_tx_clone.clone(),
                            session_id,
                            session_label.clone(),
                            verify_enabled.clone(),
                        ));
                        verifier_stop = Some(spawn_transfer_verifier(
                            mgr.clone(),
                            Some(conn_arc.clone()),
                            client_arc.clone(),
                            verify_enabled.clone(),
                            event_tx.clone(),
                            app_event_tx_clone.clone(),
                            session_id,
                        ));
                        mgr.set_rate_limit_bps(pending_rate);
                        mgr.set_paused(pending_paused);
                        let _ = event_tx.send(SftpWorkerEvent::Connected { home });
                    }
                    Err(message) => {
                        let _ = event_tx.send(SftpWorkerEvent::ConnectFailed { message });
                    }
                }
            }
            other => {
                let Some(client_arc) = client.clone() else {
                    match other {
                        SftpWorkerCommand::RestoreFile {
                            record_id,
                            file_index,
                            ..
                        } => {
                            let _ = event_tx.send(SftpWorkerEvent::RecordRestoreFinished {
                                record_id,
                                file_index,
                                result: Err("SFTP 未连接，无法恢复远端文件。".into()),
                            });
                        }
                        SftpWorkerCommand::Checksum {
                            request_id,
                            targets,
                            algorithm,
                        } => {
                            let results = targets
                                .into_iter()
                                .map(|target| ChecksumFileResult {
                                    name: target.name.clone(),
                                    path: target.path,
                                    size: None,
                                    digest: None,
                                    error: Some("SFTP 未连接，无法计算校验值。".into()),
                                    folder: if target.is_dir {
                                        Some(target.name)
                                    } else {
                                        None
                                    },
                                    folder_summary: false,
                                })
                                .collect();
                            let _ = event_tx.send(SftpWorkerEvent::ChecksumFinished {
                                request_id,
                                algorithm,
                                method: ChecksumMethod::SftpStream,
                                results,
                            });
                        }
                        SftpWorkerCommand::ReadTextFile { request_id, path } => {
                            let _ = event_tx.send(SftpWorkerEvent::TextLoaded {
                                request_id,
                                path,
                                result: Err("SFTP 未连接，无法读取文件。".into()),
                            });
                        }
                        SftpWorkerCommand::WriteTextFile {
                            request_id, path, ..
                        } => {
                            let _ = event_tx.send(SftpWorkerEvent::TextSaved {
                                request_id,
                                path,
                                result: Err("SFTP 未连接，无法保存文件。".into()),
                            });
                        }
                        SftpWorkerCommand::ReadPreviewFile { request_id, path } => {
                            let _ = event_tx.send(SftpWorkerEvent::PreviewLoaded {
                                request_id,
                                path,
                                result: Err("SFTP 未连接，无法读取文件。".into()),
                            });
                        }
                        SftpWorkerCommand::PackUpload { job_id, .. } => {
                            let _ = event_tx.send(SftpWorkerEvent::PackFinished {
                                job_id,
                                result: Err("SFTP 未连接，无法打包上传。".into()),
                            });
                        }
                        SftpWorkerCommand::SetRateLimit { bps } => {
                            pending_rate = bps;
                        }
                        SftpWorkerCommand::SetPaused { paused } => {
                            pending_paused = paused;
                        }
                        _ => {
                            let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                                refresh_path: Some(String::new()),
                                toast: Some((
                                    ToastKind::Warning,
                                    "SFTP 未连接".into(),
                                    "会话尚未连接，请先点击「重新连接」。".into(),
                                )),
                            });
                        }
                    }
                    continue;
                };
                match other {
                    SftpWorkerCommand::ListDir { path } => {
                        let ok = list_dir(&client_arc, &path, &event_tx).await;
                        if !ok && conn.as_ref().is_some_and(|c| c.is_closed()) {
                            teardown_sftp_session(
                                &mut conn,
                                &mut client,
                                &mut manager,
                                &mut forwarder_stop,
                                &mut verifier_stop,
                                &mut latency_handle,
                            )
                            .await;
                            let _ = event_tx.send(SftpWorkerEvent::Disconnected {
                                message: DISCONNECTED_MESSAGE.into(),
                            });
                        }
                    }
                    SftpWorkerCommand::Mkdir { path } => {
                        let result = client_arc.mkdir(&path).await;
                        let (refresh_path, toast) = operation_toast(
                            result,
                            "新建文件夹",
                            format!("已创建 {path}"),
                            "新建文件夹失败",
                        );
                        let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                            refresh_path,
                            toast,
                        });
                    }
                    SftpWorkerCommand::Rename { from, to } => {
                        let result = client_arc.rename(&from, &to).await;
                        let (refresh_path, toast) = operation_toast(
                            result,
                            "重命名",
                            format!("已重命名为 {to}"),
                            "重命名失败",
                        );
                        let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                            refresh_path,
                            toast,
                        });
                    }
                    SftpWorkerCommand::Remove { path, is_dir } => {
                        let result = if is_dir {
                            client_arc.remove_dir(&path).await
                        } else {
                            client_arc.remove_file(&path).await
                        };
                        let (refresh_path, toast) =
                            operation_toast(result, "删除", format!("已删除 {path}"), "删除失败");
                        let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                            refresh_path,
                            toast,
                        });
                    }
                    SftpWorkerCommand::Upload {
                        sources,
                        dest_dir,
                        local_dir,
                        backup,
                        verify,
                    } => {
                        verify_enabled.store(verify, Ordering::Relaxed);
                        let Some(mgr) = manager.as_ref() else {
                            continue;
                        };
                        let mut note = String::new();
                        if backup {
                            match prepare_upload_backup(
                                &client_arc,
                                &sync_meta,
                                &sources,
                                &dest_dir,
                                &local_dir,
                            )
                            .await
                            {
                                Ok(Some(record)) => {
                                    let backed_up = record.backed_up_count();
                                    let total = record.total_files();
                                    let bytes = record.backup_bytes;
                                    if let Err(err) = sync_records::append_record(
                                        &sync_meta.data_dir,
                                        record.clone(),
                                    ) {
                                        let _ =
                                            tokio::fs::remove_dir_all(sync_records::record_dir(
                                                &sync_meta.data_dir,
                                                &record.id,
                                            ))
                                            .await;
                                        let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                                            refresh_path: Some(String::new()),
                                            toast: Some((
                                                ToastKind::Error,
                                                "无法保存同步记录".into(),
                                                format!("已取消上传：{err}"),
                                            )),
                                        });
                                        continue;
                                    }
                                    if backed_up > 0 {
                                        note = format!(
                                            "传输前已备份 {backed_up} 个将被覆盖的远端文件（{}）。",
                                            crate::models::format_size(bytes)
                                        );
                                    } else {
                                        note = format!(
                                            "已记录本次上传（{total} 个文件，无覆盖备份）。"
                                        );
                                    }
                                    let _ = event_tx.send(SftpWorkerEvent::SyncRecordsChanged);
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                                        refresh_path: Some(String::new()),
                                        toast: Some((
                                            ToastKind::Error,
                                            "备份失败，已取消上传".into(),
                                            err,
                                        )),
                                    });
                                    continue;
                                }
                            }
                        }
                        let policy = if backup {
                            ConflictPolicy::Overwrite
                        } else {
                            ConflictPolicy::Ask
                        };
                        let request =
                            TransferRequest::upload(sources, dest_dir).with_conflict_policy(policy);
                        let (toast, failed) = match mgr.enqueue(request) {
                            Ok(_) => (
                                Some((
                                    ToastKind::Info,
                                    "已加入上传队列".to_string(),
                                    format!("{note}文件将分块并行传输，大文件支持断点续传。"),
                                )),
                                None,
                            ),
                            Err(err) => (
                                Some((
                                    ToastKind::Error,
                                    "无法开始上传".to_string(),
                                    err.to_string(),
                                )),
                                Some(String::new()),
                            ),
                        };
                        let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                            refresh_path: failed,
                            toast,
                        });
                    }
                    SftpWorkerCommand::Download {
                        sources,
                        local_dir,
                        remote_dir,
                        backup,
                        verify,
                    } => {
                        verify_enabled.store(verify, Ordering::Relaxed);
                        let Some(mgr) = manager.as_ref() else {
                            continue;
                        };
                        let mut note = String::new();
                        if backup {
                            match prepare_download_backup(
                                &client_arc,
                                &sync_meta,
                                &sources,
                                &local_dir,
                                &remote_dir,
                            )
                            .await
                            {
                                Ok(Some(record)) => {
                                    let backed_up = record.backed_up_count();
                                    let total = record.total_files();
                                    let bytes = record.backup_bytes;
                                    if let Err(err) = sync_records::append_record(
                                        &sync_meta.data_dir,
                                        record.clone(),
                                    ) {
                                        let _ =
                                            tokio::fs::remove_dir_all(sync_records::record_dir(
                                                &sync_meta.data_dir,
                                                &record.id,
                                            ))
                                            .await;
                                        let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                                            refresh_path: Some(String::new()),
                                            toast: Some((
                                                ToastKind::Error,
                                                "无法保存同步记录".into(),
                                                format!("已取消下载：{err}"),
                                            )),
                                        });
                                        continue;
                                    }
                                    if backed_up > 0 {
                                        note = format!(
                                            "传输前已备份 {backed_up} 个将被覆盖的本地文件（{}）。",
                                            crate::models::format_size(bytes)
                                        );
                                    } else {
                                        note = format!(
                                            "已记录本次下载（{total} 个文件，无覆盖备份）。"
                                        );
                                    }
                                    let _ = event_tx.send(SftpWorkerEvent::SyncRecordsChanged);
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                                        refresh_path: Some(String::new()),
                                        toast: Some((
                                            ToastKind::Error,
                                            "备份失败，已取消下载".into(),
                                            err,
                                        )),
                                    });
                                    continue;
                                }
                            }
                        }
                        let policy = if backup {
                            ConflictPolicy::Overwrite
                        } else {
                            ConflictPolicy::Ask
                        };
                        let request = TransferRequest::download(sources, local_dir)
                            .with_conflict_policy(policy);
                        let (toast, failed) = match mgr.enqueue(request) {
                            Ok(_) => (
                                Some((
                                    ToastKind::Info,
                                    "已加入下载队列".to_string(),
                                    format!("{note}文件将分块并行传输，大文件支持断点续传。"),
                                )),
                                None,
                            ),
                            Err(err) => (
                                Some((
                                    ToastKind::Error,
                                    "无法开始下载".to_string(),
                                    err.to_string(),
                                )),
                                Some(String::new()),
                            ),
                        };
                        let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                            refresh_path: failed,
                            toast,
                        });
                    }
                    SftpWorkerCommand::RestoreFile {
                        record_id,
                        file_index,
                        local_path,
                        remote_path,
                    } => {
                        let result = match client_arc
                            .upload_file_from(&local_path, &remote_path, None)
                            .await
                        {
                            Ok(_) => sync_records::mark_file_restored(
                                &sync_meta.data_dir,
                                &record_id,
                                file_index,
                            )
                            .map_err(|e| format!("文件已写回远端，但更新同步记录失败：{e}")),
                            Err(e) => Err(format!("恢复远端文件 {remote_path} 失败：{e}")),
                        };
                        let ok = result.is_ok();
                        let _ = event_tx.send(SftpWorkerEvent::RecordRestoreFinished {
                            record_id,
                            file_index,
                            result,
                        });
                        if ok {
                            let _ = event_tx.send(SftpWorkerEvent::SyncRecordsChanged);
                        }
                    }
                    SftpWorkerCommand::Checksum {
                        request_id,
                        targets,
                        algorithm,
                    } => {
                        let client_task = client_arc.clone();
                        let conn_task = conn.clone();
                        let event_tx_task = event_tx.clone();
                        tokio::spawn(async move {
                            let (method, results) = checksum_remote_or_fallback(
                                conn_task.as_deref(),
                                &client_task,
                                targets,
                                algorithm,
                            )
                            .await;
                            let _ = event_tx_task.send(SftpWorkerEvent::ChecksumFinished {
                                request_id,
                                algorithm,
                                method,
                                results,
                            });
                        });
                    }
                    SftpWorkerCommand::ReadTextFile { request_id, path } => {
                        let result = read_remote_editor_file(&client_arc, &path).await;
                        let _ = event_tx.send(SftpWorkerEvent::TextLoaded {
                            request_id,
                            path,
                            result,
                        });
                    }
                    SftpWorkerCommand::ReadPreviewFile { request_id, path } => {
                        let result = read_remote_preview_file(&client_arc, &path).await;
                        let _ = event_tx.send(SftpWorkerEvent::PreviewLoaded {
                            request_id,
                            path,
                            result,
                        });
                    }
                    SftpWorkerCommand::WriteTextFile {
                        request_id,
                        path,
                        content,
                        backup,
                        local_dir,
                    } => {
                        let result = write_remote_text(
                            &client_arc,
                            &sync_meta,
                            &path,
                            &content,
                            backup,
                            &local_dir,
                            &event_tx,
                        )
                        .await;
                        let _ = event_tx.send(SftpWorkerEvent::TextSaved {
                            request_id,
                            path,
                            result,
                        });
                    }
                    SftpWorkerCommand::CancelBatch { id } => {
                        if let Some(mgr) = manager.as_ref() {
                            mgr.cancel(&id);
                        }
                    }
                    SftpWorkerCommand::CancelAll => {
                        if let Some(mgr) = manager.as_ref() {
                            mgr.cancel_all();
                        }
                    }
                    SftpWorkerCommand::ClearFinished => {
                        if let Some(mgr) = manager.as_ref() {
                            mgr.clear_finished();
                            let _ = event_tx.send(SftpWorkerEvent::Transfers {
                                snapshot: mgr.snapshot(),
                            });
                        }
                    }
                    SftpWorkerCommand::SetRateLimit { bps } => {
                        pending_rate = bps;
                        if let Some(mgr) = manager.as_ref() {
                            mgr.set_rate_limit_bps(bps);
                        }
                    }
                    SftpWorkerCommand::SetPaused { paused } => {
                        pending_paused = paused;
                        if let Some(mgr) = manager.as_ref() {
                            mgr.set_paused(paused);
                        }
                    }
                    SftpWorkerCommand::PackUpload {
                        job_id,
                        sources,
                        remote_dir,
                        archive_name,
                        top_names,
                    } => {
                        let Some(mgr) = manager.as_ref() else {
                            let _ = event_tx.send(SftpWorkerEvent::PackFinished {
                                job_id,
                                result: Err("SFTP 未连接，无法打包上传。".into()),
                            });
                            continue;
                        };
                        tokio::spawn(run_pack_upload(
                            job_id,
                            sources,
                            remote_dir,
                            archive_name,
                            top_names,
                            conn.clone(),
                            client_arc.clone(),
                            mgr.clone(),
                            event_tx.clone(),
                        ));
                    }
                    SftpWorkerCommand::Retry => {}
                }
            }
        }
    }

    // 清理：停止事件转发、取消队列并断开底层 SSH 连接
    teardown_sftp_session(
        &mut conn,
        &mut client,
        &mut manager,
        &mut forwarder_stop,
        &mut verifier_stop,
        &mut latency_handle,
    )
    .await;
    // 通知全局传输中心：本会话已结束（其命令通道可由 App 释放）。
    let _ = app_event_tx_clone.send(UiEvent::SftpSessionEnded { session_id });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_outcome_cases() {
        let d = "ab12".to_string();
        assert_eq!(
            verify_outcome(Some(d.clone()), Some(d.clone()), None),
            VerifyState::Ok { digest: d.clone() }
        );
        assert_eq!(
            verify_outcome(Some("aa".into()), Some("bb".into()), None),
            VerifyState::Mismatch {
                local: "aa".into(),
                remote: "bb".into()
            }
        );
        assert_eq!(
            verify_outcome(Some(d.clone()), None, Some("远端无工具".into())),
            VerifyState::Unavailable("远端无工具".into())
        );
        assert_eq!(
            verify_outcome(None, Some(d), None),
            VerifyState::Unavailable("无法读取本地文件计算摘要".into())
        );
        assert!(VerifyState::Ok { digest: "x".into() }.is_terminal());
        assert!(!VerifyState::Checking.is_terminal());
        assert!(!VerifyState::Pending.is_terminal());
    }

    #[test]
    fn pack_selection_roundtrip_preserves_tree_and_links() {
        let base = std::env::temp_dir().join(format!("lilac-pack-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let proj = base.join("proj");
        std::fs::create_dir_all(proj.join("sub")).unwrap();
        std::fs::create_dir_all(proj.join("empty-dir")).unwrap();
        std::fs::write(proj.join("a.txt"), b"hello lilac\n").unwrap();
        std::fs::write(proj.join("sub").join("b.log"), b"line1\nline2\n").unwrap();
        // 深层长路径（条目名 > 100 字节，依赖 GNU tar 长名扩展）。
        let deep = proj.join("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/cccccccccccccccccccccccccccccc");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("deep.txt"), b"deep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("a.txt", proj.join("link.txt")).unwrap();
        // 顶层单文件也一并打包。
        std::fs::write(base.join("top.txt"), b"top\n").unwrap();

        let archive = base.join("bundle.tar.gz");
        let mut last_pct = 0u32;
        let stats = pack_selection(
            &[proj.clone(), base.join("top.txt")],
            &archive,
            &mut |pct| last_pct = pct,
        )
        .unwrap();
        #[cfg(unix)]
        assert_eq!(stats.files, 5, "a.txt/b.log/deep.txt/link.txt/top.txt");
        #[cfg(not(unix))]
        assert_eq!(stats.files, 4);
        assert_eq!(last_pct, 100);
        assert!(stats.bytes_out > 0 && stats.bytes_out < stats.bytes_in.max(1) + 4096);

        let out = base.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let file = std::fs::File::open(&archive).unwrap();
        let decoder = flate2::read::GzDecoder::new(file);
        let mut tar_archive = tar::Archive::new(decoder);
        tar_archive.unpack(&out).unwrap();

        assert_eq!(
            std::fs::read_to_string(out.join("proj/a.txt")).unwrap(),
            "hello lilac\n"
        );
        assert_eq!(
            std::fs::read_to_string(out.join("proj/sub/b.log")).unwrap(),
            "line1\nline2\n"
        );
        assert!(out.join("proj/empty-dir").is_dir(), "空目录应保留");
        assert_eq!(
            std::fs::read(out.join(
                "proj/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/cccccccccccccccccccccccccccccc/deep.txt"
            ))
            .unwrap(),
            b"deep"
        );
        assert_eq!(
            std::fs::read_to_string(out.join("top.txt")).unwrap(),
            "top\n"
        );
        #[cfg(unix)]
        {
            let target = std::fs::read_link(out.join("proj/link.txt")).unwrap();
            assert_eq!(target, std::path::PathBuf::from("a.txt"));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pack_stage_timeout_bounds() {
        assert_eq!(pack_stage_timeout(0), Duration::from_secs(60));
        assert_eq!(pack_stage_timeout(300_000), Duration::from_secs(60));
        assert_eq!(pack_stage_timeout(5_000_000), Duration::from_secs(65));
        assert_eq!(pack_stage_timeout(u64::MAX), Duration::from_secs(3600));
    }

    #[test]
    fn pack_selection_rejects_empty_sources() {
        let dir = std::env::temp_dir().join(format!("lilac-pack-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("x.tar.gz");
        let err = pack_selection(&[dir.clone()], &archive, &mut |_| {}).unwrap_err();
        assert!(err.contains("为空"), "unexpected error: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unpack_commands_are_quoted() {
        assert_eq!(
            posix_unpack_command("/tmp/a'b.tar.gz", "/dest dir"),
            "tar -xzf '/tmp/a'\\''b.tar.gz' -C '/dest dir'"
        );
        assert_eq!(
            windows_unpack_script("/C:/Users/x/a.tar.gz", "/C:/dest"),
            "tar.exe -xzf 'C:\\Users\\x\\a.tar.gz' -C 'C:\\dest'"
        );
    }

    #[test]
    fn local_file_sha256_matches_known_vector() {
        let dir = std::env::temp_dir().join(format!("lilac-verify-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.txt");
        std::fs::write(&path, b"abc").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let digest = runtime.block_on(local_file_sha256(path.to_str().unwrap()));
        // SHA-256("abc") 的标准测试向量。
        assert_eq!(
            digest.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_checksum_command_parsing_and_quoting() {
        // Shell / PowerShell quoting helpers.
        assert_eq!(shell_quote("/tmp/a b'c"), "'/tmp/a b'\\''c'");
        assert_eq!(ps_quote("C:\\a'b"), "'C:\\a''b'");
        assert_eq!(windows_sftp_path("/C:/Users/test"), "C:\\Users\\test");
        assert!(
            powershell_command("Write-Output 'x'")
                .starts_with("powershell -NoProfile -NonInteractive -EncodedCommand ")
        );

        // Tool selection priority.
        assert_eq!(
            parse_posix_tools("sha256sum\nshasum\n", ChecksumAlgorithm::Sha256),
            Some(PosixHashTool::Gnu("sha256sum"))
        );
        assert_eq!(
            parse_posix_tools("shasum\n", ChecksumAlgorithm::Sha256),
            Some(PosixHashTool::Shasum("256"))
        );
        assert_eq!(
            parse_posix_tools("md5\n", ChecksumAlgorithm::Md5),
            Some(PosixHashTool::BsdMd5)
        );
        assert_eq!(parse_posix_tools("shasum\n", ChecksumAlgorithm::Md5), None);

        // GNU two-space and BSD one-space hash lines.
        assert_eq!(
            parse_hash_line(
                "900150983cd24fb0d6963f7d28e17f72  /tmp/abc.txt",
                ChecksumAlgorithm::Md5
            ),
            Some((
                "900150983cd24fb0d6963f7d28e17f72".to_string(),
                "/tmp/abc.txt".to_string()
            ))
        );
        assert_eq!(
            parse_hash_line(
                "900150983cd24fb0d6963f7d28e17f72 /tmp/abc.txt",
                ChecksumAlgorithm::Md5
            ),
            Some((
                "900150983cd24fb0d6963f7d28e17f72".to_string(),
                "/tmp/abc.txt".to_string()
            ))
        );
        assert_eq!(
            parse_hash_line("not-a-digest  /tmp/abc.txt", ChecksumAlgorithm::Md5),
            None
        );

        // Command generation quotes paths and preserves folder/recursion.
        let targets = vec![
            ChecksumTarget {
                name: "docs".into(),
                path: "/tmp/my docs".into(),
                is_dir: true,
            },
            ChecksumTarget {
                name: "a'b.txt".into(),
                path: "/tmp/a'b.txt".into(),
                is_dir: false,
            },
        ];
        let command = build_posix_checksum_command(
            &targets,
            &PosixHashTool::Gnu("sha256sum"),
            ChecksumAlgorithm::Sha256,
        );
        assert!(command.contains("find '/tmp/my docs' -type f -exec sha256sum -- {} +"));
        assert!(command.contains("sha256sum -- '/tmp/a'\\''b.txt'"));
        let ps = build_powershell_checksum_script(&targets, ChecksumAlgorithm::Sha256);
        assert!(ps.contains("Get-FileHash"));
        assert!(ps.contains("Get-ChildItem -LiteralPath '\\tmp\\my docs'"));
        assert!(ps.contains("Algorithm SHA256"));
        let win_ps = build_powershell_checksum_script(
            &[ChecksumTarget {
                name: "docs".into(),
                path: "/C:/Users/Test User/docs".into(),
                is_dir: true,
            }],
            ChecksumAlgorithm::Sha1,
        );
        assert!(win_ps.contains("Get-ChildItem -LiteralPath 'C:\\Users\\Test User\\docs'"));
        assert!(win_ps.contains("Algorithm SHA1"));

        // Embedded helper bytes and platform detection.
        assert!(!HELPER_LINUX_X86_64.is_empty());
        assert!(!HELPER_LINUX_AARCH64.is_empty());
        assert_eq!(
            parse_remote_platform("Linux\nx86_64\n"),
            Some(RemoteHelperPlatform::LinuxX8664)
        );
        assert_eq!(
            parse_remote_platform("Linux\naarch64\n"),
            Some(RemoteHelperPlatform::LinuxAarch64)
        );
        assert_eq!(parse_remote_platform("Darwin\narm64\n"), None);
        let helper_tool = PosixHashTool::Uploaded("/home/u/.local/bin/lilac-sum".into());
        let helper_cmd =
            build_posix_checksum_command(&targets, &helper_tool, ChecksumAlgorithm::Sha1);
        assert!(
            helper_cmd.contains("'/home/u/.local/bin/lilac-sum' --algo sha1 -- '/tmp/my docs'")
        );
        assert!(
            helper_cmd.contains("'/home/u/.local/bin/lilac-sum' --algo sha1 -- '/tmp/a'\\''b.txt'")
        );
        assert!(REMOTE_HELPER_VERSION.starts_with("lilac-sum "));

        // Marker parsing maps folder files with their relative display names.
        let stdout = b"__LILAC_BEGIN__:0\n\
900150983cd24fb0d6963f7d28e17f72  /tmp/my docs/sub/a.txt\n\
d41d8cd98f00b204e9800998ecf8427e  /tmp/my docs/empty.txt\n\
__LILAC_END__:0\n\
__LILAC_BEGIN__:1\n\
900150983cd24fb0d6963f7d28e17f72  /tmp/a.txt\n\
__LILAC_END__:1\n";
        let (parsed, saw) = parse_target_hash_output(stdout, &targets, ChecksumAlgorithm::Md5);
        assert!(saw);
        let results = build_checksum_results(&targets, &parsed, false);
        assert!(results.iter().any(|r| {
            r.name == "docs/sub/a.txt"
                && r.folder.as_deref() == Some("docs")
                && r.digest.as_deref() == Some("900150983cd24fb0d6963f7d28e17f72")
        }));
        assert!(results.iter().any(|r| {
            r.name == "docs/empty.txt"
                && r.digest.as_deref() == Some("d41d8cd98f00b204e9800998ecf8427e")
        }));
        assert!(results.iter().any(|r| {
            r.name == "a'b.txt"
                && r.folder.is_none()
                && r.digest.as_deref() == Some("900150983cd24fb0d6963f7d28e17f72")
        }));
        // Error markers become explicit per-target errors.
        let err_stdout =
            b"__LILAC_BEGIN__:0\n__LILAC_ERROR__:0:permission denied\n__LILAC_END__:0\n";
        let (parsed, saw) =
            parse_target_hash_output(err_stdout, &targets[..1], ChecksumAlgorithm::Md5);
        assert!(saw);
        let results = build_checksum_results(&targets[..1], &parsed, false);
        assert_eq!(results.len(), 1);
        assert!(
            results[0]
                .error
                .as_deref()
                .unwrap()
                .contains("permission denied")
        );
    }

    // ---------------------------------------------------------- 打包上传复现测试
    //
    // 环境门控的端到端复现用例：仅当设置 LILAC_PACK_REPRO 时才执行，
    // 连接 LILAC_REPRO_* 指向的 SSH/SFTP 服务器（默认本机测试 sshd），
    // 完整跑一遍 run_pack_upload（本地打包 → 上传 → 两端校验 → 远端解压）
    // 并逐阶段打印进度；任一阶段超过总时限未完成即判定为卡死。
    // 可在 x86_64-pc-windows-gnu 目标下编译后于 Wine 中运行以复现
    // Windows → Linux 的打包上传卡死问题。

    use async_trait::async_trait;
    use lilac_ssh::{
        AuthMethod, ConnectOptions, Endpoint, HostKeyStatus, KeyboardInteractivePrompt,
        PasswordPrompt, Route,
    };
    use zeroize::Zeroizing;

    struct AutoPrompts;

    #[async_trait]
    impl Prompts for AutoPrompts {
        async fn confirm_host_key(
            &self,
            _host: &str,
            _port: u16,
            _status: &HostKeyStatus,
        ) -> anyhow::Result<bool> {
            Ok(true)
        }

        async fn password(
            &self,
            _prompt: &PasswordPrompt,
        ) -> anyhow::Result<Option<Zeroizing<String>>> {
            Ok(None)
        }

        async fn keyboard_interactive(
            &self,
            prompt: &KeyboardInteractivePrompt,
        ) -> anyhow::Result<Vec<String>> {
            Ok(vec![String::new(); prompt.questions.len()])
        }
    }

    #[test]
    fn pack_upload_end_to_end_repro() {
        if std::env::var_os("LILAC_PACK_REPRO").is_none() {
            eprintln!("[repro] LILAC_PACK_REPRO unset, skipping");
            return;
        }
        let host = std::env::var("LILAC_REPRO_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let port: u16 = std::env::var("LILAC_REPRO_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2222);
        let username = std::env::var("LILAC_REPRO_USER").unwrap_or_else(|_| "lilac".into());
        let password =
            std::env::var("LILAC_REPRO_PASS").unwrap_or_else(|_| "lilac-test-pass".into());

        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("lilac-pack-repro-{pid}"));
        let _ = std::fs::remove_dir_all(&base);
        let proj = base.join("proj");
        std::fs::create_dir_all(proj.join("sub")).unwrap();
        std::fs::create_dir_all(proj.join("empty-dir")).unwrap();
        std::fs::create_dir_all(proj.join("中文目录")).unwrap();
        std::fs::write(proj.join("a.txt"), b"hello lilac\n").unwrap();
        // 300KB 伪随机（不可压缩）数据：压缩包 >100KB，覆盖断点续传 journal 路径。
        let mut seed = 0x1234_5678u32;
        let blob: Vec<u8> = (0..300_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        std::fs::write(proj.join("sub").join("b.log"), blob).unwrap();
        std::fs::write(proj.join("中文目录").join("中文文件.txt"), "中文内容\n").unwrap();
        for i in 0..300 {
            std::fs::write(proj.join("sub").join(format!("f{i}.txt")), format!("f{i}")).unwrap();
        }
        let deep = proj.join("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("deep.txt"), b"deep").unwrap();
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink("a.txt", proj.join("link.txt"));
            let _ = std::os::unix::fs::symlink("..", proj.join("sub").join("cycle"));
        }
        #[cfg(windows)]
        {
            let _ = std::os::windows::fs::symlink_file("a.txt", proj.join("link.txt"));
            let _ = std::os::windows::fs::symlink_dir("..", proj.join("sub").join("cycle"));
        }

        let remote_dir = std::env::var("LILAC_REPRO_REMOTE_DIR")
            .unwrap_or_else(|_| format!("/home/lilac/lilac-pack-repro-{pid}"));
        let known_hosts_path = base.join("known_hosts");
        let journal_dir = base.join("journal");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let outcome: Result<String, String> = runtime.block_on(async move {
            let mut opts = ConnectOptions::default();
            opts.known_hosts_path = known_hosts_path.clone();
            let prepared = PreparedConnection {
                route: Route::direct(Endpoint::new(host.clone(), port)),
                options: opts,
                methods: vec![AuthMethod::Password(Zeroizing::new(password))],
                username: username.clone(),
                login_commands: Vec::new(),
            };
            let prompts: Arc<dyn Prompts> = Arc::new(AutoPrompts);
            let mut config = SftpConfig::default();
            config.journal_dir = journal_dir.clone();
            eprintln!("[repro] establishing connection to {host}:{port} as {username}");
            let (connection, client, _home) = establish(&prepared, prompts, config)
                .await
                .map_err(|e| format!("establish failed: {e}"))?;
            eprintln!("[repro] connected");
            let conn = Arc::new(connection);
            let manager = TransferManager::new(client.clone());
            let (event_tx, mut event_rx) =
                tokio::sync::mpsc::unbounded_channel::<SftpWorkerEvent>();
            let started = std::time::Instant::now();
            let handle = tokio::spawn(run_pack_upload(
                424242,
                vec![proj.clone()],
                remote_dir.clone(),
                "lilac-pack-repro.tar.gz".to_string(),
                vec!["proj".to_string()],
                Some(conn.clone()),
                client.clone(),
                manager.clone(),
                event_tx.clone(),
            ));
            let mut last_stage = String::new();
            let mut finished: Option<Result<String, String>> = None;
            while finished.is_none() {
                let elapsed = started.elapsed();
                if elapsed > Duration::from_secs(120) {
                    return Err(format!(
                        "REPRODUCED HANG: no PackFinished within 120s; last stage: {last_stage:?}"
                    ));
                }
                let remaining = Duration::from_secs(120) - elapsed;
                match tokio::time::timeout(remaining, event_rx.recv()).await {
                    Ok(Some(SftpWorkerEvent::PackProgress {
                        message, percent, ..
                    })) => {
                        let stage = format!("{message} ({percent:?})");
                        if stage != last_stage {
                            eprintln!(
                                "[repro] t={:.1}s stage: {}",
                                started.elapsed().as_secs_f64(),
                                stage
                            );
                            last_stage = stage;
                        }
                    }
                    Ok(Some(SftpWorkerEvent::PackFinished { result, .. })) => {
                        finished = Some(result);
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return Err(format!(
                            "event channel closed before PackFinished; last stage: {last_stage:?}"
                        ));
                    }
                    Err(_) => {
                        return Err(format!(
                            "REPRODUCED HANG: event recv timed out; last stage: {last_stage:?}"
                        ));
                    }
                }
            }
            let _ = handle.await;
            let result = finished.unwrap();
            eprintln!(
                "[repro] pack finished: {result:?} in {:.1}s",
                started.elapsed().as_secs_f64()
            );
            // 远端解压产物核对：proj/a.txt 应存在，压缩包应已删除。
            match client
                .symlink_metadata(&format!("{remote_dir}/proj/a.txt"))
                .await
            {
                Ok(_) => eprintln!("[repro] remote proj/a.txt exists"),
                Err(e) => return Err(format!("remote extracted file missing: {e}")),
            }
            match client
                .symlink_metadata(&format!("{remote_dir}/lilac-pack-repro.tar.gz"))
                .await
            {
                Ok(_) => return Err("remote archive was not cleaned up".into()),
                Err(_) => eprintln!("[repro] remote archive cleaned up"),
            }
            let _ = conn
                .execute(&format!("rm -rf {}", shell_quote(&remote_dir)))
                .await;
            result
        });
        let _ = std::fs::remove_dir_all(&base);
        match &outcome {
            Ok(msg) => eprintln!("[repro] SUCCESS: {msg}"),
            Err(e) => eprintln!("[repro] FAILED: {e}"),
        }
        outcome.expect("pack upload repro");
    }
}
