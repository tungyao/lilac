//! SFTP 后台工作器：通过 `lilac_ssh::Connection::open_sftp` 打开 SFTP 子系统通道，
//! 交给 `lilac_sftp::SftpClient` 做目录/文件操作，并使用 `TransferManager` 执行
//! 分块并行、可断点续传的上传/下载队列。
//!
//! 工作器运行在全局 Tokio 运行时上，通过命令/事件通道与 `SftpView` 通信；
//! 主机密钥确认、缺失密码等交互复用 `ssh_backend::ChannelPrompts`（经应用级对话框）。

use crate::ssh_backend::{ChannelPrompts, PreparedConnection, UiEvent, describe_ssh_error};
use crate::sync_records::{self, SyncDirection, SyncRecord, SyncRecordFile, SyncSessionMeta};
use crate::toast::ToastKind;
use lilac_sftp::{
    ChecksumAlgorithm, ConflictPolicy, EntryKind, SftpClient, SftpConfig, SftpEntry, TransferId,
    TransferManager, TransferRequest, TransferView,
};
use lilac_ssh::{Connection, Prompts};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
    },
    Download {
        sources: Vec<String>,
        local_dir: PathBuf,
        remote_dir: String,
        backup: bool,
    },
    /// 将本地备份文件恢复到远端原始目标路径。
    RestoreFile {
        record_id: String,
        file_index: usize,
        local_path: PathBuf,
        remote_path: String,
    },
    /// 流式计算一个或多个远端文件的校验值（不下载到本地）。
    Checksum {
        request_id: u64,
        files: Vec<(String, String)>,
        algorithm: ChecksumAlgorithm,
    },
    CancelBatch {
        id: TransferId,
    },
    CancelAll,
    ClearFinished,
    Retry,
}

/// 单个文件校验值计算结果。
#[derive(Clone, Debug)]
pub struct ChecksumFileResult {
    pub name: String,
    pub path: String,
    pub size: Option<u64>,
    pub digest: Option<String>,
    pub error: Option<String>,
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
    /// 同步记录索引发生变化（新建记录 / 恢复完成）。
    SyncRecordsChanged,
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
        results: Vec<ChecksumFileResult>,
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

async fn list_dir(
    client: &Arc<SftpClient>,
    path: &str,
    event_tx: &UnboundedSender<SftpWorkerEvent>,
) {
    match client.list_dir(path).await {
        Ok(entries) => {
            let _ = event_tx.send(SftpWorkerEvent::Listing {
                path: path.to_string(),
                entries: convert_entries(entries),
                error: None,
            });
        }
        Err(err) => {
            let _ = event_tx.send(SftpWorkerEvent::Listing {
                path: path.to_string(),
                entries: Vec::new(),
                error: Some(format!("无法读取远程目录：{err}")),
            });
        }
    }
}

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

fn spawn_transfer_forwarder(
    manager: TransferManager,
    event_tx: UnboundedSender<SftpWorkerEvent>,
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
                        if event_tx.send(SftpWorkerEvent::Transfers { snapshot }).is_err() {
                            break;
                        }
                    }
                }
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

