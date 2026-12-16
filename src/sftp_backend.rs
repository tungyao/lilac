//! SFTP 后台工作器：通过 `lilac_ssh::Connection::open_sftp` 打开 SFTP 子系统通道，
//! 交给 `lilac_sftp::SftpClient` 做目录/文件操作，并使用 `TransferManager` 执行
//! 分块并行、可断点续传的上传/下载队列。
//!
//! 工作器运行在全局 Tokio 运行时上，通过命令/事件通道与 `SftpView` 通信；
//! 主机密钥确认、缺失密码等交互复用 `ssh_backend::ChannelPrompts`（经应用级对话框）。

use crate::ssh_backend::{ChannelPrompts, PreparedConnection, UiEvent, describe_ssh_error};
use crate::toast::ToastKind;
use lilac_sftp::{
    ConflictPolicy, EntryKind, SftpClient, SftpConfig, SftpEntry, TransferId, TransferManager,
    TransferRequest, TransferView,
};
use lilac_ssh::{Connection, Prompts};
use std::path::PathBuf;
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
    },
    Download {
        sources: Vec<String>,
        local_dir: PathBuf,
    },
    CancelBatch {
        id: TransferId,
    },
    CancelAll,
    ClearFinished,
    Retry,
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

/// 运行 SFTP 后台工作器（在全局 Tokio 运行时中 spawn）。
pub async fn run_sftp_worker(
    prepared: PreparedConnection,
    app_event_tx: UnboundedSender<UiEvent>,
    event_tx: UnboundedSender<SftpWorkerEvent>,
    mut command_rx: UnboundedReceiver<SftpWorkerCommand>,
    journal_dir: PathBuf,
    parallel_files: usize,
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
                    let _ = event_tx.send(SftpWorkerEvent::OperationDone {
                        refresh_path: Some(String::new()),
                        toast: Some((
                            ToastKind::Warning,
                            "SFTP 未连接".into(),
                            "会话尚未连接，请先点击「重试连接」。".into(),
                        )),
                    });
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
                    SftpWorkerCommand::Upload { sources, dest_dir } => {
                        let Some(mgr) = manager.as_ref() else {
                            continue;
                        };
                        let request = TransferRequest::upload(sources, dest_dir)
                            .with_conflict_policy(ConflictPolicy::Ask);
                        let (toast, failed) = match mgr.enqueue(request) {
                            Ok(_) => (
                                Some((
                                    ToastKind::Info,
                                    "已加入上传队列".to_string(),
                                    "文件将分块并行传输，大文件支持断点续传。".to_string(),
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
                    SftpWorkerCommand::Download { sources, local_dir } => {
                        let Some(mgr) = manager.as_ref() else {
                            continue;
                        };
                        let request = TransferRequest::download(sources, local_dir)
                            .with_conflict_policy(ConflictPolicy::Ask);
                        let (toast, failed) = match mgr.enqueue(request) {
                            Ok(_) => (
                                Some((
                                    ToastKind::Info,
                                    "已加入下载队列".to_string(),
                                    "文件将分块并行传输，大文件支持断点续传。".to_string(),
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