/// 运行 SFTP 后台工作器（在全局 Tokio 运行时中 spawn）。
pub async fn run_sftp_worker(
    prepared: PreparedConnection,
    app_event_tx: UnboundedSender<UiEvent>,
    event_tx: UnboundedSender<SftpWorkerEvent>,
    mut command_rx: UnboundedReceiver<SftpWorkerCommand>,
    journal_dir: PathBuf,
    parallel_files: usize,
    sync_meta: SyncSessionMeta,
) {
    let prompts: Arc<dyn Prompts> = Arc::new(ChannelPrompts {
        term_id: "sftp".into(),
        event_tx: app_event_tx,
    });
    let mut config = SftpConfig::default();
    config.parallel_files = parallel_files.clamp(1, 10);
    config.journal_dir = journal_dir;

    let mut conn: Option<Connection> = None;
    let mut client: Option<Arc<SftpClient>> = None;
    let mut manager: Option<TransferManager> = None;
    let mut forwarder_stop: Option<tokio::sync::oneshot::Sender<()>> = None;

    // 首次连接
    match establish(&prepared, prompts.clone(), config.clone()).await {
        Ok((connection, client_arc, home)) => {
            conn = Some(connection);
            client = Some(client_arc.clone());
            let mgr = TransferManager::new(client_arc.clone());
            manager = Some(mgr.clone());
            forwarder_stop = Some(spawn_transfer_forwarder(mgr, event_tx.clone()));
            let _ = event_tx.send(SftpWorkerEvent::Connected { home: home.clone() });
            list_dir(&client_arc, &home, &event_tx).await;
        }
        Err(message) => {
            let _ = event_tx.send(SftpWorkerEvent::ConnectFailed { message });
        }
    }

    loop {
        let Some(command) = command_rx.recv().await else {
            break;
        };
        match command {
            SftpWorkerCommand::Retry => {
                if conn.is_some() {
                    continue;
                }
                match establish(&prepared, prompts.clone(), config.clone()).await {
                    Ok((connection, client_arc, home)) => {
                        conn = Some(connection);
                        client = Some(client_arc.clone());
                        let mgr = TransferManager::new(client_arc.clone());
                        manager = Some(mgr.clone());
                        forwarder_stop = Some(spawn_transfer_forwarder(mgr, event_tx.clone()));
                        let _ = event_tx.send(SftpWorkerEvent::Connected { home: home.clone() });
                        list_dir(&client_arc, &home, &event_tx).await;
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
                            files,
                            algorithm,
                        } => {
                            let results = files
                                .into_iter()
                                .map(|(name, path)| ChecksumFileResult {
                                    name,
                                    path,
                                    size: None,
                                    digest: None,
                                    error: Some("SFTP 未连接，无法计算校验值。".into()),
                                })
                                .collect();
                            let _ = event_tx.send(SftpWorkerEvent::ChecksumFinished {
                                request_id,
                                algorithm,
                                results,
                            });
                        }
                        _ => {
                            let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                                refresh_path: Some(String::new()),
                                toast: Some((
                                    ToastKind::Warning,
                                    "SFTP 未连接".into(),
                                    "会话尚未连接，请先点击「重试连接」。".into(),
                                )),
                            });
                        }
                    }
                    continue;
                };
                match other {
                    SftpWorkerCommand::ListDir { path } => {
                        list_dir(&client_arc, &path, &event_tx).await;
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
                    } => {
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
                    } => {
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
                        files,
                        algorithm,
                    } => {
                        let client_task = client_arc.clone();
                        let event_tx_task = event_tx.clone();
                        tokio::spawn(async move {
                            let mut results = Vec::with_capacity(files.len());
                            for (name, path) in files {
                                match client_task.metadata(&path).await {
                                    Ok(meta) if meta.kind == EntryKind::File => {
                                        match client_task.checksum_file(&path, algorithm).await {
                                            Ok(digest) => results.push(ChecksumFileResult {
                                                name,
                                                path,
                                                size: Some(meta.size),
                                                digest: Some(digest),
                                                error: None,
                                            }),
                                            Err(err) => results.push(ChecksumFileResult {
                                                name,
                                                path,
                                                size: Some(meta.size),
                                                digest: None,
                                                error: Some(format!("计算校验值失败：{err}")),
                                            }),
                                        }
                                    }
                                    Ok(_) => results.push(ChecksumFileResult {
                                        name,
                                        path,
                                        size: None,
                                        digest: None,
                                        error: Some("不是普通文件，无法计算校验值。".into()),
                                    }),
                                    Err(err) => results.push(ChecksumFileResult {
                                        name,
                                        path,
                                        size: None,
                                        digest: None,
                                        error: Some(format!("无法读取远端文件信息：{err}")),
                                    }),
                                }
                            }
                            let _ = event_tx_task.send(SftpWorkerEvent::ChecksumFinished {
                                request_id,
                                algorithm,
                                results,
                            });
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
                    SftpWorkerCommand::Retry => {}
                }
            }
        }
    }

    // 清理：停止事件转发、取消队列并断开底层 SSH 连接
    drop(forwarder_stop);
    if let Some(mgr) = &manager {
        mgr.cancel_all();
    }
    drop(manager);
    drop(client);
    if let Some(connection) = conn {
        let _ = connection.disconnect().await;
    }
}
