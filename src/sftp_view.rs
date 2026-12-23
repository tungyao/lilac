//! WinSCP Commander 风格的双栏 SFTP 视图。
//!
//! - 左：本地面板（真实 `std::fs` 浏览与新建/重命名/删除）
//! - 右：远程面板（真实 SFTP 会话：`lilac-ssh::open_sftp` + `lilac-sftp`，
//!   列目录、新建/重命名/删除、分块传输、断点续传与进度队列；未连接目标保留
//!   内存演示会话作离线回退）
//! - 中间：上传 / 下载箭头按钮
//! - 底部：传输队列（逐文件进度条、速度、ETA、取消、清除）

use crate::bookmarks::{BookmarkSide, DirectoryBookmark, default_bookmark_name};
use crate::editor_window::{
    EditorWindowEvent, EditorWindowView, ExternalOpener, classify_editor_bytes, find_in_path,
    next_editor_request_id, open_file_with,
};
use crate::models::{VerifyState, format_eta, format_size, format_speed, format_timestamp_short};
use crate::preview_window::{PreviewWindowEvent, PreviewWindowView, preview_kind_for};
use crate::sftp_backend::{
    ChecksumFileResult, ChecksumMethod, ChecksumTarget, EditorFileContent, MAX_PREVIEW_FILE_BYTES,
    MAX_TEXT_FILE_BYTES, RemoteEntryRow, SftpWorkerCommand, SftpWorkerEvent,
};
use crate::ssh_backend::{PreparedConnection, UiEvent};
use crate::strings::sftp as S;
use crate::sync_records::{SyncRecord, SyncSessionMeta};
use crate::theme::soft_shadow;
use crate::toast::ToastKind;
use crate::widgets::{icon, icon_button, pill, switch_track};
use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lilac_sftp::{ChecksumAlgorithm, ChecksumHasher, FileState, TransferId, TransferView};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::UnboundedSender;

/// 全局传输中心用的 SFTP 工作器会话编号分配器（每个真实会话唯一）。
static NEXT_SFTP_SESSION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_sftp_session_id() -> u64 {
    NEXT_SFTP_SESSION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// 打开 SFTP 标签页所需的会话信息。
#[derive(Clone, Debug)]
pub struct SftpSessionInfo {
    pub host_id: Option<String>,
    pub title: String,
    pub address: String,
    pub port: u16,
    pub username: String,
    /// 真实连接已就绪时为 false；演示/未连接时为 true。
    pub demo: bool,
}

/// SftpView 向父级（LilacApp）发出的通知。
#[derive(Clone, Debug)]
pub enum SftpViewEvent {
    Toast {
        kind: ToastKind,
        title: String,
        message: String,
    },
    /// 同步记录索引发生变化，父级应刷新记录窗口与计数。
    SyncRecordsChanged,
    /// 远程恢复任务完成（成功或失败）。
    RemoteRestoreFinished { result: Result<(), String> },
    /// 面板状态变化（目录/排序/开关），父级应保存会话恢复快照。
    SessionStateChanged,
    /// 无工作器连接的占位标签请求重新连接（会话恢复的快速连接标签），
    /// 需要父级弹出密码询问并重新建连。
    ReconnectRequested,
    /// 请求加入目录书签（命名已确认；父级负责持久化并广播给所有 SFTP 视图）。
    BookmarkAddRequested { bookmark: DirectoryBookmark },
    /// 请求移除目录书签。
    BookmarkRemoveRequested { id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneSide {
    Local,
    Remote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferDir {
    Upload,
    Download,
}

#[derive(Clone, Debug)]
struct FileRow {
    name: String,
    is_dir: bool,
    is_symlink: bool,
    size: u64,
    modified: Option<i64>,
    /// 类型 / 权限列文案。
    type_label: String,
}

impl FileRow {
    fn size_label(&self) -> String {
        if self.is_dir {
            "—".into()
        } else {
            format_size(self.size)
        }
    }
}

/// 面板列排序的列与方向（点击列头切换；文件夹始终排在文件之前）。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) enum SortColumn {
    #[default]
    Name,
    Size,
    Modified,
    Type,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) enum SortDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct PaneSort {
    pub(crate) column: SortColumn,
    pub(crate) direction: SortDirection,
}

/// 会话恢复用的面板状态快照（不含任何凭据）。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct SftpPaneSession {
    pub local_cwd: String,
    pub remote_cwd: String,
    pub local_sort: PaneSort,
    pub remote_sort: PaneSort,
    pub show_hidden: bool,
    /// 每面板独立的隐藏文件显示开关；旧会话无此字段时回退到上面的全局字段。
    #[serde(default)]
    pub local_show_hidden: Option<bool>,
    #[serde(default)]
    pub remote_show_hidden: Option<bool>,
    pub sync_browse: bool,
    pub backup_enabled: bool,
    /// 传输完成后自动校验（旧会话文件无此字段时默认开启）。
    #[serde(default = "default_true")]
    pub verify_enabled: bool,
}

impl SftpPaneSession {
    pub(crate) fn local_hidden_visible(&self) -> bool {
        self.local_show_hidden.unwrap_or(self.show_hidden)
    }

    pub(crate) fn remote_hidden_visible(&self) -> bool {
        self.remote_show_hidden.unwrap_or(self.show_hidden)
    }
}

fn default_true() -> bool {
    true
}

/// 点击列头后的新排序：同一列切换方向，换列则以升序开始。
fn resolve_sort_click(current: PaneSort, clicked: SortColumn) -> PaneSort {
    if current.column == clicked {
        PaneSort {
            column: clicked,
            direction: match current.direction {
                SortDirection::Asc => SortDirection::Desc,
                SortDirection::Desc => SortDirection::Asc,
            },
        }
    } else {
        PaneSort {
            column: clicked,
            direction: SortDirection::Asc,
        }
    }
}

fn file_row_extension(row: &FileRow) -> String {
    let name = row.name.trim();
    match name.rfind('.') {
        // 以点开头的隐藏文件（如 `.bashrc`）没有扩展名。
        Some(0) | None => String::new(),
        Some(idx) => name[idx + 1..].to_lowercase(),
    }
}

fn file_row_cmp(a: &FileRow, b: &FileRow, sort: PaneSort) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // 文件夹始终在文件之前（与升/降序无关），组内按所选列排序。
    let grouped = b.is_dir.cmp(&a.is_dir);
    if grouped != Ordering::Equal {
        return grouped;
    }
    let by_column = match sort.column {
        SortColumn::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        SortColumn::Size => a.size.cmp(&b.size),
        SortColumn::Modified => a.modified.cmp(&b.modified),
        SortColumn::Type => file_row_extension(a)
            .cmp(&file_row_extension(b))
            .then_with(|| a.type_label.cmp(&b.type_label)),
    };
    let directed = match sort.direction {
        SortDirection::Asc => by_column,
        SortDirection::Desc => by_column.reverse(),
    };
    directed.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
}

fn sort_file_rows(rows: &mut [FileRow], sort: PaneSort) {
    rows.sort_by(|a, b| file_row_cmp(a, b, sort));
}

/// 按名称把旧选中行映射到排序后的新索引（同目录内名称唯一）。
fn remap_selection_by_name(
    entries: &[FileRow],
    selected_names: &BTreeSet<String>,
    anchor_name: Option<&str>,
) -> (BTreeSet<usize>, Option<usize>) {
    let mut selected = BTreeSet::new();
    let mut anchor = None;
    for (idx, row) in entries.iter().enumerate() {
        if selected_names.contains(&row.name) {
            selected.insert(idx);
        }
        if anchor_name == Some(row.name.as_str()) {
            anchor = Some(idx);
        }
    }
    (selected, anchor)
}

// ------------------------------------------------------------ 内置文本编辑器

/// 按扩展名判定语法高亮语言；返回 None 表示走纯文本展示。
/// 注意：这里只决定着色，所有文件（任意扩展名/无扩展名/二进制）都可由
/// 内置编辑器打开（二进制为只读十六进制预览），见 `classify_editor_bytes`。
pub(crate) fn text_language_for(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    let ext = match lower.rfind('.') {
        Some(0) | None => return None,
        Some(idx) => &lower[idx + 1..],
    };
    Some(match ext {
        "txt" | "text" | "log" | "ini" | "cfg" | "conf" | "properties" | "env" => "plaintext",
        "md" | "markdown" => "markdown",
        "rs" => "rust",
        "py" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "jsx" => "javascript",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => "cpp",
        "java" => "java",
        "go" => "go",
        "sh" | "bash" | "zsh" => "bash",
        "html" | "htm" => "html",
        "css" => "css",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "xml" | "svg" => "xml",
        "sql" => "sql",
        "csv" | "tsv" => "plaintext",
        "lua" => "lua",
        "rb" => "ruby",
        "php" => "php",
        _ => return None,
    })
}

/// 读取本地文件前缀供编辑器打开：最多 `max_len` 字节，多读 1 字节探测
/// 是否超限（超限只返回上限内字节并标记 truncated，与远端行为一致）。
fn read_local_prefix(path: &Path, max_len: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take((max_len + 1) as u64)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > max_len;
    if truncated {
        bytes.truncate(max_len);
    }
    Ok((bytes, truncated))
}

/// 右键「用外部编辑器打开」待处理的远端文件（读取完成后写临时文件并打开）。
#[derive(Clone)]
struct ExternalOpen {
    remote_path: String,
    name: String,
    opener: ExternalOpener,
}

/// 监听临时文件：外部编辑器改动落盘后把新内容投递给 SftpView 写回远端。
fn watch_external_file(
    temp_path: PathBuf,
    remote_path: String,
    original: Vec<u8>,
    ev_tx: UnboundedSender<SftpWorkerEvent>,
) {
    std::thread::spawn(move || {
        let mut last = original;
        loop {
            std::thread::sleep(Duration::from_millis(1000));
            let Ok(bytes) = std::fs::read(&temp_path) else {
                break;
            };
            if bytes == last {
                continue;
            }
            std::thread::sleep(Duration::from_millis(250));
            let Ok(bytes2) = std::fs::read(&temp_path) else {
                break;
            };
            if bytes2 != last {
                let sent = ev_tx.send(SftpWorkerEvent::ExternalFileEdited {
                    remote_path: remote_path.clone(),
                    content: bytes2.clone(),
                });
                if sent.is_err() {
                    break;
                }
                last = bytes2;
            }
        }
    });
}

#[derive(Clone, Debug)]
struct MockNode {
    is_dir: bool,
    size: u64,
    modified: i64,
    mode: u32,
}

/// 演示用远端文件系统（扁平路径表）。
struct MockFs {
    nodes: BTreeMap<String, MockNode>,
    demo_user: String,
    now: i64,
}

fn normalize_remote(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        "/".into()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn remote_parent(path: &str) -> String {
    let norm = normalize_remote(path);
    if norm == "/" {
        return "/".into();
    }
    match norm.rfind('/') {
        Some(0) | None => "/".into(),
        Some(idx) => norm[..idx].to_string(),
    }
}

/// 面板当前目录是否已是根（根下没有上一层，不显示 `..` 行）。
fn pane_is_root(side: PaneSide, cwd: &str) -> bool {
    match side {
        PaneSide::Local => PathBuf::from(cwd).parent().is_none(),
        PaneSide::Remote => remote_parent(cwd) == cwd,
    }
}

fn remote_join(dir: &str, name: &str) -> String {
    let dir = normalize_remote(dir);
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn remote_name(path: &str) -> String {
    let norm = normalize_remote(path);
    if norm == "/" {
        "/".into()
    } else {
        norm.rsplit('/').next().unwrap_or(&norm).to_string()
    }
}

fn remote_row_to_file_row(row: RemoteEntryRow) -> FileRow {
    FileRow {
        name: row.name,
        is_dir: row.is_dir,
        is_symlink: row.is_symlink,
        size: row.size,
        modified: row.modified_ms,
        type_label: row.type_label,
    }
}

fn mode_label(is_dir: bool, is_symlink: bool, mode: Option<u32>) -> String {
    let kind = if is_symlink {
        "链接"
    } else if is_dir {
        "文件夹"
    } else {
        "文件"
    };
    match mode {
        Some(m) => format!("{kind} {:o}", m & 0o777),
        None => kind.to_string(),
    }
}

impl MockFs {
    fn demo(username: &str, now: i64) -> Self {
        let user = if username.trim().is_empty() {
            "user"
        } else {
            username.trim()
        };
        let mut fs = Self {
            nodes: BTreeMap::new(),
            demo_user: user.to_string(),
            now,
        };
        let h = 3_600_000i64;
        fs.add_node("/", true, 0, 0o755, now - 200 * h);
        fs.add_node("/home", true, 0, 0o755, now - 180 * h);
        fs.add_node("/etc", true, 0, 0o755, now - 180 * h);
        fs.add_node("/var", true, 0, 0o755, now - 180 * h);
        fs.add_node("/var/log", true, 0, 0o755, now - 180 * h);
        fs.add_node("/var/www", true, 0, 0o755, now - 180 * h);
        fs.add_node("/var/www/html", true, 0, 0o755, now - 180 * h);
        fs.add_node("/etc/nginx", true, 0, 0o755, now - 120 * h);
        fs.add_node("/etc/nginx/sites-enabled", true, 0, 0o755, now - 120 * h);
        fs.add_node("/etc/ssh", true, 0, 0o755, now - 120 * h);

        let home = format!("/home/{user}");
        fs.add_node(&home, true, 0, 0o750, now - 90 * h);
        fs.add_node(&format!("{home}/projects"), true, 0, 0o755, now - 48 * h);
        fs.add_node(
            &format!("{home}/projects/lilac"),
            true,
            0,
            0o755,
            now - 5 * h,
        );
        fs.add_node(
            &format!("{home}/projects/api"),
            true,
            0,
            0o755,
            now - 22 * h,
        );
        fs.add_node(&format!("{home}/logs"), true, 0, 0o755, now - 2 * h);
        fs.add_node(&format!("{home}/backups"), true, 0, 0o755, now - 14 * h);
        fs.add_node(&format!("{home}/.ssh"), true, 0, 0o700, now - 30 * h);

        fs.add_node(
            &format!("{home}/projects/lilac/README.md"),
            false,
            4_286,
            0o644,
            now - 5 * h,
        );
        fs.add_node(
            &format!("{home}/projects/lilac/Cargo.toml"),
            false,
            824,
            0o644,
            now - 9 * h,
        );
        fs.add_node(
            &format!("{home}/projects/lilac/src"),
            true,
            0,
            0o755,
            now - 6 * h,
        );
        fs.add_node(
            &format!("{home}/projects/lilac/src/main.rs"),
            false,
            18_432,
            0o644,
            now - 6 * h,
        );
        fs.add_node(
            &format!("{home}/projects/api/main.rs"),
            false,
            12_290,
            0o644,
            now - 22 * h,
        );
        fs.add_node(
            &format!("{home}/projects/api/Cargo.toml"),
            false,
            512,
            0o644,
            now - 22 * h,
        );

        fs.add_node(
            &format!("{home}/logs/access.log"),
            false,
            2_486_272,
            0o640,
            now - 40_000,
        );
        fs.add_node(
            &format!("{home}/logs/error.log"),
            false,
            131_072,
            0o640,
            now - 3 * h,
        );
        fs.add_node(
            &format!("{home}/logs/deploy.log"),
            false,
            36_864,
            0o640,
            now - 26 * h,
        );
        fs.add_node(
            &format!("{home}/backups/db-2026-12-15.sql.gz"),
            false,
            50_331_648,
            0o600,
            now - 16 * h,
        );
        fs.add_node(
            &format!("{home}/backups/www-2026-12-14.tar.gz"),
            false,
            125_829_120,
            0o600,
            now - 40 * h,
        );
        fs.add_node(
            &format!("{home}/.ssh/authorized_keys"),
            false,
            1_228,
            0o600,
            now - 60 * h,
        );
        fs.add_node(
            &format!("{home}/.ssh/config"),
            false,
            342,
            0o644,
            now - 60 * h,
        );
        fs.add_node(
            &format!("{home}/.bashrc"),
            false,
            3_776,
            0o644,
            now - 80 * h,
        );
        fs.add_node(&format!("{home}/.env"), false, 512, 0o600, now - 12 * h);
        fs.add_node(
            &format!("{home}/README.md"),
            false,
            2_140,
            0o644,
            now - 20 * h,
        );
        fs.add_node(
            &format!("{home}/deploy.sh"),
            false,
            6_552,
            0o755,
            now - 10 * h,
        );

        fs.add_node("/etc/nginx/nginx.conf", false, 2_896, 0o644, now - 120 * h);
        fs.add_node(
            "/etc/nginx/sites-enabled/default",
            false,
            1_536,
            0o644,
            now - 120 * h,
        );
        fs.add_node("/etc/ssh/sshd_config", false, 3_224, 0o644, now - 120 * h);
        fs.add_node("/var/log/syslog", false, 986_112, 0o640, now - 5_000);
        fs.add_node(
            "/var/www/html/index.html",
            false,
            1_024,
            0o644,
            now - 96 * h,
        );
        fs
    }

    fn add_node(&mut self, path: &str, is_dir: bool, size: u64, mode: u32, modified: i64) {
        self.nodes.insert(
            normalize_remote(path),
            MockNode {
                is_dir,
                size,
                modified,
                mode,
            },
        );
    }

    fn ensure_parents(&mut self, path: &str) {
        let mut current = remote_parent(path);
        let mut chain = Vec::new();
        while current != "/" {
            chain.push(current.clone());
            current = remote_parent(&current);
        }
        for dir in chain.into_iter().rev() {
            self.nodes.entry(dir).or_insert(MockNode {
                is_dir: true,
                size: 0,
                modified: self.now,
                mode: 0o755,
            });
        }
    }

    fn home(&self) -> String {
        format!("/home/{}", self.demo_user)
    }

    fn list(&self, path: &str, show_hidden: bool) -> Result<Vec<FileRow>, String> {
        let dir = normalize_remote(path);
        let Some(node) = self.nodes.get(&dir) else {
            return Err(format!("目录不存在：{dir}"));
        };
        if !node.is_dir {
            return Err(format!("不是目录：{dir}"));
        }
        let mut rows: Vec<FileRow> = self
            .nodes
            .iter()
            .filter_map(|(p, n)| {
                if p == "/" || remote_parent(p) != dir {
                    return None;
                }
                let name = remote_name(p);
                if !show_hidden && name.starts_with('.') {
                    return None;
                }
                Some(FileRow {
                    name,
                    is_dir: n.is_dir,
                    is_symlink: false,
                    size: n.size,
                    modified: Some(n.modified),
                    type_label: mode_label(n.is_dir, false, Some(n.mode)),
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(rows)
    }

    fn mkdir(&mut self, path: &str) -> Result<(), String> {
        let dir = normalize_remote(path);
        if dir == "/" {
            return Err("目录已存在。".into());
        }
        if self.nodes.contains_key(&dir) {
            return Err(format!("同名文件或文件夹已存在：{}", remote_name(&dir)));
        }
        if let Some(parent) = self.nodes.get(&remote_parent(&dir))
            && !parent.is_dir
        {
            return Err("上级路径不是目录。".into());
        }
        self.ensure_parents(&dir);
        self.add_node(&dir, true, 0, 0o755, self.now);
        Ok(())
    }

    fn rename(&mut self, from: &str, new_name: &str) -> Result<String, String> {
        let from = normalize_remote(from);
        if from == "/" {
            return Err("不能重命名根目录。".into());
        }
        let new_name = new_name.trim();
        if new_name.is_empty() || new_name.contains('/') || new_name == "." || new_name == ".." {
            return Err("名称无效。".into());
        }
        let to = remote_join(&remote_parent(&from), new_name);
        if self.nodes.contains_key(&to) {
            return Err(format!("目标名称已存在：{new_name}"));
        }
        let prefix = format!("{from}/");
        let moved: Vec<(String, MockNode)> = self
            .nodes
            .iter()
            .filter(|(p, _)| *p == &from || p.starts_with(&prefix))
            .map(|(p, n)| (p.clone(), n.clone()))
            .collect();
        for (p, _) in &moved {
            self.nodes.remove(p);
        }
        for (p, node) in moved {
            let new_path = if p == from {
                to.clone()
            } else {
                format!("{to}/{}", &p[prefix.len()..])
            };
            self.nodes.insert(new_path, node);
        }
        Ok(to)
    }

    fn remove(&mut self, path: &str) -> Result<(), String> {
        let path = normalize_remote(path);
        if path == "/" {
            return Err("不能删除根目录。".into());
        }
        if !self.nodes.contains_key(&path) {
            return Err("文件或目录不存在。".into());
        }
        let prefix = format!("{path}/");
        self.nodes
            .retain(|p, _| p != &path && !p.starts_with(&prefix));
        Ok(())
    }

    fn add_uploaded_file(&mut self, dir: &str, name: &str, size: u64) {
        let path = remote_join(dir, name);
        self.ensure_parents(&path);
        self.nodes.insert(
            path,
            MockNode {
                is_dir: false,
                size,
                modified: self.now,
                mode: 0o644,
            },
        );
    }
}

struct PaneState {
    cwd: String,
    entries: Vec<FileRow>,
    /// 多选中的行索引集合（按索引有序，渲染与传输时顺序稳定）。
    selected: BTreeSet<usize>,
    /// Shift 连选的锚点。
    anchor: Option<usize>,
    error: Option<String>,
    path_input: Entity<InputState>,
    /// 当前列排序（点击列头切换，两侧面板各自独立）。
    sort: PaneSort,
    /// 本面板是否显示隐藏条目（点开头名称的文件/文件夹；本地另含 Windows 隐藏属性）。
    show_hidden: bool,
    /// 列表滚动句柄；进入新目录 / 换排序 / 重连时回到顶部。
    scroll_handle: ScrollHandle,
}

impl PaneState {
    fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    fn reset_scroll(&self) {
        self.scroll_handle.set_offset(Point::default());
    }

    /// 按 `sort` 重排条目，并按名称把原选中项/锚点映射到新索引。
    fn apply_sort(&mut self, sort: PaneSort) {
        self.sort = sort;
        let selected_names: BTreeSet<String> = self
            .selected_rows()
            .into_iter()
            .map(|(_, row)| row.name)
            .collect();
        let anchor_name = self
            .anchor
            .and_then(|idx| self.entries.get(idx))
            .map(|row| row.name.clone());
        sort_file_rows(&mut self.entries, sort);
        let (selected, anchor) =
            remap_selection_by_name(&self.entries, &selected_names, anchor_name.as_deref());
        self.selected = selected;
        self.anchor = anchor;
    }

    fn selected_indices(&self) -> Vec<usize> {
        self.selected
            .iter()
            .copied()
            .filter(|i| *i < self.entries.len())
            .collect()
    }

    fn selected_rows(&self) -> Vec<(usize, FileRow)> {
        self.selected_indices()
            .into_iter()
            .filter_map(|i| self.entries.get(i).cloned().map(|r| (i, r)))
            .collect()
    }

    fn single_selection(&self) -> Option<(usize, &FileRow)> {
        let mut indices = self.selected_indices();
        if indices.len() != 1 {
            return None;
        }
        let idx = indices.pop()?;
        self.entries.get(idx).map(|r| (idx, r))
    }

    fn has_selection(&self) -> bool {
        !self.selected_indices().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TransferStatus {
    Running,
    Done,
    Failed(String),
    Canceled,
    Skipped,
}

struct TransferItem {
    id: u64,
    direction: TransferDir,
    name: String,
    #[allow(dead_code)]
    source_label: String,
    dest_label: String,
    total: u64,
    transferred: u64,
    speed_bps: f64,
    eta_secs: Option<u64>,
    status: TransferStatus,
    /// 传输后校验结果（队列行内徽标显示）。
    verify: VerifyState,
    ticks: u32,
    mock: bool,
    batch: Option<TransferId>,
    file_key: Option<u64>,
}

impl TransferItem {
    fn progress(&self) -> f32 {
        if self.total == 0 {
            if matches!(self.status, TransferStatus::Done) {
                1.0
            } else {
                0.0
            }
        } else {
            (self.transferred as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

enum SftpDialog {
    NewFolder {
        side: PaneSide,
        input: Entity<InputState>,
        error: Option<String>,
    },
    Rename {
        side: PaneSide,
        index: usize,
        input: Entity<InputState>,
        error: Option<String>,
    },
    Delete {
        side: PaneSide,
        /// (名称, 是否为目录)
        items: Vec<(String, bool)>,
    },
    /// 打包上传前确认：远端目录已有同名条目，解压将覆盖。
    PackOverwrite {
        sources: Vec<PathBuf>,
        remote_dir: String,
        conflicts: Vec<String>,
    },
    /// 加入书签时输入名称（路径已确定）。
    BookmarkName {
        side: PaneSide,
        path: String,
        input: Entity<InputState>,
        error: Option<String>,
    },
    Checksum(ChecksumDialogState),
}

/// 打包上传进行中任务的展示状态（阶段文案 + 打包百分比）。
#[derive(Clone, Debug)]
struct PackJobUi {
    message: String,
    percent: Option<u32>,
}

#[derive(Clone)]
struct ChecksumDialogState {
    side: PaneSide,
    algorithm: ChecksumAlgorithm,
    target_count: usize,
    results: Vec<ChecksumFileResult>,
    loading: bool,
    request_id: u64,
    method: Option<ChecksumMethod>,
}

#[derive(Clone)]
struct LocalChecksumInput {
    name: String,
    path: PathBuf,
    folder: Option<String>,
}

#[derive(Clone)]
struct SftpContextMenu {
    side: PaneSide,
    /// 相对 SftpView 根容器的坐标。
    position: Point<Pixels>,
    /// `Some` 表示在文件行上右键；`None` 表示空白处右键。
    row: Option<usize>,
}

#[derive(Clone)]
enum SftpDragPayload {
    Local {
        paths: Vec<PathBuf>,
        name: String,
        count: usize,
    },
    Remote {
        paths: Vec<String>,
        name: String,
        count: usize,
    },
}

impl SftpDragPayload {
    fn preview_label(&self) -> String {
        match self {
            SftpDragPayload::Local { name, count, .. } => {
                if *count > 1 {
                    format!("上传 {count} 项到远端")
                } else {
                    format!("上传 {name}")
                }
            }
            SftpDragPayload::Remote { name, count, .. } => {
                if *count > 1 {
                    format!("下载 {count} 项到本地")
                } else {
                    format!("下载 {name}")
                }
            }
        }
    }

    fn upload(&self) -> bool {
        matches!(self, SftpDragPayload::Local { .. })
    }
}

struct SftpDragPreview {
    label: String,
    upload: bool,
}

impl Render for SftpDragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let icon_name = if self.upload {
            IconName::Upload
        } else {
            IconName::Download
        };
        div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(theme.primary)
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.primary_foreground)
            .shadow(soft_shadow(theme.is_dark()))
            .child(icon(icon_name, 13., theme.primary_foreground))
            .child(self.label.clone())
    }
}

/// 双栏 SFTP 页面实体。
pub struct SftpView {
    pub id: String,
    pub host_id: Option<String>,
    pub title: String,
    pub address: String,
    pub port: u16,
    pub username: String,
    /// 当前为演示会话（内存远端文件系统 + 模拟传输）。
    pub demo: bool,
    local: PaneState,
    remote: PaneState,
    mock_fs: MockFs,
    /// 同步浏览：切换一侧目录时另一侧跟随相同相对路径。
    sync_browse: bool,
    /// 传输备份：覆盖目标前先备份已存在的目标文件并记录同步历史。
    backup_enabled: bool,
    /// 传输后校验：每个文件完成后自动比对两端 SHA-256（默认开启）。
    verify_enabled: bool,
    /// 本视图工作器在全局传输中心中的会话编号（演示/未连接为 0）。
    worker_session_id: u64,
    /// 最近一次交互的面板（Ctrl+A 全选等快捷键的作用对象）。
    active_side: PaneSide,
    transfers: Vec<TransferItem>,
    /// 校验结果可能比快照先到达（小文件）：条目未生成时先存这里，建条目时取走。
    pending_verify: HashMap<(TransferId, u64), VerifyState>,
    next_transfer_id: u64,
    dialog: Option<SftpDialog>,
    context_menu: Option<SftpContextMenu>,
    checksum_request_seq: u64,
    root_bounds: Rc<Cell<Bounds<Pixels>>>,
    focus_handle: FocusHandle,

    // 真实 SFTP 后端状态
    worker_tx: Option<UnboundedSender<SftpWorkerCommand>>,
    real_connecting: bool,
    real_connected: bool,
    /// 最近一次 keepalive RTT 探测（状态栏「延迟」显示；演示/未连接为 None）。
    pub latency_ms: Option<u32>,
    /// 收到新的远端路径后，在下一次渲染时同步到路径输入框。
    pending_cwd_sync: bool,
    last_done_count: usize,
    /// 工作器事件发送端（供外部编辑监听线程投递修改事件）。
    event_tx: Option<UnboundedSender<SftpWorkerEvent>>,
    /// 等待远端读取完成的独立编辑器窗口（request_id -> 实体）。
    editor_loads: HashMap<u64, Entity<EditorWindowView>>,
    /// 等待远端保存完成的独立编辑器窗口（request_id -> 实体）。
    editor_saves: HashMap<u64, Entity<EditorWindowView>>,
    /// 等待读取以便用外部编辑器打开的远端文件。
    external_pending: HashMap<u64, ExternalOpen>,
    /// 外部编辑修改正在写回的请求号（完成后仅提示，不转发窗口）。
    external_saves: HashSet<u64>,
    /// 独立编辑器窗口句柄（entity_id -> handle）。
    editor_handles: HashMap<EntityId, AnyWindowHandle>,
    /// 独立编辑器窗口事件订阅（保活）。
    editor_subs: Vec<Subscription>,
    /// 等待远端读取完成的预览窗口（request_id -> 实体）。
    preview_loads: HashMap<u64, Entity<PreviewWindowView>>,
    /// 预览窗口句柄（entity_id -> handle）。
    preview_handles: HashMap<EntityId, AnyWindowHandle>,
    /// 预览窗口事件订阅（保活）。
    preview_subs: Vec<Subscription>,
    /// 目录书签全量列表（由 App 持有并广播；本视图按侧/主机过滤显示）。
    bookmarks: Vec<DirectoryBookmark>,
    /// 当前展开书签面板的面板侧（头部「书签」按钮切换）。
    bookmark_panel: Option<PaneSide>,
    /// 连接建立后待跳转的远程书签路径（命令面板冷启动跳转时排队）。
    pending_remote_jump: Option<String>,
    /// 进行中的打包上传任务（job_id -> 展示状态；面板横幅展示其中一个）。
    pack_jobs: HashMap<u64, PackJobUi>,
}

impl EventEmitter<SftpViewEvent> for SftpView {}

pub fn system_time_to_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    system_time_to_ms(SystemTime::now())
}

fn read_local_dir(path: &Path, show_hidden: bool) -> Result<Vec<FileRow>, String> {
    let read = std::fs::read_dir(path).map_err(|e| format!("无法读取目录：{e}"))?;
    let mut rows = Vec::new();
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let symlink_meta = entry.metadata().ok();
        let path = entry.path();
        let link_meta = std::fs::symlink_metadata(&path).ok();
        let is_symlink = link_meta
            .as_ref()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        let meta = symlink_meta.or(link_meta);
        // 隐藏条目：点开头文件名；Windows 另含隐藏属性（FILE_ATTRIBUTE_HIDDEN）。
        #[cfg(windows)]
        let attr_hidden = {
            use std::os::windows::fs::MetadataExt;
            meta.as_ref()
                .is_some_and(|m| m.file_attributes() & 0x2 != 0)
        };
        #[cfg(not(windows))]
        let attr_hidden = false;
        if !show_hidden && (name.starts_with('.') || attr_hidden) {
            continue;
        }
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .map(system_time_to_ms);
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            meta.as_ref().map(|m| m.permissions().mode())
        };
        #[cfg(not(unix))]
        let mode: Option<u32> = None;
        rows.push(FileRow {
            name,
            is_dir,
            is_symlink,
            size,
            modified,
            type_label: mode_label(is_dir, is_symlink, mode),
        });
    }
    rows.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(rows)
}

fn checksum_local_file(path: &Path, algorithm: ChecksumAlgorithm) -> Result<(String, u64), String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("无法打开文件 {}：{e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("无法读取文件信息 {}：{e}", path.display()))?;
    if !meta.is_file() {
        return Err("不是普通文件。".into());
    }
    let mut hasher = ChecksumHasher::new(algorithm);
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件失败 {}：{e}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        total += read as u64;
    }
    Ok((hasher.finalize_hex(), total))
}

fn checksum_local_files(
    files: Vec<LocalChecksumInput>,
    algorithm: ChecksumAlgorithm,
) -> Vec<ChecksumFileResult> {
    files
        .into_iter()
        .map(|LocalChecksumInput { name, path, folder }| {
            match checksum_local_file(&path, algorithm) {
                Ok((digest, size)) => ChecksumFileResult {
                    name,
                    path: path.to_string_lossy().into_owned(),
                    size: Some(size),
                    digest: Some(digest),
                    error: None,
                    folder,
                    folder_summary: false,
                },
                Err(err) => ChecksumFileResult {
                    name,
                    path: path.to_string_lossy().into_owned(),
                    size: None,
                    digest: None,
                    error: Some(err),
                    folder,
                    folder_summary: false,
                },
            }
        })
        .collect()
}

fn collect_local_folder_inputs(
    root: &Path,
    folder_name: &str,
    out: &mut Vec<LocalChecksumInput>,
) -> Result<(), String> {
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel_prefix)) = stack.pop() {
        let read = std::fs::read_dir(&dir)
            .map_err(|e| format!("无法读取本地目录 {}：{e}", dir.display()))?;
        let mut entries: Vec<_> = read.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel_prefix.is_empty() {
                name
            } else {
                format!("{rel_prefix}/{name}")
            };
            if ft.is_dir() {
                subdirs.push((path, rel));
            } else if ft.is_file() {
                if out.len() >= 50_000 {
                    return Err("文件数量超过 50000，已停止收集。".into());
                }
                out.push(LocalChecksumInput {
                    name: format!("{}/{}", folder_name.trim_end_matches('/'), rel),
                    path,
                    folder: Some(folder_name.to_string()),
                });
            }
        }
        subdirs.reverse();
        stack.extend(subdirs);
    }
    Ok(())
}

/// 对选中的目录生成汇总校验值：按名称排序后，对每个文件的
/// `摘要 + 相对路径` 行再次计算同算法摘要。
fn finalize_checksum_results(
    algorithm: ChecksumAlgorithm,
    results: Vec<ChecksumFileResult>,
) -> Vec<ChecksumFileResult> {
    let mut folder_names: Vec<String> = Vec::new();
    for result in &results {
        if result.folder_summary || result.digest.is_none() {
            continue;
        }
        if let Some(folder) = &result.folder
            && !folder_names.iter().any(|name| name == folder)
        {
            folder_names.push(folder.clone());
        }
    }
    let mut summaries = Vec::new();
    for folder in folder_names {
        let mut entries: Vec<&ChecksumFileResult> = results
            .iter()
            .filter(|result| {
                !result.folder_summary
                    && result.folder.as_deref() == Some(folder.as_str())
                    && result.digest.is_some()
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let prefix = format!("{}/", folder.trim_end_matches('/'));
        let mut hasher = ChecksumHasher::new(algorithm);
        let mut had_size = false;
        let mut total_size = 0u64;
        for entry in &entries {
            let rel = entry.name.strip_prefix(&prefix).unwrap_or(&entry.name);
            let line = format!("{}  {}\n", entry.digest.as_deref().unwrap_or(""), rel);
            hasher.update(line.as_bytes());
            if let Some(size) = entry.size {
                had_size = true;
                total_size = total_size.saturating_add(size);
            }
        }
        summaries.push(ChecksumFileResult {
            name: format!("{} · 目录汇总", folder.trim_end_matches('/')),
            path: format!("{}/", folder.trim_end_matches('/')),
            size: if had_size { Some(total_size) } else { None },
            digest: Some(hasher.finalize_hex()),
            error: None,
            folder: Some(folder),
            folder_summary: true,
        });
    }
    let mut rows: Vec<ChecksumFileResult> = results
        .into_iter()
        .filter(|result| !result.folder_summary)
        .collect();
    rows.sort_by(|a, b| a.folder.cmp(&b.folder).then_with(|| a.name.cmp(&b.name)));
    summaries.sort_by(|a, b| a.name.cmp(&b.name));
    summaries.extend(rows);
    summaries
}

fn context_selected_row(this: &SftpView, side: PaneSide) -> Option<FileRow> {
    match side {
        PaneSide::Local => this.local.single_selection().map(|(_, r)| r.clone()),
        PaneSide::Remote => this.remote.single_selection().map(|(_, r)| r.clone()),
    }
}

fn sftp_context_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon_name: IconName,
    danger: bool,
    shortcut: Option<&'static str>,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let fg = if danger {
        theme.danger
    } else {
        theme.foreground
    };
    let hover_bg = if danger {
        theme.danger.opacity(0.1)
    } else {
        theme.accent
    };
    div()
        .id(id)
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(32.))
        .px(px(9.))
        .rounded(px(7.))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .child(icon(icon_name, 14., fg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .child(label.into()),
        )
        .when_some(shortcut, |s, hint| {
            s.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme.muted_foreground)
                    .child(hint),
            )
        })
}

impl SftpView {
    pub fn new(info: SftpSessionInfo, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let local_start = std::env::current_dir()
            .ok()
            .filter(|p| p.is_dir())
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let local_cwd = local_start.to_string_lossy().to_string();
        let username = if info.username.trim().is_empty() {
            "user".into()
        } else {
            info.username.clone()
        };
        let now = now_ms();
        let mock_fs = MockFs::demo(&username, now);
        let remote_cwd = mock_fs.home();

        let local_path_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(S::PATH_PLACEHOLDER);
            state = state.default_value(local_cwd.clone());
            state.submit_on_enter(true)
        });
        let remote_path_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(S::PATH_PLACEHOLDER);
            state = state.default_value(remote_cwd.clone());
            state.submit_on_enter(true)
        });

        let (local_entries, local_error) = match read_local_dir(Path::new(&local_cwd), false) {
            Ok(rows) => (rows, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let (remote_entries, remote_error) = match mock_fs.list(&remote_cwd, false) {
            Ok(rows) => (rows, None),
            Err(e) => (Vec::new(), Some(e)),
        };

        Self {
            id: crate::runtime::next_id("sftp"),
            host_id: info.host_id,
            title: info.title,
            address: info.address,
            port: info.port,
            username: info.username,
            demo: info.demo,
            local: PaneState {
                cwd: local_cwd,
                entries: local_entries,
                selected: BTreeSet::new(),
                anchor: None,
                error: local_error,
                path_input: local_path_input,
                sort: PaneSort::default(),
                show_hidden: false,
                scroll_handle: ScrollHandle::new(),
            },
            remote: PaneState {
                cwd: remote_cwd,
                entries: remote_entries,
                selected: BTreeSet::new(),
                anchor: None,
                error: remote_error,
                path_input: remote_path_input,
                sort: PaneSort::default(),
                show_hidden: false,
                scroll_handle: ScrollHandle::new(),
            },
            mock_fs,
            sync_browse: false,
            backup_enabled: true,
            verify_enabled: true,
            worker_session_id: 0,
            active_side: PaneSide::Local,
            transfers: Vec::new(),
            pending_verify: HashMap::new(),
            next_transfer_id: 1,
            dialog: None,
            context_menu: None,
            checksum_request_seq: 0,
            root_bounds: Rc::new(Cell::new(Bounds::default())),
            focus_handle: cx.focus_handle(),
            worker_tx: None,
            real_connecting: false,
            real_connected: false,
            latency_ms: None,
            pending_cwd_sync: false,
            last_done_count: 0,
            event_tx: None,
            editor_loads: HashMap::new(),
            editor_saves: HashMap::new(),
            external_pending: HashMap::new(),
            external_saves: HashSet::new(),
            editor_handles: HashMap::new(),
            editor_subs: Vec::new(),
            preview_loads: HashMap::new(),
            preview_handles: HashMap::new(),
            preview_subs: Vec::new(),
            bookmarks: Vec::new(),
            bookmark_panel: None,
            pending_remote_jump: None,
            pack_jobs: HashMap::new(),
        }
    }

    /// 创建连接真实 SSH/SFTP 的视图：后台工作器负责 SSH 连接、SFTP 会话与传输队列。
    pub fn new_real(
        info: SftpSessionInfo,
        prepared: PreparedConnection,
        app_event_tx: UnboundedSender<UiEvent>,
        sync_meta: SyncSessionMeta,
        parallel_files: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(info, window, cx);
        view.demo = false;
        view.remote.entries.clear();
        view.remote.cwd = "/".into();
        view.remote.clear_selection();
        view.remote.error = None;
        view.real_connecting = true;
        view.real_connected = false;
        view.pending_cwd_sync = true;
        view.worker_session_id = next_sftp_session_id();
        let journal_dir = sync_meta.data_dir.join("sftp-journal");

        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<SftpWorkerCommand>();
        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<SftpWorkerEvent>();
        view.worker_tx = Some(cmd_tx.clone());
        view.event_tx = Some(ev_tx.clone());
        let session_label = view.tab_title();
        if let Some(handle) = crate::runtime::handle() {
            handle.spawn(crate::sftp_backend::run_sftp_worker(
                prepared,
                app_event_tx,
                ev_tx,
                cmd_rx,
                journal_dir,
                parallel_files,
                sync_meta,
                view.worker_session_id,
                session_label,
            ));
        } else {
            view.real_connecting = false;
            view.remote.error = Some("后台运行时未初始化，无法连接 SFTP。".into());
        }

        cx.spawn(async move |this, cx| {
            while let Some(event) = ev_rx.recv().await {
                let alive = this
                    .update(cx, |view, cx| view.handle_worker_event(event, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        view
    }

    /// 会话恢复：无凭据可用的占位标签（快速连接的 SFTP 标签恢复时使用）。
    /// 显示离开前的目录，并通过「重新连接」事件让父级弹密码询问重建连接。
    pub(crate) fn new_restored_unconnected(
        info: SftpSessionInfo,
        pane: &SftpPaneSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(info, window, cx);
        view.demo = false;
        view.remote.entries.clear();
        view.remote.cwd = pane.remote_cwd.clone();
        view.remote.sort = pane.remote_sort;
        view.local.sort = pane.local_sort;
        view.local.show_hidden = pane.local_hidden_visible();
        view.remote.show_hidden = pane.remote_hidden_visible();
        view.sync_browse = pane.sync_browse;
        view.backup_enabled = pane.backup_enabled;
        view.verify_enabled = pane.verify_enabled;
        view.remote.error =
            Some("会话已恢复：此标签为快速连接，凭据未保存。点击「重新连接」输入密码继续。".into());
        view.pending_cwd_sync = true;
        view
    }

    // ------------------------------------------------------------ 目录书签

    /// App 广播最新书签列表（加入/移除/启动加载/新标签挂载时调用）。
    pub(crate) fn set_bookmarks(
        &mut self,
        bookmarks: Vec<DirectoryBookmark>,
        cx: &mut Context<Self>,
    ) {
        self.bookmarks = bookmarks;
        cx.notify();
    }

    pub(crate) fn local_cwd(&self) -> &str {
        &self.local.cwd
    }

    pub(crate) fn remote_cwd(&self) -> &str {
        &self.remote.cwd
    }

    /// 当前侧目录若已加入书签，返回该书签。
    pub(crate) fn current_bookmark(&self, side: BookmarkSide) -> Option<DirectoryBookmark> {
        let cwd = match side {
            BookmarkSide::Local => self.local.cwd.as_str(),
            BookmarkSide::Remote => self.remote.cwd.as_str(),
        };
        self.bookmarks
            .iter()
            .find(|b| b.is_current_for(side, cwd, self.host_id.as_deref(), &self.title))
            .cloned()
    }

    pub(crate) fn current_bookmark_id(&self, side: BookmarkSide) -> Option<String> {
        self.current_bookmark(side).map(|b| b.id)
    }

    /// 构造书签（远程归属当前会话主机；本地无归属）。
    fn make_bookmark(&self, side: BookmarkSide, path: String, name: String) -> DirectoryBookmark {
        match side {
            BookmarkSide::Local => DirectoryBookmark::new(name, side, path, None, String::new()),
            BookmarkSide::Remote => {
                DirectoryBookmark::new(name, side, path, self.host_id.clone(), self.title.clone())
            }
        }
    }

    /// 打开「输入书签名」对话框（默认名取路径尾段）。
    fn open_bookmark_name_dialog(
        &mut self,
        side: PaneSide,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_name = default_bookmark_name(&path, bookmark_side_of(side));
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(S::BOOKMARK_NAME_PLACEHOLDER)
                .default_value(default_name)
        });
        self.focus_input(&input, window, cx);
        self.bookmark_panel = None;
        self.dialog = Some(SftpDialog::BookmarkName {
            side,
            path,
            input,
            error: None,
        });
        cx.notify();
    }

    /// 为当前侧目录打开加书签对话框（当前目录已有书签时仅提示）。
    pub(crate) fn open_bookmark_dialog_current(
        &mut self,
        side: BookmarkSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.current_bookmark(side) {
            self.emit_toast(
                ToastKind::Info,
                S::BOOKMARKS,
                format!("当前目录已有书签「{}」。", existing.name),
                cx,
            );
            return;
        }
        let cwd = match side {
            BookmarkSide::Local => self.local.cwd.clone(),
            BookmarkSide::Remote => self.remote.cwd.clone(),
        };
        self.open_bookmark_name_dialog(pane_side_of(side), cwd, window, cx);
    }

    /// 移除当前侧目录的书签。
    pub(crate) fn remove_bookmark_current(&mut self, side: BookmarkSide, cx: &mut Context<Self>) {
        if let Some(bookmark) = self.current_bookmark(side) {
            cx.emit(SftpViewEvent::BookmarkRemoveRequested {
                id: bookmark.id.clone(),
            });
            self.emit_toast(
                ToastKind::Success,
                S::BOOKMARKS,
                format!("已移除书签「{}」。", bookmark.name),
                cx,
            );
        }
    }

    /// 跳转到书签目录；远程会话未连接时排队，连接成功后自动跳转。
    /// 返回该书签是否适用于本视图（远程主机不匹配时为 false）。
    pub(crate) fn jump_to_bookmark(
        &mut self,
        bookmark: &DirectoryBookmark,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match bookmark.side {
            BookmarkSide::Local => {
                self.bookmark_panel = None;
                self.set_cwd(PaneSide::Local, bookmark.path.clone(), window, cx);
                true
            }
            BookmarkSide::Remote => {
                if !bookmark.host_matches(self.host_id.as_deref(), &self.title) {
                    return false;
                }
                self.bookmark_panel = None;
                if self.demo || self.real_connected {
                    self.set_cwd(PaneSide::Remote, bookmark.path.clone(), window, cx);
                } else {
                    self.pending_remote_jump = Some(bookmark.path.clone());
                    cx.notify();
                }
                true
            }
        }
    }

    /// 当前面板状态快照（供会话恢复保存）。
    pub(crate) fn session_snapshot(&self) -> SftpPaneSession {
        SftpPaneSession {
            local_cwd: self.local.cwd.clone(),
            remote_cwd: self.remote.cwd.clone(),
            local_sort: self.local.sort,
            remote_sort: self.remote.sort,
            show_hidden: self.local.show_hidden,
            local_show_hidden: Some(self.local.show_hidden),
            remote_show_hidden: Some(self.remote.show_hidden),
            sync_browse: self.sync_browse,
            backup_enabled: self.backup_enabled,
            verify_enabled: self.verify_enabled,
        }
    }

    /// 应用恢复快照：落回离开前的本地/远端目录与排序。
    /// 远端目录直接写字段（连接中时 Connected 处理会列该目录；已连接则立即请求）。
    pub(crate) fn apply_restored_state(
        &mut self,
        pane: &SftpPaneSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.local.show_hidden = pane.local_hidden_visible();
        self.remote.show_hidden = pane.remote_hidden_visible();
        self.sync_browse = pane.sync_browse;
        self.backup_enabled = pane.backup_enabled;
        self.verify_enabled = pane.verify_enabled;
        self.local.sort = pane.local_sort;
        self.remote.sort = pane.remote_sort;
        if !pane.local_cwd.is_empty() && pane.local_cwd != self.local.cwd {
            self.set_cwd_raw(PaneSide::Local, pane.local_cwd.clone(), window, cx);
        } else {
            self.reload_side(PaneSide::Local);
        }
        if !pane.remote_cwd.is_empty() {
            self.remote.cwd = pane.remote_cwd.clone();
            self.pending_cwd_sync = true;
            if self.real_connected && !self.demo {
                let path = self.remote.cwd.clone();
                self.send_worker(SftpWorkerCommand::ListDir { path });
            }
        }
        cx.notify();
    }

    fn send_worker(&self, command: SftpWorkerCommand) {
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(command);
        }
    }

    /// 重新连接（已连接时也可用）：工作器会强制断开旧会话并重新建立。
    fn retry_sftp(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            return;
        }
        // 会话恢复出的快速连接占位标签没有工作器/凭据，需父级弹密码询问重建。
        if self.worker_tx.is_none() {
            cx.emit(SftpViewEvent::ReconnectRequested);
            return;
        }
        if self.real_connecting {
            return;
        }
        self.real_connecting = true;
        self.real_connected = false;
        self.latency_ms = None;
        self.remote.error = None;
        self.remote.entries.clear();
        self.remote.clear_selection();
        self.remote.reset_scroll();
        self.send_worker(SftpWorkerCommand::Retry);
        cx.notify();
    }

    fn toggle_sort(&mut self, side: PaneSide, column: SortColumn, cx: &mut Context<Self>) {
        let pane = match side {
            PaneSide::Local => &mut self.local,
            PaneSide::Remote => &mut self.remote,
        };
        let next = resolve_sort_click(pane.sort, column);
        pane.apply_sort(next);
        pane.reset_scroll();
        self.active_side = side;
        cx.emit(SftpViewEvent::SessionStateChanged);
        cx.notify();
    }

    fn handle_worker_event(&mut self, event: SftpWorkerEvent, cx: &mut Context<Self>) {
        match event {
            SftpWorkerEvent::Connected { home } => {
                self.real_connecting = false;
                self.real_connected = true;
                self.latency_ms = None;
                self.remote.error = None;
                // 首次连接回到主目录；断线重连则尽量保持离开前的目录。
                if self.remote.cwd.is_empty() || self.remote.cwd == "/" {
                    self.remote.cwd = home;
                    self.pending_cwd_sync = true;
                }
                // 命令面板冷启动跳转的远程书签在连接就绪后落地。
                if let Some(path) = self.pending_remote_jump.take()
                    && path != self.remote.cwd
                {
                    self.remote.cwd = path;
                    self.pending_cwd_sync = true;
                }
                self.remote.clear_selection();
                self.remote.entries.clear();
                self.remote.reset_scroll();
                let path = self.remote.cwd.clone();
                self.send_worker(SftpWorkerCommand::ListDir { path });
            }
            SftpWorkerEvent::ConnectFailed { message } => {
                self.real_connecting = false;
                self.real_connected = false;
                self.latency_ms = None;
                self.remote.entries.clear();
                self.remote.clear_selection();
                self.remote.error = Some(message);
            }
            SftpWorkerEvent::Disconnected { message } => {
                self.real_connecting = false;
                self.real_connected = false;
                self.latency_ms = None;
                self.remote.entries.clear();
                self.remote.clear_selection();
                self.remote.error = Some(message.clone());
                for item in self.transfers.iter_mut() {
                    if matches!(item.status, TransferStatus::Running) {
                        item.status = TransferStatus::Failed("连接已断开".into());
                        item.speed_bps = 0.0;
                        item.eta_secs = None;
                    }
                }
                self.emit_toast(ToastKind::Warning, "SFTP 连接已断开", message, cx);
            }
            SftpWorkerEvent::Listing {
                path,
                entries,
                error,
            } => {
                if self.real_connected && path == self.remote.cwd {
                    match error {
                        Some(err) => {
                            self.remote.entries.clear();
                            self.remote.clear_selection();
                            self.remote.error = Some(err);
                        }
                        None => {
                            let mut rows: Vec<FileRow> =
                                entries.into_iter().map(remote_row_to_file_row).collect();
                            sort_file_rows(&mut rows, self.remote.sort);
                            self.remote.entries = rows;
                            self.remote.clear_selection();
                            self.remote.error = None;
                        }
                    }
                }
            }
            SftpWorkerEvent::OperationDone {
                refresh_path,
                toast,
            } => {
                if let Some((kind, title, message)) = toast {
                    self.emit_toast(kind, title, message, cx);
                }
                match refresh_path {
                    None => {
                        if self.real_connected {
                            let path = self.remote.cwd.clone();
                            self.send_worker(SftpWorkerCommand::ListDir { path });
                        }
                    }
                    Some(path) if !path.is_empty() => {
                        self.send_worker(SftpWorkerCommand::ListDir { path });
                    }
                    _ => {}
                }
            }
            SftpWorkerEvent::Transfers { snapshot } => {
                self.apply_transfer_snapshot(snapshot, cx);
            }
            SftpWorkerEvent::TransferVerified {
                batch,
                file_key,
                state,
            } => {
                let mut notice: Option<(ToastKind, String, String)> = None;
                let mut matched = false;
                for item in self.transfers.iter_mut() {
                    if item.batch == Some(batch) && item.file_key == Some(file_key) {
                        matched = true;
                        item.verify = state.clone();
                        notice = match &state {
                            VerifyState::Mismatch { local, remote } => Some((
                                ToastKind::Error,
                                format!("传输校验不一致 · {}", item.name),
                                format!(
                                    "本地摘要 {local} ≠ 远端摘要 {remote}。文件可能损坏或已被改动，请重新传输。"
                                ),
                            )),
                            VerifyState::Unavailable(reason) => Some((
                                ToastKind::Warning,
                                format!("无法自动校验 · {}", item.name),
                                reason.clone(),
                            )),
                            _ => None,
                        };
                    }
                }
                if !matched {
                    // 快照还没生成该条目（校验可能抢在 120ms 节拍前完成），
                    // 先存待定表，apply_transfer_snapshot 建条目时取走。
                    self.pending_verify.insert((batch, file_key), state);
                }
                if let Some((kind, title, message)) = notice {
                    self.emit_toast(kind, title, message, cx);
                }
            }
            SftpWorkerEvent::SyncRecordsChanged => {
                cx.emit(SftpViewEvent::SyncRecordsChanged);
            }
            SftpWorkerEvent::Latency { latency_ms } => {
                self.latency_ms = latency_ms;
            }
            SftpWorkerEvent::RecordRestoreFinished {
                record_id: _,
                file_index: _,
                result,
            } => {
                match &result {
                    Ok(()) => self.emit_toast(
                        ToastKind::Success,
                        "数据恢复完成",
                        "已把备份文件写回远端原始位置。",
                        cx,
                    ),
                    Err(err) => self.emit_toast(ToastKind::Error, "数据恢复失败", err.clone(), cx),
                }
                cx.emit(SftpViewEvent::RemoteRestoreFinished { result });
            }
            SftpWorkerEvent::ChecksumFinished {
                request_id,
                algorithm: _,
                method,
                results,
            } => {
                self.finish_checksum(request_id, results, Some(method), cx);
            }
            SftpWorkerEvent::TextLoaded {
                request_id,
                path: _,
                result,
            } => {
                if let Some(entity) = self.editor_loads.remove(&request_id) {
                    let _ = entity.update(cx, |view, cx| match result {
                        Ok(content) => view.on_remote_loaded(content, cx),
                        Err(err) => view.on_remote_load_error(err, cx),
                    });
                } else if let Some(ext) = self.external_pending.remove(&request_id) {
                    self.handle_external_loaded(ext, result, cx);
                }
            }
            SftpWorkerEvent::PreviewLoaded {
                request_id,
                path: _,
                result,
            } => {
                if let Some(entity) = self.preview_loads.remove(&request_id) {
                    let _ = entity.update(cx, |view, cx| match result {
                        Ok(content) => view.on_remote_loaded(content, cx),
                        Err(err) => view.on_remote_load_error(err, cx),
                    });
                }
            }
            SftpWorkerEvent::TextSaved {
                request_id,
                path,
                result,
            } => {
                if let Some(entity) = self.editor_saves.remove(&request_id) {
                    let _ = entity.update(cx, |view, cx| view.on_remote_saved(result, cx));
                } else if self.external_saves.remove(&request_id) {
                    match result {
                        Ok(()) => {
                            self.emit_toast(
                                ToastKind::Success,
                                "外部编辑已同步",
                                format!("已写回远端 {path}。"),
                                cx,
                            );
                            self.reload_side(PaneSide::Remote);
                        }
                        Err(err) => {
                            self.emit_toast(ToastKind::Error, "同步失败", err, cx);
                        }
                    }
                }
            }
            SftpWorkerEvent::PackProgress {
                job_id,
                message,
                percent,
            } => {
                if let Some(job) = self.pack_jobs.get_mut(&job_id) {
                    job.message = message;
                    job.percent = percent;
                }
            }
            SftpWorkerEvent::PackFinished { job_id, result } => {
                self.pack_jobs.remove(&job_id);
                match result {
                    Ok(message) => {
                        self.emit_toast(ToastKind::Success, "打包上传完成", message, cx);
                        if self.real_connected {
                            let path = self.remote.cwd.clone();
                            self.send_worker(SftpWorkerCommand::ListDir { path });
                        }
                    }
                    Err(err) => {
                        self.emit_toast(ToastKind::Error, "打包上传失败", err, cx);
                    }
                }
            }
            SftpWorkerEvent::ExternalFileEdited {
                remote_path,
                content,
            } => {
                if self.demo || !self.real_connected {
                    self.emit_toast(
                        ToastKind::Warning,
                        "SFTP 未连接",
                        "外部编辑的修改无法写回，请重新连接后重试。",
                        cx,
                    );
                } else {
                    let request_id = next_editor_request_id();
                    self.external_saves.insert(request_id);
                    self.send_worker(SftpWorkerCommand::WriteTextFile {
                        request_id,
                        path: remote_path.clone(),
                        content,
                        backup: self.backup_enabled,
                        local_dir: PathBuf::from(&self.local.cwd),
                    });
                    self.emit_toast(
                        ToastKind::Info,
                        "检测到外部编辑",
                        format!("正在把修改写回远端 {remote_path}。"),
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    fn apply_transfer_snapshot(&mut self, snapshot: Vec<TransferView>, cx: &mut Context<Self>) {
        let mut new_items: Vec<TransferItem> = Vec::new();
        let mut next_id = self.next_transfer_id;
        let mut completion_toasts: Vec<(bool, String, String)> = Vec::new();
        let mut any_upload_done = false;
        let mut any_download_done = false;
        for view in snapshot {
            let direction = match view.direction {
                lilac_sftp::TransferDirection::Upload => TransferDir::Upload,
                lilac_sftp::TransferDirection::Download => TransferDir::Download,
            };
            let dir_label = match direction {
                TransferDir::Upload => "上传",
                TransferDir::Download => "下载",
            };
            for file in view.files {
                let existing = self
                    .transfers
                    .iter()
                    .find(|t| t.batch == Some(view.id) && t.file_key == Some(file.file_id.0));
                let id = existing.map(|t| t.id).unwrap_or_else(|| {
                    let id = next_id;
                    next_id += 1;
                    id
                });
                let was_finished = existing
                    .map(|t| !matches!(t.status, TransferStatus::Running))
                    .unwrap_or(false);
                let prev_verify = existing.map(|t| t.verify.clone());
                let arrived_verify = self.pending_verify.remove(&(view.id, file.file_id.0));
                let status = match file.state {
                    FileState::Pending | FileState::Running => TransferStatus::Running,
                    FileState::Completed => TransferStatus::Done,
                    FileState::Failed => TransferStatus::Failed(
                        file.error.clone().unwrap_or_else(|| "传输失败".into()),
                    ),
                    FileState::Skipped => TransferStatus::Skipped,
                    FileState::Cancelled => TransferStatus::Canceled,
                };
                if !was_finished {
                    match &status {
                        TransferStatus::Done => {
                            match direction {
                                TransferDir::Upload => any_upload_done = true,
                                TransferDir::Download => any_download_done = true,
                            }
                            completion_toasts.push((
                                true,
                                format!("{dir_label} · {}", file.name),
                                format!("已完成（{}）", format_size(file.total)),
                            ));
                        }
                        TransferStatus::Failed(err) => completion_toasts.push((
                            false,
                            format!("{dir_label} · {}", file.name),
                            format!("失败：{err}"),
                        )),
                        _ => {}
                    }
                }
                // 快照每 120ms 重建列表：校验状态须按 (batch, file) 沿用上一份，
                // 新出现的已完成文件若启用校验则先进 Checking（后端随后回报终态）。
                let verify = match arrived_verify {
                    Some(state) => state,
                    None => match prev_verify {
                        Some(VerifyState::Pending)
                            if self.verify_enabled && matches!(status, TransferStatus::Done) =>
                        {
                            VerifyState::Checking
                        }
                        Some(prev) => prev,
                        None => {
                            if !self.verify_enabled {
                                VerifyState::Off
                            } else if matches!(status, TransferStatus::Done) {
                                VerifyState::Checking
                            } else {
                                VerifyState::Pending
                            }
                        }
                    },
                };
                new_items.push(TransferItem {
                    id,
                    direction,
                    name: file.name,
                    source_label: file.source,
                    dest_label: file.target,
                    total: file.total.max(1),
                    transferred: file.transferred,
                    speed_bps: file.speed_bps,
                    eta_secs: file.eta_secs,
                    status,
                    verify,
                    ticks: 0,
                    mock: false,
                    batch: Some(view.id),
                    file_key: Some(file.file_id.0),
                });
            }
        }
        self.next_transfer_id = next_id;
        self.transfers = new_items;
        let done_count = self
            .transfers
            .iter()
            .filter(|t| matches!(t.status, TransferStatus::Done))
            .count();
        if any_download_done || done_count > self.last_done_count {
            self.reload_side(PaneSide::Local);
            self.last_done_count = done_count;
        }
        if any_upload_done && self.real_connected {
            let path = self.remote.cwd.clone();
            self.send_worker(SftpWorkerCommand::ListDir { path });
        }
        for (ok, title, message) in completion_toasts {
            self.emit_toast(
                if ok {
                    ToastKind::Success
                } else {
                    ToastKind::Error
                },
                title,
                message,
                cx,
            );
        }
    }

    /// 全局传输中心用的工作器会话编号（真实会话非 0，演示/未连接为 0）。
    pub(crate) fn worker_session_id(&self) -> u64 {
        self.worker_session_id
    }

    /// 克隆工作器命令通道（供 App 全局传输中心下发取消/限速/暂停）。
    pub(crate) fn worker_tx_clone(&self) -> Option<UnboundedSender<SftpWorkerCommand>> {
        self.worker_tx.clone()
    }

    /// 标签关闭时调用：若有在途传输，从视图取走工作器通道交给 App 全局传输中心
    /// 保活（工作器与传输继续跑到完成）；无在途传输返回 `None`，视图销毁后
    /// 工作器通道自然关闭并清理会话。
    /// 注意：刚入队、首份快照未到（<120ms）的批次可能看不见，按无在途处理。
    pub(crate) fn detach_for_global_center(&mut self) -> Option<(u64, String)> {
        if self.demo || self.worker_tx.is_none() {
            return None;
        }
        let has_running = self
            .transfers
            .iter()
            .any(|t| matches!(t.status, TransferStatus::Running));
        if has_running {
            self.worker_tx.take();
            Some((self.worker_session_id, self.tab_title()))
        } else {
            None
        }
    }

    pub fn tab_title(&self) -> String {
        format!("SFTP · {}", self.title)
    }

    /// 该 SFTP 视图当前是否可承接指定同步记录的远端恢复。
    pub fn can_restore_remote(&self, record: &SyncRecord) -> bool {
        if self.demo || !self.real_connected || self.worker_tx.is_none() {
            return false;
        }
        let host_ok = match (&record.host_id, &self.host_id) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        host_ok
            && self.address == record.address
            && self.port == record.port
            && self.username == record.username
    }

    /// 向远端工作器提交备份恢复任务（把本地备份文件写回远端原始路径）。
    pub fn submit_remote_restore(
        &mut self,
        record_id: String,
        file_index: usize,
        local_path: PathBuf,
        remote_path: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.demo || !self.real_connected || self.worker_tx.is_none() {
            return false;
        }
        self.send_worker(SftpWorkerCommand::RestoreFile {
            record_id,
            file_index,
            local_path,
            remote_path,
        });
        cx.notify();
        true
    }

    fn emit_toast(
        &self,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(SftpViewEvent::Toast {
            kind,
            title: title.into(),
            message: message.into(),
        });
    }

    // ------------------------------------------------------------ 目录操作

    fn reload_side(&mut self, side: PaneSide) {
        match side {
            PaneSide::Local => {
                let path = PathBuf::from(&self.local.cwd);
                match read_local_dir(&path, self.local.show_hidden) {
                    Ok(mut rows) => {
                        sort_file_rows(&mut rows, self.local.sort);
                        self.local.entries = rows;
                        self.local.error = None;
                    }
                    Err(e) => {
                        self.local.entries.clear();
                        self.local.error = Some(e);
                    }
                }
                self.local.clear_selection();
            }
            PaneSide::Remote => {
                if self.demo {
                    match self.mock_fs.list(&self.remote.cwd, self.remote.show_hidden) {
                        Ok(mut rows) => {
                            sort_file_rows(&mut rows, self.remote.sort);
                            self.remote.entries = rows;
                            self.remote.error = None;
                        }
                        Err(e) => {
                            self.remote.entries.clear();
                            self.remote.error = Some(e);
                        }
                    }
                    self.remote.clear_selection();
                } else if self.real_connected {
                    let path = self.remote.cwd.clone();
                    self.send_worker(SftpWorkerCommand::ListDir { path });
                }
            }
        }
    }

    /// 直接切换目录（不触发同步浏览联动）。
    fn set_cwd_raw(
        &mut self,
        side: PaneSide,
        new_cwd: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match side {
            PaneSide::Local => {
                self.local.cwd = new_cwd.clone();
                let input = self.local.path_input.clone();
                input.update(cx, |state, cx| state.set_value(new_cwd, window, cx));
                self.reload_side(PaneSide::Local);
                self.local.reset_scroll();
            }
            PaneSide::Remote => {
                self.remote.cwd = new_cwd.clone();
                let input = self.remote.path_input.clone();
                input.update(cx, |state, cx| state.set_value(new_cwd, window, cx));
                self.reload_side(PaneSide::Remote);
                self.remote.reset_scroll();
            }
        }
        cx.emit(SftpViewEvent::SessionStateChanged);
        cx.notify();
    }

    /// 切换目录；开启同步浏览时让另一侧跟随相同相对路径。
    fn set_cwd(
        &mut self,
        side: PaneSide,
        new_cwd: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old_cwd = match side {
            PaneSide::Local => self.local.cwd.clone(),
            PaneSide::Remote => self.remote.cwd.clone(),
        };
        if old_cwd == new_cwd {
            return;
        }
        self.active_side = side;
        self.set_cwd_raw(side, new_cwd.clone(), window, cx);
        if self.sync_browse {
            self.sync_browse_follow(side, &old_cwd, &new_cwd, window, cx);
        }
    }

    fn sync_browse_follow(
        &mut self,
        from_side: PaneSide,
        old_cwd: &str,
        new_cwd: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel = relative_parts(from_side, old_cwd, new_cwd);
        if rel.is_empty() {
            return;
        }
        match from_side {
            PaneSide::Local => {
                if self.demo {
                    let mut target = self.remote.cwd.clone();
                    for part in &rel {
                        target = if part == ".." {
                            remote_parent(&target)
                        } else {
                            remote_join(&target, part)
                        };
                    }
                    let target = normalize_remote(&target);
                    if target == self.remote.cwd {
                        return;
                    }
                    let exists = self
                        .mock_fs
                        .nodes
                        .get(&target)
                        .map(|n| n.is_dir)
                        .unwrap_or(false);
                    if exists {
                        self.set_cwd_raw(PaneSide::Remote, target, window, cx);
                    }
                } else if self.real_connected {
                    let mut target = self.remote.cwd.clone();
                    for part in &rel {
                        target = if part == ".." {
                            remote_parent(&target)
                        } else {
                            remote_join(&target, part)
                        };
                    }
                    let target = normalize_remote(&target);
                    if target != self.remote.cwd {
                        self.set_cwd_raw(PaneSide::Remote, target, window, cx);
                    }
                }
            }
            PaneSide::Remote => {
                let mut target = PathBuf::from(&self.local.cwd);
                for part in &rel {
                    target.push(part);
                }
                if target.is_dir() {
                    let canonical = target
                        .canonicalize()
                        .unwrap_or(target)
                        .to_string_lossy()
                        .to_string();
                    if canonical != self.local.cwd {
                        self.set_cwd_raw(PaneSide::Local, canonical, window, cx);
                    }
                }
            }
        }
    }

    fn toggle_sync_browse(&mut self, cx: &mut Context<Self>) {
        self.sync_browse = !self.sync_browse;
        if self.sync_browse {
            self.emit_toast(
                ToastKind::Info,
                "同步浏览已开启",
                "在任一侧切换目录时，另一侧会跟随相同的相对路径。",
                cx,
            );
        } else {
            self.emit_toast(
                ToastKind::Info,
                "同步浏览已关闭",
                "两侧目录将独立切换。",
                cx,
            );
        }
        cx.emit(SftpViewEvent::SessionStateChanged);
        cx.notify();
    }

    fn toggle_backup(&mut self, cx: &mut Context<Self>) {
        self.backup_enabled = !self.backup_enabled;
        if self.backup_enabled {
            self.emit_toast(
                ToastKind::Info,
                "传输备份已开启",
                "传输前会把将被覆盖的目标文件备份到本地，可在顶部「同步记录」中恢复。",
                cx,
            );
        } else {
            self.emit_toast(
                ToastKind::Warning,
                "传输备份已关闭",
                "覆盖目标文件前不再备份，已有目标文件将被跳过或覆盖。",
                cx,
            );
        }
        cx.emit(SftpViewEvent::SessionStateChanged);
        cx.notify();
    }

    fn toggle_verify(&mut self, cx: &mut Context<Self>) {
        self.verify_enabled = !self.verify_enabled;
        if self.verify_enabled {
            self.emit_toast(
                ToastKind::Success,
                "传输后校验已开启",
                "每个文件传输完成后将自动比对两端 SHA-256；远端优先在服务器上直接计算摘要，不重复传输文件内容。",
                cx,
            );
        } else {
            self.emit_toast(
                ToastKind::Info,
                "传输后校验已关闭",
                "新发起的传输不再自动比对摘要；仍在进行的传输不受影响。",
                cx,
            );
        }
        cx.emit(SftpViewEvent::SessionStateChanged);
        cx.notify();
    }

    fn navigate_to_input(&mut self, side: PaneSide, window: &mut Window, cx: &mut Context<Self>) {
        let raw = match side {
            PaneSide::Local => self.local.path_input.read(cx).value().to_string(),
            PaneSide::Remote => self.remote.path_input.read(cx).value().to_string(),
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        match side {
            PaneSide::Local => {
                let expanded = crate::runtime::expand_tilde(trimmed);
                let candidate = if expanded.is_absolute() {
                    expanded
                } else {
                    Path::new(&self.local.cwd).join(expanded)
                };
                if candidate.is_dir() {
                    let canonical = candidate
                        .canonicalize()
                        .unwrap_or(candidate)
                        .to_string_lossy()
                        .to_string();
                    self.set_cwd(PaneSide::Local, canonical, window, cx);
                } else {
                    self.local.error = Some(format!("目录不存在：{}", candidate.display()));
                    let cwd = self.local.cwd.clone();
                    let input = self.local.path_input.clone();
                    input.update(cx, |state, cx| state.set_value(cwd, window, cx));
                    cx.notify();
                }
            }
            PaneSide::Remote => {
                let normalized = normalize_remote(trimmed);
                if self.demo {
                    let is_dir = self
                        .mock_fs
                        .nodes
                        .get(&normalized)
                        .map(|n| n.is_dir)
                        .unwrap_or(false);
                    if is_dir {
                        self.set_cwd(PaneSide::Remote, normalized, window, cx);
                    } else {
                        self.remote.error = Some(format!("目录不存在：{normalized}"));
                        let cwd = self.remote.cwd.clone();
                        let input = self.remote.path_input.clone();
                        input.update(cx, |state, cx| state.set_value(cwd, window, cx));
                        cx.notify();
                    }
                } else {
                    self.remote.error = None;
                    self.set_cwd(PaneSide::Remote, normalized, window, cx);
                }
            }
        }
    }

    fn go_up(&mut self, side: PaneSide, window: &mut Window, cx: &mut Context<Self>) {
        match side {
            PaneSide::Local => {
                let cwd = PathBuf::from(&self.local.cwd);
                if let Some(parent) = cwd.parent() {
                    let parent = parent.to_string_lossy().to_string();
                    self.set_cwd(PaneSide::Local, parent, window, cx);
                }
            }
            PaneSide::Remote => {
                let parent = remote_parent(&self.remote.cwd);
                if parent != self.remote.cwd {
                    self.set_cwd(PaneSide::Remote, parent, window, cx);
                }
            }
        }
    }

    fn refresh(&mut self, side: PaneSide, cx: &mut Context<Self>) {
        self.reload_side(side);
        match side {
            PaneSide::Local => self.local.error = None,
            PaneSide::Remote => self.remote.error = None,
        }
        cx.notify();
    }

    fn toggle_hidden(&mut self, side: PaneSide, cx: &mut Context<Self>) {
        {
            let pane = match side {
                PaneSide::Local => &mut self.local,
                PaneSide::Remote => &mut self.remote,
            };
            pane.show_hidden = !pane.show_hidden;
            // 隐藏/显示切换后旧选中索引可能指向不可见条目，直接清空本面板选择。
            pane.clear_selection();
        }
        match side {
            PaneSide::Local => self.reload_side(PaneSide::Local),
            PaneSide::Remote => {
                if self.demo {
                    self.reload_side(PaneSide::Remote);
                }
            }
        }
        cx.emit(SftpViewEvent::SessionStateChanged);
        cx.notify();
    }

    /// 当前可见行索引（真实远端列表可能包含被隐藏开关屏蔽的条目）。
    fn visible_indices(&self, side: PaneSide) -> Vec<usize> {
        let (entries, filter_hidden) = match side {
            PaneSide::Local => (&self.local.entries, false),
            PaneSide::Remote => (&self.remote.entries, !self.demo && !self.remote.show_hidden),
        };
        entries
            .iter()
            .enumerate()
            .filter(|(_, row)| !(filter_hidden && row.name.starts_with('.')))
            .map(|(i, _)| i)
            .collect()
    }

    /// Windows 资源管理器风格多选：单击单选，Ctrl/Cmd+单击切换，
    /// Shift+单击从锚点连选。
    fn select_row(
        &mut self,
        side: PaneSide,
        index: usize,
        ev: &ClickEvent,
        cx: &mut Context<Self>,
    ) {
        let mods = ev.modifiers();
        let toggle = mods.control || mods.platform;
        let range = mods.shift;
        let visible = self.visible_indices(side);
        self.active_side = side;
        let pane = match side {
            PaneSide::Local => &mut self.local,
            PaneSide::Remote => &mut self.remote,
        };
        if range {
            let anchor = pane.anchor.unwrap_or(index);
            let (start, end) = if anchor <= index {
                (anchor, index)
            } else {
                (index, anchor)
            };
            pane.selected.clear();
            for idx in start..=end {
                if visible.contains(&idx) {
                    pane.selected.insert(idx);
                }
            }
        } else if toggle {
            if !pane.selected.remove(&index) {
                pane.selected.insert(index);
            }
            pane.anchor = Some(index);
        } else {
            pane.selected.clear();
            pane.selected.insert(index);
            pane.anchor = Some(index);
        }
        cx.notify();
    }

    fn select_all(&mut self, side: PaneSide, cx: &mut Context<Self>) {
        let visible = self.visible_indices(side);
        self.active_side = side;
        let pane = match side {
            PaneSide::Local => &mut self.local,
            PaneSide::Remote => &mut self.remote,
        };
        pane.selected = visible.iter().copied().collect();
        pane.anchor = visible.first().copied();
        cx.notify();
    }

    fn activate_row(
        &mut self,
        side: PaneSide,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = match side {
            PaneSide::Local => self.local.entries.get(index).cloned(),
            PaneSide::Remote => self.remote.entries.get(index).cloned(),
        };
        let Some(row) = row else { return };
        if !row.is_dir {
            // 图片与 Markdown 走只读预览窗口；其余所有文件走内置编辑器：
            // 文本可编辑，二进制只读十六进制预览，过大文件只读预览开头部分。
            if preview_kind_for(&row.name).is_some() {
                self.open_preview_for_row(side, &row, window, cx);
            } else {
                self.open_editor_for_row(side, &row, window, cx);
            }
            return;
        }
        match side {
            PaneSide::Local => {
                let next = Path::new(&self.local.cwd).join(&row.name);
                let next = next
                    .canonicalize()
                    .unwrap_or(next)
                    .to_string_lossy()
                    .to_string();
                self.set_cwd(PaneSide::Local, next, window, cx);
            }
            PaneSide::Remote => {
                let next = remote_join(&self.remote.cwd, &row.name);
                self.set_cwd(PaneSide::Remote, next, window, cx);
            }
        }
    }

    // ------------------------------------------------------------ 内置文本编辑器

    // ------------------------------------------------------------ 内置文本编辑器（独立窗口）

    /// 把已创建的编辑器实体挂到独立 OS 窗口中，并订阅其事件。
    fn mount_editor_window(
        &mut self,
        view: Entity<EditorWindowView>,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        let sub = cx.subscribe(
            &view,
            |this, entity, event: &EditorWindowEvent, cx| match event {
                EditorWindowEvent::Saved => {
                    let local = entity.read(cx).is_local();
                    this.reload_side(if local {
                        PaneSide::Local
                    } else {
                        PaneSide::Remote
                    });
                }
                EditorWindowEvent::SaveRequested(request_id) => {
                    this.editor_saves.insert(*request_id, entity.clone());
                }
                EditorWindowEvent::Closed => {
                    this.on_editor_window_closed(entity.clone(), cx);
                }
            },
        );
        self.editor_subs.push(sub);

        let bounds = Bounds::centered(None, size(px(940.), px(640.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("{title} - Lilac 编辑器").into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(px(640.), px(420.))),
            app_id: Some("lilac-editor".into()),
            ..Default::default()
        };
        let entity_id = view.entity_id();
        let view_for_window = view.clone();
        let task = gpui_kit::open_window(options, cx, move |window, cx| {
            let _ = window;
            let _ = cx;
            view_for_window
        });
        cx.spawn(async move |this, cx| match task.await {
            Ok((handle, _)) => {
                let _ = this.update(cx, |view, _cx| {
                    view.editor_handles.insert(entity_id, handle);
                });
            }
            Err(err) => tracing::error!("打开编辑器窗口失败: {err:#}"),
        })
        .detach();
    }

    fn on_editor_window_closed(
        &mut self,
        entity: Entity<EditorWindowView>,
        cx: &mut Context<Self>,
    ) {
        let id = entity.entity_id();
        self.editor_loads.retain(|_, v| v.entity_id() != id);
        self.editor_saves.retain(|_, v| v.entity_id() != id);
        if let Some(handle) = self.editor_handles.remove(&id) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        self.reload_side(PaneSide::Local);
        self.reload_side(PaneSide::Remote);
        cx.notify();
    }

    fn open_editor_for_row(
        &mut self,
        side: PaneSide,
        row: &FileRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match side {
            PaneSide::Local => {
                let path = Path::new(&self.local.cwd).join(&row.name);
                let (bytes, truncated) = match read_local_prefix(&path, MAX_TEXT_FILE_BYTES) {
                    Ok(v) => v,
                    Err(e) => {
                        self.emit_toast(
                            ToastKind::Error,
                            "打开失败",
                            format!("读取本地文件失败：{e}"),
                            cx,
                        );
                        return;
                    }
                };
                let plan = classify_editor_bytes(&bytes, truncated);
                let view = cx.new(|cx| {
                    EditorWindowView::new_local(path, row.name.clone(), plan, window, cx)
                });
                self.mount_editor_window(view, &row.name, cx);
            }
            PaneSide::Remote => {
                if self.demo {
                    self.emit_toast(
                        ToastKind::Info,
                        "演示会话",
                        "演示远端没有真实文件内容，请连接真实主机后使用编辑器。",
                        cx,
                    );
                    return;
                }
                if !self.real_connected {
                    self.emit_toast(
                        ToastKind::Warning,
                        "SFTP 未连接",
                        "请先连接远端主机，再打开文件编辑。",
                        cx,
                    );
                    return;
                }
                let path = remote_join(&self.remote.cwd, &row.name);
                let request_id = next_editor_request_id();
                let view = cx.new(|cx| {
                    EditorWindowView::new_remote(
                        path.clone(),
                        row.name.clone(),
                        self.worker_tx.clone(),
                        self.backup_enabled,
                        PathBuf::from(&self.local.cwd),
                        window,
                        cx,
                    )
                });
                self.editor_loads.insert(request_id, view.clone());
                self.send_worker(SftpWorkerCommand::ReadTextFile { request_id, path });
                self.mount_editor_window(view, &row.name, cx);
            }
        }
    }

    // ------------------------------------------------------------ 图片/Markdown 预览（独立窗口）

    /// 把已创建的预览实体挂到独立 OS 窗口中，并订阅其关闭事件。
    fn mount_preview_window(
        &mut self,
        view: Entity<PreviewWindowView>,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        let sub = cx.subscribe(
            &view,
            |this, entity, event: &PreviewWindowEvent, cx| match event {
                PreviewWindowEvent::Closed => {
                    this.on_preview_window_closed(entity.clone(), cx);
                }
            },
        );
        self.preview_subs.push(sub);

        let bounds = Bounds::centered(None, size(px(940.), px(640.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("{title} - Lilac 预览").into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(px(640.), px(420.))),
            app_id: Some("lilac-preview".into()),
            ..Default::default()
        };
        let entity_id = view.entity_id();
        let view_for_window = view.clone();
        let task = gpui_kit::open_window(options, cx, move |window, cx| {
            let _ = window;
            let _ = cx;
            view_for_window
        });
        cx.spawn(async move |this, cx| match task.await {
            Ok((handle, _)) => {
                let _ = this.update(cx, |view, _cx| {
                    view.preview_handles.insert(entity_id, handle);
                });
            }
            Err(err) => tracing::error!("打开预览窗口失败: {err:#}"),
        })
        .detach();
    }

    fn on_preview_window_closed(
        &mut self,
        entity: Entity<PreviewWindowView>,
        cx: &mut Context<Self>,
    ) {
        let id = entity.entity_id();
        self.preview_loads.retain(|_, v| v.entity_id() != id);
        if let Some(handle) = self.preview_handles.remove(&id) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        cx.notify();
    }

    /// 双击/右键打开图片或 Markdown 预览（本地同步读前缀；远端经预览读取通道）。
    fn open_preview_for_row(
        &mut self,
        side: PaneSide,
        row: &FileRow,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = preview_kind_for(&row.name) else {
            return;
        };
        match side {
            PaneSide::Local => {
                let path = Path::new(&self.local.cwd).join(&row.name);
                let (bytes, truncated) = match read_local_prefix(&path, MAX_PREVIEW_FILE_BYTES) {
                    Ok(v) => v,
                    Err(e) => {
                        self.emit_toast(
                            ToastKind::Error,
                            "打开失败",
                            format!("读取本地文件失败：{e}"),
                            cx,
                        );
                        return;
                    }
                };
                let content = EditorFileContent { bytes, truncated };
                let view = cx.new(|_cx| {
                    PreviewWindowView::new_local(
                        row.name.clone(),
                        path.display().to_string(),
                        kind,
                        content,
                    )
                });
                self.mount_preview_window(view, &row.name, cx);
            }
            PaneSide::Remote => {
                if self.demo {
                    self.emit_toast(
                        ToastKind::Info,
                        "演示会话",
                        "演示远端没有真实文件内容，请连接真实主机后再预览。",
                        cx,
                    );
                    return;
                }
                if !self.real_connected {
                    self.emit_toast(
                        ToastKind::Warning,
                        "SFTP 未连接",
                        "请先连接远端主机，再预览文件。",
                        cx,
                    );
                    return;
                }
                let path = remote_join(&self.remote.cwd, &row.name);
                let request_id = next_editor_request_id();
                let view = cx.new(|_cx| {
                    PreviewWindowView::new_remote_loading(row.name.clone(), path.clone(), kind)
                });
                self.preview_loads.insert(request_id, view.clone());
                self.send_worker(SftpWorkerCommand::ReadPreviewFile { request_id, path });
                self.mount_preview_window(view, &row.name, cx);
            }
        }
    }

    /// 右键「用外部编辑器打开」：本地直接打开；远端先读取到临时文件再打开，
    /// 并监听临时文件变化自动写回。
    fn open_external_for_row(
        &mut self,
        side: PaneSide,
        row: &FileRow,
        opener: ExternalOpener,
        cx: &mut Context<Self>,
    ) {
        match side {
            PaneSide::Local => {
                let path = Path::new(&self.local.cwd).join(&row.name);
                match open_file_with(&path, opener) {
                    Ok(()) => {
                        self.emit_toast(
                            ToastKind::Success,
                            "已在外部编辑器打开",
                            path.display().to_string(),
                            cx,
                        );
                    }
                    Err(e) => self.emit_toast(ToastKind::Error, "打开失败", e, cx),
                }
            }
            PaneSide::Remote => {
                if self.demo {
                    self.emit_toast(
                        ToastKind::Info,
                        "演示会话",
                        "演示远端没有真实文件内容，请连接真实主机后使用编辑器。",
                        cx,
                    );
                    return;
                }
                if !self.real_connected {
                    self.emit_toast(
                        ToastKind::Warning,
                        "SFTP 未连接",
                        "请先连接远端主机，再打开文件编辑。",
                        cx,
                    );
                    return;
                }
                if row.size > MAX_TEXT_FILE_BYTES as u64 {
                    self.emit_toast(
                        ToastKind::Error,
                        "文件过大",
                        format!(
                            "外部编辑仅支持 {} 以内的文件，完整文件请先下载后再用外部编辑器打开。",
                            format_size(MAX_TEXT_FILE_BYTES as u64)
                        ),
                        cx,
                    );
                    return;
                }
                let path = remote_join(&self.remote.cwd, &row.name);
                let request_id = next_editor_request_id();
                self.external_pending.insert(
                    request_id,
                    ExternalOpen {
                        remote_path: path.clone(),
                        name: row.name.clone(),
                        opener,
                    },
                );
                self.send_worker(SftpWorkerCommand::ReadTextFile { request_id, path });
            }
        }
    }

    fn handle_external_loaded(
        &mut self,
        ext: ExternalOpen,
        result: Result<EditorFileContent, String>,
        cx: &mut Context<Self>,
    ) {
        let content = match result {
            Ok(c) => c,
            Err(e) => {
                self.emit_toast(ToastKind::Error, "打开失败", e, cx);
                return;
            }
        };
        // 被截断的前缀绝不能进入外部编辑（写回会把远端文件截短），直接放弃。
        if content.truncated {
            self.emit_toast(
                ToastKind::Error,
                "文件过大",
                format!(
                    "外部编辑仅支持 {} 以内的文件，完整文件请先下载后再用外部编辑器打开。",
                    format_size(MAX_TEXT_FILE_BYTES as u64)
                ),
                cx,
            );
            return;
        }
        let content = content.bytes;
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("lilac-ext-edit-{suffix}"));
        let temp_path = dir.join(&ext.name);
        if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&temp_path, &content).is_err() {
            self.emit_toast(ToastKind::Error, "打开失败", "写入临时文件失败。", cx);
            return;
        }
        // 先启动监听再打开编辑器：打开失败（如缺少 xdg-open）时用户仍可
        // 手动用其它编辑器打开该临时文件，修改同样会自动写回。
        if let Some(ev_tx) = self.event_tx.clone() {
            watch_external_file(temp_path.clone(), ext.remote_path.clone(), content, ev_tx);
        }
        match open_file_with(&temp_path, ext.opener) {
            Ok(()) => {
                self.emit_toast(
                    ToastKind::Success,
                    "已在外部编辑器打开",
                    format!(
                        "{}（修改保存后将自动写回远端 {})",
                        temp_path.display(),
                        ext.remote_path
                    ),
                    cx,
                );
            }
            Err(e) => {
                self.emit_toast(
                    ToastKind::Error,
                    "打开编辑器失败",
                    format!("{e} 临时文件已就绪并开始监听：{}", temp_path.display()),
                    cx,
                );
            }
        }
    }

    // ------------------------------------------------------------ 新建 / 重命名 / 删除

    fn open_new_folder_dialog(
        &mut self,
        side: PaneSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(S::NEW_FOLDER_PLACEHOLDER));
        self.focus_input(&input, window, cx);
        self.dialog = Some(SftpDialog::NewFolder {
            side,
            input,
            error: None,
        });
        cx.notify();
    }

    fn open_rename_dialog(&mut self, side: PaneSide, window: &mut Window, cx: &mut Context<Self>) {
        let selection = match side {
            PaneSide::Local => self
                .local
                .single_selection()
                .map(|(i, r)| (i, r.name.clone())),
            PaneSide::Remote => self
                .remote
                .single_selection()
                .map(|(i, r)| (i, r.name.clone())),
        };
        let Some((index, name)) = selection else {
            self.emit_toast(
                ToastKind::Info,
                S::RENAME_TITLE,
                "请只选择一个文件或文件夹再重命名。",
                cx,
            );
            return;
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(S::RENAME_PLACEHOLDER)
                .default_value(name)
        });
        self.focus_input(&input, window, cx);
        self.dialog = Some(SftpDialog::Rename {
            side,
            index,
            input,
            error: None,
        });
        cx.notify();
    }

    fn open_delete_dialog(&mut self, side: PaneSide, cx: &mut Context<Self>) {
        let rows = match side {
            PaneSide::Local => self.local.selected_rows(),
            PaneSide::Remote => self.remote.selected_rows(),
        };
        if rows.is_empty() {
            self.emit_toast(
                ToastKind::Info,
                S::DELETE_TITLE,
                "请先选择要删除的文件或文件夹。",
                cx,
            );
            return;
        }
        let items: Vec<(String, bool)> = rows
            .into_iter()
            .map(|(_, row)| (row.name, row.is_dir))
            .collect();
        self.dialog = Some(SftpDialog::Delete { side, items });
        cx.notify();
    }

    fn focus_input(&self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    // ------------------------------------------------------------ 右键菜单 / 校验值

    fn context_menu_position(&self, window_pos: Point<Pixels>) -> Point<Pixels> {
        let bounds = self.root_bounds.get();
        let local_x = window_pos.x - bounds.origin.x;
        let local_y = window_pos.y - bounds.origin.y;
        let max_x = (bounds.size.width - px(238.)).max(px(4.));
        let max_y = (bounds.size.height - px(420.)).max(px(4.));
        point(
            local_x.max(px(4.)).min(max_x),
            local_y.max(px(4.)).min(max_y),
        )
    }

    fn open_row_context_menu(
        &mut self,
        side: PaneSide,
        index: usize,
        window_pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let exists = match side {
            PaneSide::Local => index < self.local.entries.len(),
            PaneSide::Remote => index < self.remote.entries.len(),
        };
        if !exists {
            return;
        }
        self.active_side = side;
        let position = self.context_menu_position(window_pos);
        let pane = match side {
            PaneSide::Local => &mut self.local,
            PaneSide::Remote => &mut self.remote,
        };
        if !pane.selected.contains(&index) {
            pane.selected.clear();
            pane.selected.insert(index);
            pane.anchor = Some(index);
        }
        self.context_menu = Some(SftpContextMenu {
            side,
            position,
            row: Some(index),
        });
        cx.notify();
    }

    fn open_pane_context_menu(
        &mut self,
        side: PaneSide,
        window_pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.active_side = side;
        let position = self.context_menu_position(window_pos);
        self.context_menu = Some(SftpContextMenu {
            side,
            position,
            row: None,
        });
        cx.notify();
    }

    fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    fn copy_to_clipboard(&mut self, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.emit_toast(ToastKind::Success, "已复制", "内容已写入系统剪贴板。", cx);
    }

    fn copy_selected_paths(&mut self, side: PaneSide, cx: &mut Context<Self>) {
        let rows = match side {
            PaneSide::Local => self.local.selected_rows(),
            PaneSide::Remote => self.remote.selected_rows(),
        };
        if rows.is_empty() {
            return;
        }
        let paths: Vec<String> = rows
            .into_iter()
            .map(|(_, row)| match side {
                PaneSide::Local => Path::new(&self.local.cwd)
                    .join(&row.name)
                    .to_string_lossy()
                    .into_owned(),
                PaneSide::Remote => remote_join(&self.remote.cwd, &row.name),
            })
            .collect();
        self.copy_to_clipboard(paths.join("\n"), cx);
    }

    fn start_checksum(
        &mut self,
        side: PaneSide,
        algorithm: ChecksumAlgorithm,
        cx: &mut Context<Self>,
    ) {
        let rows = match side {
            PaneSide::Local => self.local.selected_rows(),
            PaneSide::Remote => self.remote.selected_rows(),
        };
        if rows.is_empty() {
            self.emit_toast(
                ToastKind::Info,
                S::CHECKSUM_TITLE,
                "请先选择要计算校验值的文件或文件夹。",
                cx,
            );
            return;
        }
        if side == PaneSide::Remote {
            if self.demo {
                self.emit_toast(
                    ToastKind::Warning,
                    S::CHECKSUM_TITLE,
                    "演示会话不包含真实远端文件内容，无法计算校验值；请连接真实 SFTP 主机。",
                    cx,
                );
                return;
            }
            if !self.real_connected {
                self.emit_toast(
                    ToastKind::Warning,
                    S::CHECKSUM_TITLE,
                    "SFTP 尚未连接，无法计算校验值。",
                    cx,
                );
                return;
            }
        }
        self.context_menu = None;
        self.checksum_request_seq += 1;
        let request_id = self.checksum_request_seq;
        match side {
            PaneSide::Local => {
                let local_cwd = PathBuf::from(&self.local.cwd);
                let mut inputs: Vec<LocalChecksumInput> = Vec::new();
                for (_, row) in rows {
                    let path = local_cwd.join(&row.name);
                    if row.is_dir {
                        if let Err(err) = collect_local_folder_inputs(&path, &row.name, &mut inputs)
                        {
                            self.emit_toast(ToastKind::Error, S::CHECKSUM_TITLE, err, cx);
                            return;
                        }
                    } else {
                        inputs.push(LocalChecksumInput {
                            name: row.name,
                            path,
                            folder: None,
                        });
                    }
                }
                if inputs.is_empty() {
                    self.emit_toast(
                        ToastKind::Info,
                        S::CHECKSUM_TITLE,
                        "所选文件夹为空或没有普通文件。",
                        cx,
                    );
                    return;
                }
                let file_count = inputs.len();
                self.dialog = Some(SftpDialog::Checksum(ChecksumDialogState {
                    side,
                    algorithm,
                    target_count: file_count,
                    results: Vec::new(),
                    loading: true,
                    request_id,
                    method: None,
                }));
                let inputs_bg = inputs.clone();
                let error_inputs = inputs;
                if let Some(handle) = crate::runtime::handle() {
                    cx.spawn(async move |this, cx| {
                        let results = match handle
                            .spawn_blocking(move || checksum_local_files(inputs_bg, algorithm))
                            .await
                        {
                            Ok(results) => results,
                            Err(err) => error_inputs
                                .into_iter()
                                .map(|input| ChecksumFileResult {
                                    name: input.name,
                                    path: input.path.to_string_lossy().into_owned(),
                                    size: None,
                                    digest: None,
                                    error: Some(format!("校验任务异常中止：{err}")),
                                    folder: input.folder,
                                    folder_summary: false,
                                })
                                .collect(),
                        };
                        let _ = this.update(cx, |view, cx| {
                            view.finish_checksum(request_id, results, None, cx);
                        });
                    })
                    .detach();
                } else {
                    let results = checksum_local_files(inputs_bg, algorithm);
                    self.finish_checksum(request_id, results, None, cx);
                }
            }
            PaneSide::Remote => {
                let remote_cwd = self.remote.cwd.clone();
                let targets: Vec<ChecksumTarget> = rows
                    .into_iter()
                    .map(|(_, row)| ChecksumTarget {
                        path: remote_join(&remote_cwd, &row.name),
                        name: row.name,
                        is_dir: row.is_dir,
                    })
                    .collect();
                let target_count = targets.len();
                self.dialog = Some(SftpDialog::Checksum(ChecksumDialogState {
                    side,
                    algorithm,
                    target_count,
                    results: Vec::new(),
                    loading: true,
                    request_id,
                    method: None,
                }));
                self.send_worker(SftpWorkerCommand::Checksum {
                    request_id,
                    targets,
                    algorithm,
                });
            }
        }
        cx.notify();
    }

    fn finish_checksum(
        &mut self,
        request_id: u64,
        results: Vec<ChecksumFileResult>,
        method: Option<ChecksumMethod>,
        cx: &mut Context<Self>,
    ) {
        if let Some(SftpDialog::Checksum(state)) = self.dialog.as_mut()
            && state.request_id == request_id
        {
            state.results = finalize_checksum_results(state.algorithm, results);
            state.loading = false;
            state.method = method;
            cx.notify();
        }
    }

    fn close_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dialog.take().is_some() {
            let handle = self.focus_handle.clone();
            // 焦点回到 SftpView 自身，避免输入框保持焦点却不再可见。
            let _ = handle;
            cx.notify();
            true
        } else {
            false
        }
    }

    /// 关闭内部浮层（右键菜单优先，其次对话框），供应用级 Esc 处理调用。
    pub fn handle_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.bookmark_panel.is_some() {
            self.bookmark_panel = None;
            cx.notify();
            return true;
        }
        if self.context_menu.take().is_some() {
            cx.notify();
            return true;
        }
        self.close_dialog(cx)
    }

    fn confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        match dialog {
            SftpDialog::NewFolder {
                side,
                input,
                error: _,
            } => {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() {
                    self.dialog = Some(SftpDialog::NewFolder {
                        side,
                        input,
                        error: Some("请输入文件夹名称。".into()),
                    });
                    cx.notify();
                    return;
                }
                if name.contains('/') || name == "." || name == ".." {
                    self.dialog = Some(SftpDialog::NewFolder {
                        side,
                        input,
                        error: Some("名称不能包含 / 或为 . / ..".into()),
                    });
                    cx.notify();
                    return;
                }
                if side == PaneSide::Remote && !self.demo {
                    if !self.real_connected {
                        self.emit_toast(
                            ToastKind::Warning,
                            S::NEW_FOLDER_TITLE,
                            "SFTP 尚未连接。",
                            cx,
                        );
                    } else {
                        let path = remote_join(&self.remote.cwd, &name);
                        self.send_worker(SftpWorkerCommand::Mkdir { path });
                    }
                } else {
                    let result = match side {
                        PaneSide::Local => {
                            let path = Path::new(&self.local.cwd).join(&name);
                            std::fs::create_dir(&path).map_err(|e| format!("无法创建文件夹：{e}"))
                        }
                        PaneSide::Remote => {
                            let path = remote_join(&self.remote.cwd, &name);
                            self.mock_fs.mkdir(&path)
                        }
                    };
                    match result {
                        Ok(()) => {
                            self.reload_side(side);
                            self.emit_toast(
                                ToastKind::Success,
                                S::NEW_FOLDER_TITLE,
                                format!("已创建「{name}」"),
                                cx,
                            );
                        }
                        Err(e) => {
                            self.emit_toast(ToastKind::Error, S::NEW_FOLDER_TITLE, e, cx);
                        }
                    }
                }
            }
            SftpDialog::Rename {
                side,
                index,
                input,
                error: _,
            } => {
                let new_name = input.read(cx).value().trim().to_string();
                if new_name.is_empty()
                    || new_name.contains('/')
                    || new_name == "."
                    || new_name == ".."
                {
                    self.dialog = Some(SftpDialog::Rename {
                        side,
                        index,
                        input,
                        error: Some("名称无效。".into()),
                    });
                    cx.notify();
                    return;
                }
                let old_name = match side {
                    PaneSide::Local => self.local.entries.get(index).map(|r| r.name.clone()),
                    PaneSide::Remote => self.remote.entries.get(index).map(|r| r.name.clone()),
                };
                let Some(old_name) = old_name else { return };
                if old_name == new_name {
                    cx.notify();
                    return;
                }
                if side == PaneSide::Remote && !self.demo {
                    if !self.real_connected {
                        self.emit_toast(ToastKind::Warning, S::RENAME_TITLE, "SFTP 尚未连接。", cx);
                    } else {
                        let from = remote_join(&self.remote.cwd, &old_name);
                        let to = remote_join(&self.remote.cwd, &new_name);
                        self.send_worker(SftpWorkerCommand::Rename { from, to });
                    }
                } else {
                    let result = match side {
                        PaneSide::Local => {
                            let from = Path::new(&self.local.cwd).join(&old_name);
                            let to = Path::new(&self.local.cwd).join(&new_name);
                            std::fs::rename(&from, &to).map_err(|e| format!("重命名失败：{e}"))
                        }
                        PaneSide::Remote => {
                            let from = remote_join(&self.remote.cwd, &old_name);
                            self.mock_fs.rename(&from, &new_name).map(|_| ())
                        }
                    };
                    match result {
                        Ok(()) => {
                            self.reload_side(side);
                            self.emit_toast(
                                ToastKind::Success,
                                S::RENAME_TITLE,
                                format!("已重命名为「{new_name}」"),
                                cx,
                            );
                        }
                        Err(e) => {
                            self.emit_toast(ToastKind::Error, S::RENAME_TITLE, e, cx);
                        }
                    }
                }
            }
            SftpDialog::BookmarkName {
                side,
                path,
                input,
                error: _,
            } => {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() {
                    self.dialog = Some(SftpDialog::BookmarkName {
                        side,
                        path,
                        input,
                        error: Some("请输入书签名称。".into()),
                    });
                    cx.notify();
                    return;
                }
                let bookmark = self.make_bookmark(bookmark_side_of(side), path, name.clone());
                cx.emit(SftpViewEvent::BookmarkAddRequested { bookmark });
                self.emit_toast(
                    ToastKind::Success,
                    S::BOOKMARKS,
                    format!("已添加书签「{name}」。"),
                    cx,
                );
            }
            SftpDialog::PackOverwrite {
                sources,
                remote_dir,
                conflicts: _,
            } => {
                self.begin_pack_upload(sources, remote_dir, cx);
            }
            SftpDialog::Checksum(_) => {
                cx.notify();
                return;
            }
            SftpDialog::Delete { side, items } => {
                if items.is_empty() {
                    cx.notify();
                    return;
                }
                if side == PaneSide::Remote && !self.demo {
                    if !self.real_connected {
                        self.emit_toast(ToastKind::Warning, S::DELETE_TITLE, "SFTP 尚未连接。", cx);
                    } else {
                        let cwd = self.remote.cwd.clone();
                        for (name, is_dir) in items {
                            let path = remote_join(&cwd, &name);
                            self.send_worker(SftpWorkerCommand::Remove { path, is_dir });
                        }
                    }
                } else {
                    let mut deleted = 0usize;
                    let mut errors: Vec<String> = Vec::new();
                    for (name, is_dir) in items {
                        let result = match side {
                            PaneSide::Local => {
                                let path = Path::new(&self.local.cwd).join(&name);
                                let res = if is_dir {
                                    std::fs::remove_dir_all(&path)
                                } else {
                                    std::fs::remove_file(&path)
                                };
                                res.map_err(|e| format!("删除「{name}」失败：{e}"))
                            }
                            PaneSide::Remote => {
                                let path = remote_join(&self.remote.cwd, &name);
                                self.mock_fs
                                    .remove(&path)
                                    .map_err(|e| format!("删除「{name}」失败：{e}"))
                            }
                        };
                        match result {
                            Ok(()) => deleted += 1,
                            Err(e) => errors.push(e),
                        }
                    }
                    self.reload_side(side);
                    if errors.is_empty() {
                        self.emit_toast(
                            ToastKind::Success,
                            S::DELETE_TITLE,
                            format!("已删除 {deleted} 个项目"),
                            cx,
                        );
                    } else {
                        self.emit_toast(ToastKind::Error, S::DELETE_TITLE, errors.join("；"), cx);
                    }
                }
            }
        }
        // 恢复焦点到根容器，后续 F 键 / 快捷键仍可冒泡到应用。
        window.blur(cx);
        cx.notify();
    }

    /// 处理 SftpView 内部的按键（Esc 关闭内部对话框，Enter 确认，Ctrl+A 全选）。
    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.to_lowercase();
        let mods = ev.keystroke.modifiers;
        let local_focused = {
            let fh = self.local.path_input.read(cx).focus_handle(cx);
            window.focused(cx).as_ref() == Some(&fh)
        };
        let remote_focused = {
            let fh = self.remote.path_input.read(cx).focus_handle(cx);
            window.focused(cx).as_ref() == Some(&fh)
        };
        if (mods.control || mods.platform)
            && !mods.alt
            && key == "a"
            && self.dialog.is_none()
            && !local_focused
            && !remote_focused
        {
            cx.stop_propagation();
            self.select_all(self.active_side, cx);
            return;
        }
        let modifiers_clean = !mods.control && !mods.alt && !mods.platform;
        if !modifiers_clean {
            return;
        }
        if key == "enter" {
            if self.dialog.is_some() {
                cx.stop_propagation();
                self.confirm_dialog(window, cx);
                return;
            }
            if local_focused {
                cx.stop_propagation();
                self.navigate_to_input(PaneSide::Local, window, cx);
            } else if remote_focused {
                cx.stop_propagation();
                self.navigate_to_input(PaneSide::Remote, window, cx);
            }
        } else if key == "escape" {
            if self.bookmark_panel.is_some() {
                cx.stop_propagation();
                self.bookmark_panel = None;
                cx.notify();
            } else if self.context_menu.is_some() {
                cx.stop_propagation();
                self.context_menu = None;
                cx.notify();
            } else if self.dialog.is_some() {
                cx.stop_propagation();
                self.close_dialog(cx);
                window.blur(cx);
            } else if self.local.has_selection() || self.remote.has_selection() {
                self.local.clear_selection();
                self.remote.clear_selection();
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------ 传输

    /// 右键「打包上传」：本地选中多项/文件夹打包成单个 tar.gz 上传后在远端解压。
    fn start_pack_upload(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            self.emit_toast(
                ToastKind::Info,
                "打包上传",
                "演示会话不支持打包上传，请连接真实主机。",
                cx,
            );
            return;
        }
        if !self.real_connected {
            self.emit_toast(
                ToastKind::Warning,
                "打包上传",
                "SFTP 尚未连接，无法打包上传。",
                cx,
            );
            return;
        }
        let local_cwd = self.local.cwd.clone();
        let rows = self.local.selected_rows();
        if rows.is_empty() {
            self.emit_toast(
                ToastKind::Info,
                "打包上传",
                "请先选择本地文件或文件夹。",
                cx,
            );
            return;
        }
        let sources: Vec<PathBuf> = rows
            .iter()
            .map(|(_, row)| Path::new(&local_cwd).join(&row.name))
            .collect();
        let top_names: Vec<String> = rows.iter().map(|(_, row)| row.name.clone()).collect();
        let remote_dir = self.remote.cwd.clone();
        let conflicts: Vec<String> = top_names
            .iter()
            .filter(|name| self.remote.entries.iter().any(|e| &e.name == *name))
            .cloned()
            .collect();
        if conflicts.is_empty() {
            self.begin_pack_upload(sources, remote_dir, cx);
        } else {
            self.dialog = Some(SftpDialog::PackOverwrite {
                sources,
                remote_dir,
                conflicts,
            });
            cx.notify();
        }
    }

    fn begin_pack_upload(
        &mut self,
        sources: Vec<PathBuf>,
        remote_dir: String,
        cx: &mut Context<Self>,
    ) {
        if !self.real_connected {
            self.emit_toast(
                ToastKind::Warning,
                "打包上传",
                "SFTP 尚未连接，无法打包上传。",
                cx,
            );
            return;
        }
        let job_id = next_editor_request_id();
        let suffix: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect();
        let archive_name = format!("lilac-pack-{suffix}.tar.gz");
        let top_names: Vec<String> = sources
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        self.pack_jobs.insert(
            job_id,
            PackJobUi {
                message: "正在本地打包…".into(),
                percent: Some(0),
            },
        );
        self.send_worker(SftpWorkerCommand::PackUpload {
            job_id,
            sources,
            remote_dir,
            archive_name,
            top_names,
        });
        self.emit_toast(
            ToastKind::Info,
            "打包上传已开始",
            "本地打包完成后将自动上传、校验并在远端解压。进度见右侧面板顶部。",
            cx,
        );
        cx.notify();
    }

    fn start_upload(&mut self, cx: &mut Context<Self>) {
        let local_cwd = self.local.cwd.clone();
        let sources: Vec<PathBuf> = self
            .local
            .selected_rows()
            .into_iter()
            .map(|(_, row)| Path::new(&local_cwd).join(row.name))
            .collect();
        let dest_dir = self.remote.cwd.clone();
        self.upload_local_paths(sources, dest_dir, cx);
    }

    fn upload_local_paths(
        &mut self,
        sources: Vec<PathBuf>,
        dest_dir: String,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            self.emit_toast(ToastKind::Info, S::UPLOAD, S::SELECT_LOCAL_FIRST, cx);
            return;
        }
        if !self.demo {
            if !self.real_connected {
                self.emit_toast(
                    ToastKind::Warning,
                    S::UPLOAD,
                    "SFTP 尚未连接，无法上传。",
                    cx,
                );
                return;
            }
            let local_dir = sources
                .first()
                .and_then(|path| path.parent())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(&self.local.cwd));
            let backup = self.backup_enabled;
            let verify = self.verify_enabled;
            self.send_worker(SftpWorkerCommand::Upload {
                sources,
                dest_dir,
                local_dir,
                backup,
                verify,
            });
            cx.notify();
            return;
        }
        let mut started = 0usize;
        for source in sources {
            let Some(root_name) = source
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            else {
                continue;
            };
            let files: Vec<(String, u64)> = if source.is_dir() {
                collect_local_files(&source, &root_name)
            } else {
                match std::fs::metadata(&source) {
                    Ok(meta) => vec![(root_name.clone(), meta.len())],
                    Err(_) => Vec::new(),
                }
            };
            if files.is_empty() {
                continue;
            }
            for (relative, size) in files {
                let target_dir = if relative.contains('/') {
                    let rel_parent = match relative.rfind('/') {
                        Some(0) | None => dest_dir.clone(),
                        Some(idx) => remote_join(&dest_dir, &relative[..idx]),
                    };
                    let mut parent = rel_parent.clone();
                    let mut chain = Vec::new();
                    while parent != "/" && parent != dest_dir {
                        chain.push(parent.clone());
                        parent = remote_parent(&parent);
                    }
                    for dir in chain.into_iter().rev() {
                        let _ = self.mock_fs.mkdir(&dir);
                    }
                    rel_parent
                } else {
                    dest_dir.clone()
                };
                let file_name = relative.rsplit('/').next().unwrap_or(&relative).to_string();
                let target_path = remote_join(&target_dir, &file_name);
                self.push_transfer(
                    TransferDir::Upload,
                    &file_name,
                    &source.display().to_string(),
                    &target_path,
                    size,
                );
                started += 1;
            }
        }
        if started == 0 {
            self.emit_toast(ToastKind::Info, S::UPLOAD, "所选文件夹为空。", cx);
            return;
        }
        self.drive_transfer(0, cx);
        let count = self
            .transfers
            .iter()
            .filter(|t| matches!(t.status, TransferStatus::Running))
            .count();
        self.emit_toast(
            ToastKind::Info,
            S::TRANSFER_STARTED_UPLOAD,
            format!("{count} 个任务正在排队传输"),
            cx,
        );
        cx.notify();
    }

    fn start_download(&mut self, cx: &mut Context<Self>) {
        let remote_cwd = self.remote.cwd.clone();
        let sources: Vec<String> = self
            .remote
            .selected_rows()
            .into_iter()
            .map(|(_, row)| remote_join(&remote_cwd, &row.name))
            .collect();
        let local_dir = PathBuf::from(&self.local.cwd);
        self.download_remote_paths(sources, local_dir, cx);
    }

    fn download_remote_paths(
        &mut self,
        sources: Vec<String>,
        local_dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            self.emit_toast(ToastKind::Info, S::DOWNLOAD, S::SELECT_REMOTE_FIRST, cx);
            return;
        }
        if !self.demo {
            if !self.real_connected {
                self.emit_toast(
                    ToastKind::Warning,
                    S::DOWNLOAD,
                    "SFTP 尚未连接，无法下载。",
                    cx,
                );
                return;
            }
            let remote_dir = self.remote.cwd.clone();
            let backup = self.backup_enabled;
            let verify = self.verify_enabled;
            self.send_worker(SftpWorkerCommand::Download {
                sources,
                local_dir,
                remote_dir,
                backup,
                verify,
            });
            cx.notify();
            return;
        }
        let mut started = 0usize;
        for source in sources {
            let name = remote_name(&source);
            let size = self
                .mock_fs
                .nodes
                .get(&normalize_remote(&source))
                .map(|node| node.size)
                .unwrap_or(0);
            let dest = local_dir.join(&name).display().to_string();
            self.push_transfer(TransferDir::Download, &name, &source, &dest, size.max(1024));
            started += 1;
        }
        if started == 0 {
            self.emit_toast(ToastKind::Info, S::DOWNLOAD, "没有可下载的项目。", cx);
            return;
        }
        let local_display = local_dir.display().to_string();
        self.drive_transfer(0, cx);
        self.emit_toast(
            ToastKind::Info,
            S::TRANSFER_STARTED_DOWNLOAD,
            format!("{started} 个项目 → 本地 {local_display}"),
            cx,
        );
        cx.notify();
    }

    fn handle_internal_drop(
        &mut self,
        dest_side: PaneSide,
        payload: SftpDragPayload,
        dir_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.dialog.is_some() {
            return;
        }
        match (dest_side, payload) {
            (PaneSide::Remote, SftpDragPayload::Local { paths, .. }) => {
                let dest_dir = match dir_name {
                    Some(name) => remote_join(&self.remote.cwd, &name),
                    None => self.remote.cwd.clone(),
                };
                self.upload_local_paths(paths, dest_dir, cx);
            }
            (PaneSide::Local, SftpDragPayload::Remote { paths, .. }) => {
                let local_dir = match dir_name {
                    Some(name) => Path::new(&self.local.cwd).join(name),
                    None => PathBuf::from(&self.local.cwd),
                };
                self.download_remote_paths(paths, local_dir, cx);
            }
            _ => {}
        }
    }

    fn upload_external_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.dialog.is_some() {
            return;
        }
        let dest_dir = self.remote.cwd.clone();
        self.upload_local_paths(paths, dest_dir, cx);
    }

    fn push_transfer(
        &mut self,
        direction: TransferDir,
        name: &str,
        source_label: &str,
        dest_label: &str,
        total: u64,
    ) {
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        self.transfers.push(TransferItem {
            id,
            direction,
            name: name.to_string(),
            source_label: source_label.to_string(),
            dest_label: dest_label.to_string(),
            total: total.max(1),
            transferred: 0,
            speed_bps: 0.0,
            eta_secs: None,
            status: TransferStatus::Running,
            verify: if self.demo {
                VerifyState::Skipped
            } else if self.verify_enabled {
                VerifyState::Pending
            } else {
                VerifyState::Off
            },
            ticks: 0,
            mock: self.demo,
            batch: None,
            file_key: None,
        });
    }

    /// 启动（或确保启动）模拟传输推进任务。
    /// INTEGRATION(lilac-sftp): 真实模式下改由 `lilac_sftp::TransferManager`
    /// 的事件流驱动同一份 `TransferItem` 队列。
    fn drive_transfer(&mut self, id: u64, cx: &mut Context<Self>) {
        // 只在第一个 running 任务启动时创建驱动循环，循环自动推进所有 running 项。
        if self
            .transfers
            .iter()
            .filter(|t| matches!(t.status, TransferStatus::Running))
            .count()
            != 1
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let keep = this
                    .update(cx, |view, cx| view.advance_transfers(cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
        let _ = id;
    }

    /// 推进所有运行中的模拟传输，返回是否仍有运行项。
    fn advance_transfers(&mut self, cx: &mut Context<Self>) -> bool {
        let mut finished: Vec<(u64, String, TransferDir, String, bool)> = Vec::new();
        for item in self.transfers.iter_mut() {
            if !matches!(item.status, TransferStatus::Running) {
                continue;
            }
            item.ticks += 1;
            // 大文件慢一些、小文件快一些；确定性递增便于测试。
            let base_step = (item.total / 22).max(16 * 1024);
            let jitter = 1.0 + ((item.ticks % 5) as f64) * 0.08;
            let step = ((base_step as f64) * jitter) as u64;
            item.transferred = (item.transferred + step).min(item.total);
            item.speed_bps = step as f64 / 0.12;
            let remaining = item.total.saturating_sub(item.transferred);
            item.eta_secs = if item.speed_bps > 1.0 {
                Some(((remaining as f64) / item.speed_bps).ceil() as u64)
            } else {
                None
            };
            if item.transferred >= item.total {
                item.status = TransferStatus::Done;
                if item.mock {
                    // 演示会话不写真实磁盘，校验直接跳过。
                    item.verify = VerifyState::Skipped;
                }
                item.speed_bps = 0.0;
                item.eta_secs = None;
                finished.push((
                    item.id,
                    item.name.clone(),
                    item.direction,
                    item.dest_label.clone(),
                    item.mock,
                ));
            }
        }
        for (_id, name, direction, dest_label, mock) in finished {
            match direction {
                TransferDir::Upload => {
                    // 演示模式：把文件加入远端内存文件系统。
                    if mock {
                        if let Some((dir, file)) = dest_label.rsplit_once('/') {
                            let dir = if dir.is_empty() { "/" } else { dir };
                            self.mock_fs.add_uploaded_file(dir, file, 64 * 1024);
                            self.reload_side(PaneSide::Remote);
                        }
                    }
                }
                TransferDir::Download => {
                    if mock {
                        self.emit_toast(
                            ToastKind::Success,
                            S::DONE,
                            format!("{name} 下载完成（演示会话，未写入本地磁盘）"),
                            cx,
                        );
                    }
                }
            }
        }
        let any_running = self
            .transfers
            .iter()
            .any(|t| matches!(t.status, TransferStatus::Running));
        cx.notify();
        any_running
    }

    fn cancel_transfer(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.demo {
            if let Some(batch) = self
                .transfers
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.batch)
            {
                self.send_worker(SftpWorkerCommand::CancelBatch { id: batch });
            }
            cx.notify();
            return;
        }
        if let Some(item) = self.transfers.iter_mut().find(|t| t.id == id)
            && matches!(item.status, TransferStatus::Running)
        {
            item.status = TransferStatus::Canceled;
            item.speed_bps = 0.0;
            item.eta_secs = None;
        }
        cx.notify();
    }

    fn cancel_all(&mut self, cx: &mut Context<Self>) {
        if !self.demo {
            self.send_worker(SftpWorkerCommand::CancelAll);
            cx.notify();
            return;
        }
        for item in self.transfers.iter_mut() {
            if matches!(item.status, TransferStatus::Running) {
                item.status = TransferStatus::Canceled;
                item.speed_bps = 0.0;
                item.eta_secs = None;
            }
        }
        cx.notify();
    }

    fn clear_finished(&mut self, cx: &mut Context<Self>) {
        if !self.demo {
            self.send_worker(SftpWorkerCommand::ClearFinished);
            cx.notify();
            return;
        }
        self.transfers
            .retain(|t| matches!(t.status, TransferStatus::Running));
        cx.notify();
    }

    // ------------------------------------------------------------ 渲染

    /// 可点击的列头：点击切换该列升/降序，当前排序列显示方向箭头。
    fn sort_header_cell(
        side: PaneSide,
        side_u: u64,
        column: SortColumn,
        label: &'static str,
        active: PaneSort,
        width: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let is_active = active.column == column;
        let (arrow, arrow_color) = if is_active {
            (
                match active.direction {
                    SortDirection::Asc => IconName::ArrowUp,
                    SortDirection::Desc => IconName::ArrowDown,
                },
                theme.primary,
            )
        } else {
            (IconName::ArrowDownUp, theme.muted_foreground.opacity(0.4))
        };
        let hover_bg = theme.accent;
        let mut cell = div()
            .id(format!("sftp-sort-{side_u}-{column:?}"))
            .h_flex()
            .items_center()
            .gap(px(2.))
            .h(px(20.))
            .px(px(4.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .child(label)
            .child(icon(arrow, 11., arrow_color))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_sort(side, column, cx);
            }));
        cell = match width {
            Some(w) => cell.w(px(w)).justify_end().flex_shrink_0(),
            None => cell.flex_1().min_w_0(),
        };
        cell
    }

    fn render_pane(
        &mut self,
        side: PaneSide,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let (cwd, entries, selected, error, path_input, is_demo_remote, pane_sort, scroll_handle) =
            match side {
                PaneSide::Local => {
                    let p = &self.local;
                    (
                        p.cwd.clone(),
                        p.entries.clone(),
                        p.selected.clone(),
                        p.error.clone(),
                        p.path_input.clone(),
                        false,
                        p.sort,
                        p.scroll_handle.clone(),
                    )
                }
                PaneSide::Remote => {
                    let p = &self.remote;
                    (
                        p.cwd.clone(),
                        p.entries.clone(),
                        p.selected.clone(),
                        p.error.clone(),
                        p.path_input.clone(),
                        self.demo,
                        p.sort,
                        p.scroll_handle.clone(),
                    )
                }
            };
        let entries = entries;
        let real_remote = side == PaneSide::Remote && !self.demo;
        let visible_count = if real_remote && !self.remote.show_hidden {
            entries.iter().filter(|r| !r.name.starts_with('.')).count()
        } else {
            entries.len()
        };
        let real_connecting = self.real_connecting;
        let real_connected = self.real_connected;
        let show_hidden = match side {
            PaneSide::Local => self.local.show_hidden,
            PaneSide::Remote => self.remote.show_hidden,
        };
        let bookmark_side = bookmark_side_of(side);
        let bookmark_current = self.current_bookmark_id(bookmark_side).is_some();
        let bookmark_panel_open = self.bookmark_panel == Some(side);
        let side_u: u64 = if side == PaneSide::Remote { 1 } else { 0 };
        let selected_valid: Vec<&FileRow> = selected
            .iter()
            .filter_map(|i| entries.get(*i))
            .filter(|row| !(real_remote && !show_hidden && row.name.starts_with('.')))
            .collect();
        let selected_count = selected_valid.len();
        let selected_suffix = if selected_count > 0 {
            format!(" · 已选 {selected_count}")
        } else {
            String::new()
        };

        // 标题栏
        let icon_tile_bg = if side == PaneSide::Local {
            theme.accent
        } else {
            theme.primary.opacity(if dark { 0.22 } else { 0.12 })
        };
        let icon_tile_fg = if side == PaneSide::Local {
            theme.accent_foreground
        } else {
            theme.primary
        };
        let (pane_title, pane_subtitle, pane_icon) = match side {
            PaneSide::Local => (
                format!("{} · 本机", S::LOCAL),
                format!("{visible_count} 项{selected_suffix}"),
                IconName::Monitor,
            ),
            PaneSide::Remote => (
                format!("{} · {}", S::REMOTE, self.title),
                format!(
                    "{}@{}:{} · {} 项{selected_suffix}",
                    if self.username.is_empty() {
                        "user"
                    } else {
                        &self.username
                    },
                    self.address,
                    self.port,
                    visible_count
                ),
                IconName::Server,
            ),
        };

        let header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(12.))
            .h(px(48.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(8.))
                    .bg(icon_tile_bg)
                    .child(icon(pane_icon, 15., icon_tile_fg)),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(1.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(pane_title),
                            )
                            .when(side == PaneSide::Remote && is_demo_remote, |s| {
                                s.child(pill(
                                    S::DEMO_SESSION,
                                    theme.accent,
                                    theme.accent_foreground,
                                ))
                            })
                            .when(real_remote, |s| {
                                let (text, bg, fg) = if real_connected {
                                    (S::CONNECTED_TO, theme.success.opacity(0.14), theme.success)
                                } else if real_connecting {
                                    ("连接中…", theme.warning.opacity(0.16), theme.warning)
                                } else {
                                    ("未连接", theme.danger.opacity(0.14), theme.danger)
                                };
                                s.child(pill(text, bg, fg))
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(pane_subtitle),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(3.))
                    .child(
                        Button::new(("sftp-select-all", side_u))
                            .xsmall()
                            .ghost()
                            .icon(IconName::ListChecks)
                            .label("全选")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_all(side, cx);
                            })),
                    )
                    .child(
                        icon_button(("sftp-up", side_u), IconName::ArrowUp, 15., cx).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.go_up(side, window, cx);
                            }),
                        ),
                    )
                    .child(
                        icon_button(("sftp-refresh", side_u), IconName::RotateCw, 14., cx)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.refresh(side, cx);
                            })),
                    )
                    .child(
                        icon_button(("sftp-newdir", side_u), IconName::FolderPlus, 15., cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_new_folder_dialog(side, window, cx);
                            })),
                    )
                    .child(
                        icon_button(("sftp-rename", side_u), IconName::Pencil, 14., cx).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.open_rename_dialog(side, window, cx);
                            }),
                        ),
                    )
                    .child(
                        icon_button(("sftp-delete", side_u), IconName::Trash, 14., cx).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.open_delete_dialog(side, cx);
                            }),
                        ),
                    )
                    .child({
                        let hidden_btn = Button::new(("sftp-hidden", side_u))
                            .small()
                            .icon(if show_hidden {
                                IconName::Eye
                            } else {
                                IconName::EyeOff
                            })
                            .label("隐藏文件");
                        let hidden_btn = if show_hidden {
                            hidden_btn.primary()
                        } else {
                            hidden_btn.ghost()
                        };
                        hidden_btn.on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_hidden(side, cx);
                        }))
                    })
                    .child({
                        let btn = Button::new(("sftp-bookmark", side_u))
                            .xsmall()
                            .icon(if bookmark_current {
                                IconName::Check
                            } else {
                                IconName::Plus
                            })
                            .label("书签")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.bookmark_panel = if this.bookmark_panel == Some(side) {
                                    None
                                } else {
                                    Some(side)
                                };
                                cx.notify();
                            }));
                        if bookmark_current || bookmark_panel_open {
                            btn.primary().into_any_element()
                        } else {
                            btn.ghost().into_any_element()
                        }
                    })
                    .when(real_remote && !real_connecting, |s| {
                        s.child(
                            Button::new(("sftp-retry", side_u))
                                .xsmall()
                                .outline()
                                .icon(IconName::RotateCw)
                                .label("重新连接")
                                .on_click(cx.listener(|this, _, _, cx| this.retry_sftp(cx))),
                        )
                    }),
            );

        // 路径栏（可编辑输入 + 面包屑）
        let crumbs = build_crumbs(side, &cwd);
        let breadcrumb = div()
            .h_flex()
            .items_center()
            .gap(px(2.))
            .h(px(28.))
            .px(px(12.))
            .flex_shrink_0()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .overflow_hidden()
            .children({
                let mut nodes: Vec<AnyElement> = Vec::new();
                let count = crumbs.len();
                for (i, (label, target)) in crumbs.into_iter().enumerate() {
                    if i > 0 {
                        nodes.push(
                            div()
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .child(icon(IconName::ChevronRight, 12., theme.muted_foreground))
                                .into_any_element(),
                        );
                    }
                    let is_last = i + 1 == count;
                    let target_for_click = target.clone();
                    let crumb_hover_bg = theme.accent;
                    nodes.push(
                        div()
                            .id(format!("sftp-crumb-{side_u}-{i}"))
                            .flex_shrink_0()
                            .px(px(5.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(if is_last {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .when(is_last, |s| s.font_weight(FontWeight::MEDIUM))
                            .hover(move |s| s.bg(crumb_hover_bg))
                            .child(label)
                            .on_click(cx.listener(move |this, _, window, cx| match side {
                                PaneSide::Local => {
                                    let target = target_for_click.clone();
                                    this.set_cwd(PaneSide::Local, target, window, cx);
                                }
                                PaneSide::Remote => {
                                    let target = target_for_click.clone();
                                    this.set_cwd(PaneSide::Remote, target, window, cx);
                                }
                            }))
                            .into_any_element(),
                    );
                }
                nodes
            });

        let path_editor = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(12.))
            .h(px(38.))
            .flex_shrink_0()
            .bg(theme.popover)
            .border_b_1()
            .border_color(theme.border)
            .child(icon(IconName::FolderOpen, 13., theme.muted_foreground))
            .child(div().flex_1().min_w_0().h(px(28.)).child(
                Input::new(&path_input).small().prefix(icon(
                    IconName::Folder,
                    12.,
                    theme.muted_foreground,
                )),
            ));

        // 列头（可点击排序：再次点击同一列切换升/降序，两侧面板各自独立）
        let col_head = div()
            .h_flex()
            .items_center()
            .gap(px(2.))
            .h(px(28.))
            .px(px(10.))
            .flex_shrink_0()
            .bg(theme.muted.opacity(0.6))
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.muted_foreground)
            .child(Self::sort_header_cell(
                side,
                side_u,
                SortColumn::Name,
                S::COL_NAME,
                pane_sort,
                None,
                cx,
            ))
            .child(Self::sort_header_cell(
                side,
                side_u,
                SortColumn::Size,
                S::COL_SIZE,
                pane_sort,
                Some(72.),
                cx,
            ))
            .child(Self::sort_header_cell(
                side,
                side_u,
                SortColumn::Modified,
                S::COL_MODIFIED,
                pane_sort,
                Some(128.),
                cx,
            ))
            .child(Self::sort_header_cell(
                side,
                side_u,
                SortColumn::Type,
                S::COL_TYPE,
                pane_sort,
                Some(92.),
                cx,
            ));

        // 文件列表
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(err) = &error {
            let banner = div()
                .h_flex()
                .items_center()
                .gap_2()
                .mx(px(12.))
                .mt(px(12.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(theme.danger.opacity(0.1))
                .text_color(theme.danger)
                .text_size(px(12.))
                .child(icon(IconName::CircleAlert, 14., theme.danger))
                .child(div().flex_1().min_w_0().child(err.clone()))
                .when(real_remote && !real_connecting, |s| {
                    s.child(
                        Button::new(("sftp-retry-banner", side_u))
                            .xsmall()
                            .outline()
                            .icon(IconName::RotateCw)
                            .label("重新连接")
                            .on_click(cx.listener(|this, _, _, cx| this.retry_sftp(cx))),
                    )
                });
            rows.push(banner.into_any_element());
        }
        // 打包上传进行中横幅（远端面板顶部，显示当前阶段/打包百分比）。
        if side == PaneSide::Remote && !self.pack_jobs.is_empty() {
            if let Some(job) = self.pack_jobs.values().next() {
                let text = match job.percent {
                    Some(p) if p < 100 => format!("打包上传：{} {}%", job.message, p),
                    _ => format!("打包上传：{}", job.message),
                };
                rows.push(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .mx(px(12.))
                        .mt(px(12.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .bg(theme.primary.opacity(0.1))
                        .text_color(theme.primary)
                        .text_size(px(12.))
                        .child(icon(IconName::FileArchive, 14., theme.primary))
                        .child(div().flex_1().min_w_0().child(text))
                        .into_any_element(),
                );
            }
        }
        // 上级目录 `..` 行：固定在文件行最上方（不受排序与「显示隐藏文件」开关影响），
        // 与普通目录行一致——单击无效、双击才返回上一层（复用工具栏「上级」按钮的
        // go_up，含同步浏览跟随），避免误触；根目录无上一层时不显示，
        // 远端连接中/未连接时也不显示。
        let show_parent_row =
            !(real_remote && (real_connecting || !real_connected)) && !pane_is_root(side, &cwd);
        if show_parent_row {
            let parent_hover_bg = theme.muted;
            rows.push(
                div()
                    .id(format!("sftp-parent-{side_u}"))
                    .h_flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(10.))
                    .mx(px(6.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |st| st.bg(parent_hover_bg))
                    .text_size(px(12.))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_pane_context_menu(side, ev.position, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_flex()
                            .items_center()
                            .gap(px(7.))
                            .overflow_hidden()
                            .child(icon(IconName::Folder, 14., theme.primary))
                            .child(
                                div()
                                    .text_color(theme.foreground)
                                    .font_weight(FontWeight::MEDIUM)
                                    .whitespace_nowrap()
                                    .child(S::PARENT_DIR),
                            ),
                    )
                    .child(
                        div()
                            .w(px(72.))
                            .text_right()
                            .text_color(theme.muted_foreground)
                            .child("—"),
                    )
                    .child(
                        div()
                            .w(px(128.))
                            .text_right()
                            .text_color(theme.muted_foreground)
                            .child("—"),
                    )
                    .child(
                        div()
                            .w(px(92.))
                            .text_right()
                            .text_color(theme.muted_foreground)
                            .child(S::UP),
                    )
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() >= 2 {
                            this.go_up(side, window, cx);
                        }
                    }))
                    .into_any_element(),
            );
        }
        if real_remote && real_connecting && error.is_none() {
            rows.push(
                div()
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .py(px(36.))
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(icon(IconName::LoaderCircle, 22., theme.primary))
                    .child("正在连接 SFTP 会话…")
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground.opacity(0.8))
                            .child("正在建立 SSH 连接并打开 SFTP 子系统"),
                    )
                    .into_any_element(),
            );
        } else if visible_count == 0 && error.is_none() {
            rows.push(
                div()
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .py(px(36.))
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(if real_remote && !real_connected {
                        icon(IconName::WifiOff, 22., theme.muted_foreground.opacity(0.6))
                    } else {
                        icon(
                            IconName::FolderOpen,
                            22.,
                            theme.muted_foreground.opacity(0.6),
                        )
                    })
                    .child(if real_remote && !real_connected {
                        "远端未连接，请点击右上角「重新连接」"
                    } else {
                        S::EMPTY_DIR
                    })
                    .into_any_element(),
            );
        }
        for (idx, row) in entries.iter().enumerate() {
            if real_remote && !show_hidden && row.name.starts_with('.') {
                continue;
            }
            let is_selected = selected.contains(&idx);
            let row_bg = if is_selected {
                theme.accent
            } else {
                hsla(0., 0., 0., 0.)
            };
            let hover_bg = if is_selected {
                theme.accent
            } else {
                theme.muted
            };
            let name_color = if is_selected {
                theme.accent_foreground
            } else {
                theme.foreground
            };
            let sub_color = if is_selected {
                theme.accent_foreground.opacity(0.85)
            } else {
                theme.muted_foreground
            };
            let file_icon = if row.is_dir {
                IconName::Folder
            } else if row.is_symlink {
                IconName::Link
            } else {
                icon_for_file(&row.name)
            };
            let icon_color = if row.is_dir {
                if is_selected {
                    theme.accent_foreground
                } else {
                    theme.primary
                }
            } else {
                sub_color
            };
            let modified = row
                .modified
                .map(format_timestamp_short)
                .unwrap_or_else(|| "—".into());
            let drag_payload = if side == PaneSide::Local {
                let paths: Vec<PathBuf> = if selected.contains(&idx) && selected.len() > 1 {
                    selected
                        .iter()
                        .filter_map(|i| entries.get(*i).map(|r| Path::new(&cwd).join(&r.name)))
                        .collect()
                } else {
                    vec![Path::new(&cwd).join(&row.name)]
                };
                let count = paths.len();
                SftpDragPayload::Local {
                    paths,
                    name: row.name.clone(),
                    count,
                }
            } else {
                let paths: Vec<String> = if selected.contains(&idx) && selected.len() > 1 {
                    selected
                        .iter()
                        .filter_map(|i| entries.get(*i).map(|r| remote_join(&cwd, &r.name)))
                        .collect()
                } else {
                    vec![remote_join(&cwd, &row.name)]
                };
                let count = paths.len();
                SftpDragPayload::Remote {
                    paths,
                    name: row.name.clone(),
                    count,
                }
            };
            let row_name_for_drop = row.name.clone();
            let row_is_dir = row.is_dir;
            rows.push(
                div()
                    .id(format!("sftp-row-{side_u}-{idx}"))
                    .h_flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(10.))
                    .mx(px(6.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(row_bg)
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(12.))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_row_context_menu(side, idx, ev.position, cx);
                        }),
                    )
                    .on_drag(drag_payload, |payload, _, _, cx| {
                        let label = payload.preview_label();
                        let upload = payload.upload();
                        cx.new(|_| SftpDragPreview { label, upload })
                    })
                    .when(row_is_dir, |s| {
                        s.on_drop(cx.listener(move |this, payload: &SftpDragPayload, _, cx| {
                            this.handle_internal_drop(
                                side,
                                payload.clone(),
                                Some(row_name_for_drop.clone()),
                                cx,
                            );
                        }))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_flex()
                            .items_center()
                            .gap(px(7.))
                            .overflow_hidden()
                            .child(icon(file_icon, 14., icon_color))
                            .child(
                                div()
                                    .text_color(name_color)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .when(row.is_dir, |s| s.font_weight(FontWeight::MEDIUM))
                                    .child(row.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(72.))
                            .text_right()
                            .text_color(sub_color)
                            .child(row.size_label()),
                    )
                    .child(
                        div()
                            .w(px(128.))
                            .text_right()
                            .text_color(sub_color)
                            .child(modified),
                    )
                    .child(
                        div()
                            .w(px(92.))
                            .text_right()
                            .text_color(sub_color)
                            .child(row.type_label.clone()),
                    )
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() >= 2 {
                            this.activate_row(side, idx, window, cx);
                        } else {
                            this.select_row(side, idx, ev, cx);
                        }
                    }))
                    .into_any_element(),
            );
        }

        let list = div()
            .id(("sftp-list", side_u))
            .track_scroll(&scroll_handle)
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py(px(6.))
            .gap(px(1.))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_pane_context_menu(side, ev.position, cx);
                }),
            )
            .children(rows);

        // 底部选中信息
        let selected_text = if selected_valid.len() == 1 {
            let r = selected_valid[0];
            if r.is_dir {
                format!("已选择：{}（文件夹）", r.name)
            } else {
                format!("已选择：{}（{}）", r.name, format_size(r.size))
            }
        } else if selected_valid.len() > 1 {
            let file_count = selected_valid.iter().filter(|r| !r.is_dir).count();
            let bytes: u64 = selected_valid
                .iter()
                .filter(|r| !r.is_dir)
                .map(|r| r.size)
                .sum();
            format!(
                "已选 {} 项（{file_count} 个文件，共 {}）",
                selected_valid.len(),
                format_size(bytes)
            )
        } else if is_demo_remote {
            "双击进入 · 右键菜单 · 拖到对侧传输 · 演示会话".into()
        } else if real_remote && !real_connected {
            "远端未连接".into()
        } else if real_remote {
            "双击进入 · 右键菜单（校验值等）· 拖到对侧下载 · 中间箭头传输".into()
        } else {
            "双击进入 · 右键菜单 · 拖到对侧上传 · Ctrl+A 全选".into()
        };
        let pane_footer = div()
            .h_flex()
            .items_center()
            .h(px(24.))
            .px(px(12.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_size(px(11.))
            .text_color(theme.muted_foreground)
            .child(selected_text);

        // 书签面板（路径栏下方的内联下拉）：当前目录加/移书签 + 书签列表点击跳转。
        let bookmark_panel_el: Option<AnyElement> = if bookmark_panel_open {
            let relevant: Vec<DirectoryBookmark> = self
                .bookmarks
                .iter()
                .filter(|b| {
                    b.side == bookmark_side
                        && (bookmark_side == BookmarkSide::Local
                            || b.host_matches(self.host_id.as_deref(), &self.title))
                })
                .cloned()
                .collect();
            let mut panel = div()
                .id(("sftp-bookmark-panel", side_u))
                .v_flex()
                .px(px(8.))
                .py(px(6.))
                .gap(px(2.))
                .max_h(px(244.))
                .overflow_y_scroll();
            let (toggle_label, toggle_icon) = if bookmark_current {
                (S::REMOVE_CURRENT_BOOKMARK, IconName::X)
            } else {
                (S::ADD_CURRENT_BOOKMARK, IconName::Plus)
            };
            panel = panel.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(6.))
                    .pb(px(4.))
                    .child(icon(IconName::Folder, 14., theme.primary).text_size(px(12.)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(S::BOOKMARKS),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(cwd.clone()),
                    )
                    .child(
                        Button::new(("sftp-bookmark-toggle-current", side_u))
                            .xsmall()
                            .ghost()
                            .icon(toggle_icon)
                            .label(toggle_label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.current_bookmark(bookmark_side).is_some() {
                                    this.remove_bookmark_current(bookmark_side, cx);
                                    this.bookmark_panel = None;
                                } else {
                                    this.open_bookmark_dialog_current(bookmark_side, window, cx);
                                }
                            })),
                    ),
            );
            if relevant.is_empty() {
                panel = panel.child(
                    div()
                        .px(px(6.))
                        .py(px(10.))
                        .text_size(px(11.5))
                        .text_color(theme.muted_foreground)
                        .child(S::BOOKMARKS_EMPTY),
                );
            }
            let bookmark_hover_bg = theme.muted;
            for bookmark in relevant {
                let is_current = bookmark_current
                    && bookmark.is_current_for(
                        bookmark_side,
                        &cwd,
                        self.host_id.as_deref(),
                        &self.title,
                    );
                let jump_target = bookmark.clone();
                let remove_id = bookmark.id.clone();
                let row_icon = match bookmark.side {
                    BookmarkSide::Local => IconName::FolderOpen,
                    BookmarkSide::Remote => IconName::Folder,
                };
                panel = panel.child(
                    div()
                        .id(format!("sftp-bookmark-row-{}", bookmark.id))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(bookmark_hover_bg))
                        .child(icon(row_icon, 14., theme.primary))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .whitespace_nowrap()
                                .child(bookmark.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child(bookmark.path.clone()),
                        )
                        .when(is_current, |s| {
                            s.child(pill(
                                S::BOOKMARK_CURRENT,
                                theme.accent,
                                theme.accent_foreground,
                            ))
                        })
                        .child(
                            icon_button(
                                format!("sftp-bookmark-remove-{}", bookmark.id),
                                IconName::X,
                                13.,
                                cx,
                            )
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.emit(SftpViewEvent::BookmarkRemoveRequested {
                                        id: remove_id.clone(),
                                    });
                                    this.emit_toast(
                                        ToastKind::Success,
                                        S::BOOKMARKS,
                                        "书签已移除。",
                                        cx,
                                    );
                                },
                            )),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.jump_to_bookmark(&jump_target, window, cx);
                        })),
                );
            }
            Some(
                div()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .child(panel)
                    .into_any_element(),
            )
        } else {
            None
        };

        let drop_bg = theme.accent.opacity(if dark { 0.16 } else { 0.10 });
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme.popover)
            .drag_over::<SftpDragPayload>(move |style, payload, _, _| {
                let accepts = matches!(
                    (side, payload),
                    (PaneSide::Remote, SftpDragPayload::Local { .. })
                        | (PaneSide::Local, SftpDragPayload::Remote { .. })
                );
                if accepts { style.bg(drop_bg) } else { style }
            })
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                if side == PaneSide::Remote {
                    style.bg(drop_bg)
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, payload: &SftpDragPayload, _, cx| {
                this.handle_internal_drop(side, payload.clone(), None, cx);
            }))
            .child(header)
            .child(breadcrumb)
            .child(path_editor)
            .children(bookmark_panel_el)
            .child(col_head)
            .child(list)
            .child(pane_footer)
            .into_any_element()
    }

    // ------------------------------------------------------------ 浮层：SFTP 右键菜单 / 校验值

    fn render_context_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.context_menu.clone()?;
        if self.dialog.is_some() {
            return None;
        }
        let theme = cx.theme().clone();
        let side = menu.side;
        let rows = match side {
            PaneSide::Local => self.local.selected_rows(),
            PaneSide::Remote => self.remote.selected_rows(),
        };
        let title = if menu.row.is_some() {
            if rows.len() == 1 {
                rows[0].1.name.clone()
            } else {
                format!("已选 {} 项", rows.len())
            }
        } else {
            side_label(side).to_string()
        };
        let subtitle = if menu.row.is_none() {
            "右键菜单".to_string()
        } else if rows.len() == 1 {
            let row = &rows[0].1;
            format!(
                "{} · {}",
                side_label(side),
                if row.is_dir {
                    "文件夹".to_string()
                } else {
                    format_size(row.size)
                }
            )
        } else {
            format!("{} · 已选 {} 项", side_label(side), rows.len())
        };

        let mut card = div()
            .id("sftp-context-menu")
            .absolute()
            .left(menu.position.x)
            .top(menu.position.y)
            .w(px(228.))
            .v_flex()
            .gap(px(1.))
            .p(px(6.))
            .bg(theme.popover)
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .shadow(soft_shadow(theme.is_dark()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .v_flex()
                    .gap(px(1.))
                    .px(px(9.))
                    .pt(px(6.))
                    .pb(px(7.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    ),
            )
            .child(div().h(px(1.)).bg(theme.border).my(px(3.)));

        if menu.row.is_some() {
            match side {
                PaneSide::Local => {
                    card = card.child(
                        sftp_context_item(
                            "sftp-ctx-upload",
                            S::UPLOAD_TO_REMOTE,
                            IconName::Upload,
                            false,
                            None,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.context_menu = None;
                            this.start_upload(cx);
                        })),
                    );
                    let pack_eligible = rows.len() >= 2 || rows.iter().any(|(_, row)| row.is_dir);
                    if pack_eligible && !self.demo && self.real_connected {
                        card = card.child(
                            sftp_context_item(
                                "sftp-ctx-pack-upload",
                                "打包上传",
                                IconName::FileArchive,
                                false,
                                None,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.start_pack_upload(cx);
                            })),
                        );
                    }
                }
                PaneSide::Remote => {
                    card = card.child(
                        sftp_context_item(
                            "sftp-ctx-download",
                            S::DOWNLOAD_TO_LOCAL,
                            IconName::Download,
                            false,
                            None,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.context_menu = None;
                            this.start_download(cx);
                        })),
                    );
                }
            }
            if rows.len() == 1 && !rows[0].1.is_dir {
                // 所有文件都可在内置编辑器（新窗口）中打开；远端外部打开为
                // 原始字节临时文件，类型不限、仅受大小上限限制。
                let remote_external_ok =
                    side == PaneSide::Local || rows[0].1.size <= MAX_TEXT_FILE_BYTES as u64;
                if preview_kind_for(&rows[0].1.name).is_some() {
                    card = card.child(
                        sftp_context_item(
                            "sftp-ctx-preview",
                            "打开预览",
                            IconName::Eye,
                            false,
                            None,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.context_menu = None;
                                if let Some(row) = context_selected_row(this, side) {
                                    this.open_preview_for_row(side, &row, window, cx);
                                }
                            },
                        )),
                    );
                }
                card = card.child(
                    sftp_context_item(
                        "sftp-ctx-edit",
                        "打开编辑（新窗口）",
                        IconName::FileText,
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.context_menu = None;
                        if let Some(row) = context_selected_row(this, side) {
                            this.open_editor_for_row(side, &row, window, cx);
                        }
                    })),
                );
                if remote_external_ok {
                    let system_label = if side == PaneSide::Remote {
                        "下载并用系统编辑器打开"
                    } else {
                        "用系统编辑器打开"
                    };
                    card = card.child(
                        sftp_context_item(
                            "sftp-ctx-edit-system",
                            system_label,
                            IconName::FileCode,
                            false,
                            None,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            if let Some(row) = context_selected_row(this, side) {
                                this.open_external_for_row(side, &row, ExternalOpener::System, cx);
                            }
                        })),
                    );
                    if find_in_path("code").is_some() {
                        let vscode_label = if side == PaneSide::Remote {
                            "下载并用 VS Code 打开"
                        } else {
                            "用 VS Code 打开"
                        };
                        card = card.child(
                            sftp_context_item(
                                "sftp-ctx-edit-vscode",
                                vscode_label,
                                IconName::Code,
                                false,
                                None,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.context_menu = None;
                                    if let Some(row) = context_selected_row(this, side) {
                                        this.open_external_for_row(
                                            side,
                                            &row,
                                            ExternalOpener::VsCode,
                                            cx,
                                        );
                                    }
                                },
                            )),
                        );
                    }
                }
            }
            if rows.len() == 1 && rows[0].1.is_dir {
                let dir_path = match side {
                    PaneSide::Local => Path::new(&self.local.cwd)
                        .join(&rows[0].1.name)
                        .to_string_lossy()
                        .into_owned(),
                    PaneSide::Remote => remote_join(&self.remote.cwd, &rows[0].1.name),
                };
                let bside = bookmark_side_of(side);
                let existing_id = self
                    .bookmarks
                    .iter()
                    .find(|b| {
                        b.side == bside
                            && b.path == dir_path
                            && (bside == BookmarkSide::Local
                                || b.host_matches(self.host_id.as_deref(), &self.title))
                    })
                    .map(|b| b.id.clone());
                if let Some(bookmark_id) = existing_id {
                    card = card.child(
                        sftp_context_item(
                            "sftp-ctx-bookmark",
                            S::REMOVE_BOOKMARK,
                            IconName::X,
                            false,
                            None,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            cx.emit(SftpViewEvent::BookmarkRemoveRequested {
                                id: bookmark_id.clone(),
                            });
                            this.emit_toast(ToastKind::Success, S::BOOKMARKS, "书签已移除。", cx);
                        })),
                    );
                } else {
                    card = card.child(
                        sftp_context_item(
                            "sftp-ctx-bookmark",
                            S::ADD_BOOKMARK,
                            IconName::Plus,
                            false,
                            None,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.context_menu = None;
                                this.open_bookmark_name_dialog(side, dir_path.clone(), window, cx);
                            },
                        )),
                    );
                }
            }
            card = card.child(div().h(px(1.)).bg(theme.border).my(px(3.)));
            for (id, label, algorithm) in [
                ("sftp-ctx-md5", S::CHECKSUM_MD5, ChecksumAlgorithm::Md5),
                ("sftp-ctx-sha1", S::CHECKSUM_SHA1, ChecksumAlgorithm::Sha1),
                (
                    "sftp-ctx-sha256",
                    S::CHECKSUM_SHA256,
                    ChecksumAlgorithm::Sha256,
                ),
            ] {
                card = card.child(
                    sftp_context_item(id, label, IconName::Hash, false, None, cx).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            this.start_checksum(side, algorithm, cx);
                        }),
                    ),
                );
            }
            card = card
                .child(div().h(px(1.)).bg(theme.border).my(px(3.)))
                .child(
                    sftp_context_item(
                        "sftp-ctx-rename",
                        S::RENAME,
                        IconName::Pencil,
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.context_menu = None;
                        this.open_rename_dialog(side, window, cx);
                    })),
                )
                .child(
                    sftp_context_item(
                        "sftp-ctx-delete",
                        S::DELETE,
                        IconName::Trash,
                        true,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.context_menu = None;
                        this.open_delete_dialog(side, cx);
                    })),
                )
                .child(
                    sftp_context_item(
                        "sftp-ctx-copy-path",
                        S::COPY_PATH,
                        IconName::Copy,
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.context_menu = None;
                        this.copy_selected_paths(side, cx);
                    })),
                );
        } else {
            let (current_bm_label, current_bm_icon, current_bm_remove_id) =
                match self.current_bookmark(bookmark_side_of(side)) {
                    Some(bm) => (S::REMOVE_CURRENT_BOOKMARK, IconName::X, Some(bm.id.clone())),
                    None => (S::ADD_CURRENT_BOOKMARK, IconName::Plus, None),
                };
            let pane_hidden_visible = match side {
                PaneSide::Local => self.local.show_hidden,
                PaneSide::Remote => self.remote.show_hidden,
            };
            card = card
                .child(
                    sftp_context_item(
                        "sftp-ctx-refresh",
                        S::REFRESH,
                        IconName::RefreshCw,
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.context_menu = None;
                        this.refresh(side, cx);
                    })),
                )
                .child(
                    sftp_context_item(
                        "sftp-ctx-new-folder",
                        S::NEW_FOLDER,
                        IconName::FolderPlus,
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.context_menu = None;
                        this.open_new_folder_dialog(side, window, cx);
                    })),
                )
                .child(
                    sftp_context_item(
                        "sftp-ctx-select-all",
                        "全选",
                        IconName::ListChecks,
                        false,
                        Some("Ctrl+A"),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.context_menu = None;
                        this.select_all(side, cx);
                    })),
                )
                .child(
                    sftp_context_item(
                        "sftp-ctx-hidden",
                        if pane_hidden_visible {
                            "关闭隐藏文件显示"
                        } else {
                            "显示隐藏文件"
                        },
                        if pane_hidden_visible {
                            IconName::Eye
                        } else {
                            IconName::EyeOff
                        },
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.context_menu = None;
                        this.toggle_hidden(side, cx);
                    })),
                )
                .child(
                    sftp_context_item(
                        "sftp-ctx-bookmark-current",
                        current_bm_label,
                        current_bm_icon,
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.context_menu = None;
                        if let Some(id) = current_bm_remove_id.clone() {
                            cx.emit(SftpViewEvent::BookmarkRemoveRequested { id });
                            this.emit_toast(ToastKind::Success, S::BOOKMARKS, "书签已移除。", cx);
                        } else {
                            this.open_bookmark_dialog_current(bookmark_side_of(side), window, cx);
                        }
                    })),
                );
        }

        Some(
            div()
                .id("sftp-context-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.close_context_menu(cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| this.close_context_menu(cx)),
                )
                .child(card)
                .into_any_element(),
        )
    }

    fn render_checksum_dialog(
        &mut self,
        d: ChecksumDialogState,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let algorithm_label = d.algorithm.label();
        let title = format!(
            "{} · {} · {}",
            S::CHECKSUM_TITLE,
            side_label(d.side),
            algorithm_label
        );
        let target_count = d.target_count;
        let loading_hint = if d.side == PaneSide::Local {
            "本地文件在后台线程流式计算，不冻结界面。"
        } else {
            "优先在远端服务器直接计算并只传回摘要，不传输文件内容。"
        };

        let body: AnyElement = if d.loading {
            div()
                .v_flex()
                .items_center()
                .gap_3()
                .py(px(20.))
                .child(icon(IconName::LoaderCircle, 24., theme.primary))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(format!(
                            "正在计算 {target_count} 个文件/目录的 {algorithm_label} 校验值…"
                        )),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.muted_foreground)
                        .text_center()
                        .whitespace_normal()
                        .child(loading_hint),
                )
                .into_any_element()
        } else {
            let mut list = div()
                .id("sftp-checksum-results")
                .v_flex()
                .gap_2()
                .max_h(px(320.))
                .overflow_y_scroll();
            if d.results.is_empty() {
                list = list.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme.muted_foreground)
                        .child("没有计算结果。"),
                );
            }
            for (index, result) in d.results.iter().enumerate() {
                let item_bg = if result.folder_summary {
                    theme
                        .primary
                        .opacity(if theme.is_dark() { 0.18 } else { 0.10 })
                } else {
                    theme.muted.opacity(0.45)
                };
                let mut item = div()
                    .v_flex()
                    .gap_1()
                    .p(px(10.))
                    .rounded(px(9.))
                    .bg(item_bg)
                    .child({
                        let mut head = div().h_flex().items_center().gap_2().child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(result.name.clone()),
                        );
                        if result.folder_summary {
                            head = head.child(pill(
                                "目录汇总",
                                theme.primary,
                                theme.primary_foreground,
                            ));
                        }
                        if let Some(size) = result.size {
                            head = head.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(theme.muted_foreground)
                                    .child(format_size(size)),
                            );
                        }
                        head
                    });
                if let Some(digest) = &result.digest {
                    let digest_copy = digest.clone();
                    item = item.child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(px(11.5))
                                    .text_color(theme.foreground)
                                    .whitespace_normal()
                                    .child(digest.clone()),
                            )
                            .child(
                                icon_button(
                                    ("sftp-checksum-copy", index as u64),
                                    IconName::Copy,
                                    13.,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.copy_to_clipboard(digest_copy.clone(), cx);
                                    },
                                )),
                            ),
                    );
                } else if let Some(err) = &result.error {
                    item = item.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.danger)
                            .whitespace_normal()
                            .child(err.clone()),
                    );
                }
                list = list.child(item);
            }
            let has_folders = d.results.iter().any(|result| result.folder.is_some());
            let method_note = if d.side == PaneSide::Local {
                Some((
                    "计算方式：本地磁盘流式计算（后台线程）".to_string(),
                    theme.muted_foreground,
                    IconName::Monitor,
                ))
            } else {
                match d.method {
                    Some(ChecksumMethod::Remote) => Some((
                        "计算方式：远端服务器直接计算（仅传回摘要，不传输文件内容）".to_string(),
                        theme.success,
                        IconName::Server,
                    )),
                    Some(ChecksumMethod::RemoteHelper) => Some((
                        "计算方式：远端缺少系统校验工具，已上传并调用 ~/.local/bin/lilac-sum 助手直接计算（仅传回摘要）".to_string(),
                        theme.success,
                        IconName::Server,
                    )),
                    Some(ChecksumMethod::SftpStream) => Some((
                        "计算方式：远端缺少可用校验工具，已回退 SFTP 流式读取（会消耗带宽）"
                            .to_string(),
                        theme.warning,
                        IconName::CircleAlert,
                    )),
                    None => None,
                }
            };
            let mut content = div().v_flex().gap_3().child(list);
            if let Some((text, color, icon_name)) = method_note {
                content = content.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(8.))
                        .bg(color.opacity(0.09))
                        .child(icon(icon_name, 13., color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(px(11.5))
                                .text_color(color)
                                .child(text),
                        ),
                );
            }
            if has_folders {
                content = content.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.muted_foreground)
                        .whitespace_normal()
                        .child("目录汇总校验值 = 对按路径排序的每个文件「摘要 + 相对路径」再次计算同算法摘要。"),
                );
            }
            content.into_any_element()
        };

        let all_text = if d.loading {
            String::new()
        } else {
            d.results
                .iter()
                .filter_map(|r| {
                    r.digest
                        .as_ref()
                        .map(|digest| format!("{digest}  {algorithm_label}  {}", r.name))
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let footer = div()
            .h_flex()
            .items_center()
            .justify_end()
            .gap_2()
            .w_full()
            .when(!all_text.is_empty(), |s| {
                let all_text = all_text.clone();
                s.child(
                    Button::new("sftp-checksum-copy-all")
                        .small()
                        .outline()
                        .icon(IconName::Copy)
                        .label(S::COPY_ALL)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.copy_to_clipboard(all_text.clone(), cx);
                        })),
                )
            })
            .child(
                Button::new("sftp-dialog-cancel")
                    .small()
                    .ghost()
                    .label(S::CLOSE)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_dialog(cx);
                        window.blur(cx);
                    })),
            );

        Some(
            div()
                .id("sftp-dialog-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.overlay)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_dialog(cx);
                        window.blur(cx);
                    }),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_4()
                        .w(px(560.))
                        .p(px(20.))
                        .rounded(px(14.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .shadow(soft_shadow(theme.is_dark()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(icon(IconName::Hash, 16., theme.primary))
                                        .child(
                                            div()
                                                .text_size(px(15.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.foreground)
                                                .child(title),
                                        ),
                                )
                                .child(
                                    icon_button("sftp-dialog-close", IconName::X, 15., cx)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.close_dialog(cx);
                                            window.blur(cx);
                                        })),
                                ),
                        )
                        .child(body)
                        .child(footer),
                )
                .into_any_element(),
        )
    }

    fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(SftpDialog::Checksum(d)) = self.dialog.as_ref() {
            let d = d.clone();
            return self.render_checksum_dialog(d, cx);
        }
        let theme = cx.theme().clone();
        let dialog = self.dialog.as_ref()?;
        let title: String = match dialog {
            SftpDialog::NewFolder { side, .. } => {
                format!("{} · {}", S::NEW_FOLDER_TITLE, side_label(*side))
            }
            SftpDialog::Rename { side, .. } => {
                format!("{} · {}", S::RENAME_TITLE, side_label(*side))
            }
            SftpDialog::Delete { .. } => S::DELETE_TITLE.to_string(),
            SftpDialog::PackOverwrite { .. } => "打包上传 · 覆盖确认".to_string(),
            SftpDialog::BookmarkName { side, .. } => {
                format!("{} · {}", S::BOOKMARK_NAME_TITLE, side_label(*side))
            }
            SftpDialog::Checksum(_) => unreachable!("checksum dialog handled above"),
        };

        let body: AnyElement = match dialog {
            SftpDialog::Delete { side, items } => {
                let headline = if items.len() == 1 {
                    let (name, is_dir) = &items[0];
                    format!(
                        "确定要删除{}「{name}」吗？",
                        if *is_dir { "文件夹" } else { "文件" }
                    )
                } else {
                    format!("确定要删除选中的 {} 个项目吗？", items.len())
                };
                let preview = if items.len() > 1 {
                    let names: Vec<String> = items
                        .iter()
                        .take(5)
                        .map(|(name, is_dir)| {
                            if *is_dir {
                                format!("{name}/")
                            } else {
                                name.clone()
                            }
                        })
                        .collect();
                    let mut text = names.join("、");
                    if items.len() > 5 {
                        text.push_str(" 等");
                    }
                    Some(text)
                } else {
                    None
                };
                div()
                    .v_flex()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(theme.foreground)
                    .child(headline)
                    .when_some(preview, |s, text| {
                        s.child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.muted_foreground)
                                .child(text),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(match side {
                                PaneSide::Local => "此操作会立即从本地磁盘删除，无法撤销。",
                                PaneSide::Remote => "此操作会立即从远端删除，无法撤销。",
                            }),
                    )
                    .into_any_element()
            }
            SftpDialog::PackOverwrite { conflicts, .. } => {
                let shown: Vec<String> = conflicts.iter().take(5).cloned().collect();
                let mut text = shown.join("、");
                if conflicts.len() > 5 {
                    text.push_str(" 等");
                }
                div()
                    .v_flex()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(theme.foreground)
                    .child(format!(
                        "远端目录已存在同名条目（{text}），解压将覆盖这些内容。确定继续吗？"
                    ))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(
                                "打包上传不可撤销地替换远端同名文件/文件夹内容，建议先确认无误。",
                            ),
                    )
                    .into_any_element()
            }
            SftpDialog::BookmarkName {
                input, path, error, ..
            } => {
                let input = input.clone();
                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        div()
                            .w_full()
                            .h(px(34.))
                            .child(Input::new(&input).cleanable(true)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(format!("目录：{path}")),
                    )
                    .when_some(error.clone(), |s, err| {
                        s.child(div().text_size(px(12.)).text_color(theme.danger).child(err))
                    })
                    .into_any_element()
            }
            SftpDialog::NewFolder { input, error, .. }
            | SftpDialog::Rename { input, error, .. } => {
                let input = input.clone();
                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        div()
                            .w_full()
                            .h(px(34.))
                            .child(Input::new(&input).cleanable(true)),
                    )
                    .when_some(error.clone(), |s, err| {
                        s.child(div().text_size(px(12.)).text_color(theme.danger).child(err))
                    })
                    .into_any_element()
            }
            SftpDialog::Checksum(_) => unreachable!("checksum dialog handled above"),
        };

        let (confirm_label, is_delete) = match dialog {
            SftpDialog::Delete { .. } => (S::DELETE, true),
            SftpDialog::NewFolder { .. } => (S::CREATE, false),
            SftpDialog::Rename { .. } => (S::CONFIRM, false),
            SftpDialog::BookmarkName { .. } => (S::CONFIRM, false),
            SftpDialog::PackOverwrite { .. } => ("覆盖并打包上传", false),
            SftpDialog::Checksum(_) => unreachable!("checksum dialog handled above"),
        };
        let confirm_btn = if is_delete {
            Button::new("sftp-dialog-confirm").danger().small()
        } else {
            Button::new("sftp-dialog-confirm").primary().small()
        };

        Some(
            div()
                .id("sftp-dialog-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.overlay)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_dialog(cx);
                        window.blur(cx);
                    }),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_4()
                        .w(px(400.))
                        .p(px(20.))
                        .rounded(px(14.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .shadow(soft_shadow(theme.is_dark()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(title),
                                )
                                .child(
                                    icon_button("sftp-dialog-close", IconName::X, 15., cx)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.close_dialog(cx);
                                            window.blur(cx);
                                        })),
                                ),
                        )
                        .child(body)
                        .child(
                            div()
                                .h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("sftp-dialog-cancel")
                                        .small()
                                        .ghost()
                                        .label(S::CANCEL)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.close_dialog(cx);
                                            window.blur(cx);
                                        })),
                                )
                                .child(confirm_btn.label(confirm_label).on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.confirm_dialog(window, cx);
                                    },
                                ))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_queue(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let running_count = self
            .transfers
            .iter()
            .filter(|t| matches!(t.status, TransferStatus::Running))
            .count();
        let total_count = self.transfers.len();

        let header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(36.))
            .px(px(14.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .child(icon(IconName::ArrowDownUp, 14., theme.primary))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(S::QUEUE_TITLE),
            )
            .when(total_count > 0, |s| {
                s.child(pill(
                    format!("{running_count} 进行中 · {total_count} 总计"),
                    theme.accent,
                    theme.accent_foreground,
                ))
            })
            .child(div().flex_1())
            .when(running_count > 0, |s| {
                s.child(
                    Button::new("sftp-cancel-all")
                        .xsmall()
                        .ghost()
                        .label(S::CANCEL_ALL)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_all(cx))),
                )
            })
            .when(
                self.transfers
                    .iter()
                    .any(|t| !matches!(t.status, TransferStatus::Running)),
                |s| {
                    s.child(
                        Button::new("sftp-clear-done")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Eraser)
                            .label(S::CLEAR_DONE)
                            .on_click(cx.listener(|this, _, _, cx| this.clear_finished(cx))),
                    )
                },
            );

        let body: AnyElement = if self.transfers.is_empty() {
            div()
                .v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_1()
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child(S::QUEUE_EMPTY)
                .into_any_element()
        } else {
            let items: Vec<AnyElement> = self
                .transfers
                .iter()
                .map(|item| {
                    let is_running = matches!(item.status, TransferStatus::Running);
                    let (status_text, status_color) = match &item.status {
                        TransferStatus::Running => (S::RUNNING.to_string(), theme.primary),
                        TransferStatus::Done => (S::DONE.to_string(), theme.success),
                        TransferStatus::Failed(e) => (format!("{}：{e}", S::FAILED), theme.danger),
                        TransferStatus::Canceled => {
                            (S::CANCELED.to_string(), theme.muted_foreground)
                        }
                        TransferStatus::Skipped => ("已跳过".to_string(), theme.warning),
                    };
                    let progress = item.progress();
                    let percent = (progress * 100.0).round() as u32;
                    let (dir_icon, dir_color, dir_label) = match item.direction {
                        TransferDir::Upload => (IconName::ArrowUp, theme.primary, "上传"),
                        TransferDir::Download => (IconName::ArrowDown, theme.success, "下载"),
                    };
                    let stats = if is_running {
                        format!(
                            "{} / {} · {} · 剩余 {}",
                            format_size(item.transferred),
                            format_size(item.total),
                            format_speed(item.speed_bps),
                            format_eta(item.eta_secs)
                        )
                    } else if matches!(item.status, TransferStatus::Done) {
                        format!("{} · {}", format_size(item.total), status_text)
                    } else {
                        format!(
                            "{} / {} · {}",
                            format_size(item.transferred),
                            format_size(item.total),
                            status_text
                        )
                    };
                    let id = item.id;
                    let cancel_enabled = is_running;
                    div()
                        .h_flex()
                        .items_center()
                        .gap_3()
                        .px(px(14.))
                        .h(px(42.))
                        .border_b_1()
                        .border_color(theme.border.opacity(0.6))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(26.))
                                .rounded(px(7.))
                                .bg(dir_color.opacity(0.12))
                                .child(icon(dir_icon, 13., dir_color)),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap(px(1.))
                                .w(px(190.))
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(format!("{dir_label} · {}", item.name)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(theme.muted_foreground)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(format!("→ {}", item.dest_label)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(6.))
                                        .rounded(px(999.))
                                        .bg(theme.muted)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(progress.clamp(0.0, 1.0)))
                                                .rounded(px(999.))
                                                .bg(match item.status {
                                                    TransferStatus::Running => theme.primary,
                                                    TransferStatus::Done => theme.success,
                                                    _ => theme.muted_foreground,
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(38.))
                                        .text_right()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if is_running {
                                            theme.foreground
                                        } else {
                                            status_color
                                        })
                                        .child(format!("{percent}%")),
                                ),
                        )
                        .child(
                            div()
                                .w(px(240.))
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(stats),
                        )
                        .child({
                            // 仅运行中/已完成显示徽标；取消或失败的行不再追踪校验。
                            let (verify_text, verify_color) = match (&item.verify, &item.status) {
                                (_, TransferStatus::Failed(_))
                                | (_, TransferStatus::Canceled)
                                | (_, TransferStatus::Skipped) => ("", theme.muted_foreground),
                                (VerifyState::Ok { .. }, _) => (S::VERIFY_OK, theme.success),
                                (VerifyState::Checking, _) => (S::VERIFY_CHECKING, theme.primary),
                                (VerifyState::Pending, _) => {
                                    (S::VERIFY_PENDING, theme.muted_foreground)
                                }
                                (VerifyState::Mismatch { .. }, _) => {
                                    (S::VERIFY_MISMATCH, theme.danger)
                                }
                                (VerifyState::Unavailable(_), _) => {
                                    (S::VERIFY_UNAVAILABLE, theme.warning)
                                }
                                (VerifyState::Skipped, _) => {
                                    (S::VERIFY_SKIPPED, theme.muted_foreground)
                                }
                                (VerifyState::Off, _) => ("", theme.muted_foreground),
                            };
                            div()
                                .w(px(66.))
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(verify_color)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(verify_text)
                        })
                        .child(
                            icon_button(("sftp-cancel", id as usize), IconName::X, 13., cx)
                                .when(!cancel_enabled, |s| s.opacity(0.3))
                                .when(cancel_enabled, |s| {
                                    s.on_click(cx.listener(move |this, _, _, cx| {
                                        this.cancel_transfer(id, cx);
                                    }))
                                }),
                        )
                        .into_any_element()
                })
                .collect();
            div()
                .id("sftp-queue-list")
                .v_flex()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(items)
                .into_any_element()
        };

        div()
            .v_flex()
            .h(px(176.))
            .flex_shrink_0()
            .bg(theme.popover)
            .border_t_1()
            .border_color(theme.border)
            .child(header)
            .child(body)
            .into_any_element()
    }
}

/// 计算从 `old_cwd` 到 `new_cwd` 的相对路径片段（`..` 或目录名）。
fn relative_parts(from_side: PaneSide, old_cwd: &str, new_cwd: &str) -> Vec<String> {
    let (old_parts, new_parts): (Vec<String>, Vec<String>) = match from_side {
        PaneSide::Local => (
            Path::new(old_cwd)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect(),
            Path::new(new_cwd)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect(),
        ),
        PaneSide::Remote => (
            normalize_remote(old_cwd)
                .split('/')
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect(),
            normalize_remote(new_cwd)
                .split('/')
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect(),
        ),
    };
    let common = old_parts
        .iter()
        .zip(new_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = Vec::new();
    for _ in common..old_parts.len() {
        rel.push("..".to_string());
    }
    for part in &new_parts[common..] {
        rel.push(part.clone());
    }
    rel
}

fn bookmark_side_of(side: PaneSide) -> BookmarkSide {
    match side {
        PaneSide::Local => BookmarkSide::Local,
        PaneSide::Remote => BookmarkSide::Remote,
    }
}

fn pane_side_of(side: BookmarkSide) -> PaneSide {
    match side {
        BookmarkSide::Local => PaneSide::Local,
        BookmarkSide::Remote => PaneSide::Remote,
    }
}

fn side_label(side: PaneSide) -> &'static str {
    match side {
        PaneSide::Local => S::LOCAL,
        PaneSide::Remote => S::REMOTE,
    }
}

fn icon_for_file(name: &str) -> IconName {
    let lower = name.to_lowercase();
    if lower.ends_with(".rs")
        || lower.ends_with(".py")
        || lower.ends_with(".js")
        || lower.ends_with(".ts")
        || lower.ends_with(".sh")
        || lower.ends_with(".toml")
        || lower.ends_with(".json")
        || lower.ends_with(".yml")
        || lower.ends_with(".yaml")
    {
        IconName::FileCode
    } else if lower.ends_with(".zip")
        || lower.ends_with(".gz")
        || lower.ends_with(".tar")
        || lower.ends_with(".7z")
        || lower.ends_with(".xz")
    {
        IconName::FileArchive
    } else if lower.ends_with(".md")
        || lower.ends_with(".txt")
        || lower.ends_with(".log")
        || lower.ends_with(".conf")
    {
        IconName::FileText
    } else {
        IconName::File
    }
}

/// 构建面包屑：(显示名, 目标路径)。
fn build_crumbs(side: PaneSide, cwd: &str) -> Vec<(String, String)> {
    match side {
        PaneSide::Local => {
            let path = Path::new(cwd);
            let mut crumbs: Vec<(String, String)> = Vec::new();
            let mut current = PathBuf::new();
            for comp in path.components() {
                current.push(comp.as_os_str());
                let label = match comp {
                    std::path::Component::RootDir => {
                        if cfg!(windows) {
                            current.to_string_lossy().to_string()
                        } else {
                            "/".into()
                        }
                    }
                    std::path::Component::Prefix(_) => current.to_string_lossy().to_string(),
                    _ => comp.as_os_str().to_string_lossy().to_string(),
                };
                crumbs.push((label, current.to_string_lossy().to_string()));
            }
            if crumbs.is_empty() {
                crumbs.push((cwd.to_string(), cwd.to_string()));
            }
            crumbs
        }
        PaneSide::Remote => {
            let norm = normalize_remote(cwd);
            let mut crumbs = vec![("/".to_string(), "/".to_string())];
            let mut current = String::new();
            for part in norm.split('/').filter(|p| !p.is_empty()) {
                current.push('/');
                current.push_str(part);
                crumbs.push((part.to_string(), current.clone()));
            }
            crumbs
        }
    }
}

fn collect_local_files(root: &Path, prefix: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    collect_local_files_inner(root, prefix, &mut out, 0);
    out
}

fn collect_local_files_inner(
    root: &Path,
    prefix: &str,
    out: &mut Vec<(String, u64)>,
    depth: usize,
) {
    if depth > 8 || out.len() > 200 {
        return;
    }
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = format!("{prefix}/{name}");
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect_local_files_inner(&entry.path(), &rel, out, depth + 1);
        } else {
            out.push((rel, meta.len()));
        }
    }
}

impl Focusable for SftpView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SftpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_cwd_sync {
            self.pending_cwd_sync = false;
            let cwd = self.remote.cwd.clone();
            let input = self.remote.path_input.clone();
            input.update(cx, |state, cx| state.set_value(cwd, window, cx));
        }
        let theme = cx.theme().clone();
        let title = self.title.clone();
        let address_line = format!(
            "{}@{}:{}",
            if self.username.is_empty() {
                "user"
            } else {
                &self.username
            },
            self.address,
            self.port
        );
        let demo = self.demo;
        let sync_browse = self.sync_browse;
        let backup_enabled = self.backup_enabled;
        let verify_enabled = self.verify_enabled;
        let sync_bg = if sync_browse {
            theme.accent
        } else {
            theme.muted.opacity(0.55)
        };
        let sync_fg = if sync_browse {
            theme.accent_foreground
        } else {
            theme.muted_foreground
        };
        let backup_bg = if backup_enabled {
            theme
                .primary
                .opacity(if theme.is_dark() { 0.28 } else { 0.12 })
        } else {
            theme.muted.opacity(0.55)
        };
        let backup_fg = if backup_enabled {
            theme.primary
        } else {
            theme.muted_foreground
        };
        let verify_bg = if verify_enabled {
            theme
                .primary
                .opacity(if theme.is_dark() { 0.28 } else { 0.12 })
        } else {
            theme.muted.opacity(0.55)
        };
        let verify_fg = if verify_enabled {
            theme.primary
        } else {
            theme.muted_foreground
        };

        // 顶部会话信息条
        let top = div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(44.))
            .px(px(16.))
            .flex_shrink_0()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(px(8.))
                    .bg(theme.accent)
                    .child(icon(IconName::FolderSync, 14., theme.accent_foreground)),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(format!("SFTP · {title}")),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.muted_foreground)
                    .child(address_line),
            )
            .child(if demo {
                pill(S::DEMO_SESSION, theme.accent, theme.accent_foreground)
            } else if self.real_connected {
                pill(S::CONNECTED_TO, theme.success.opacity(0.14), theme.success)
            } else if self.real_connecting {
                pill("正在连接…", theme.warning.opacity(0.16), theme.warning)
            } else {
                pill("未连接", theme.danger.opacity(0.14), theme.danger)
            })
            .child(div().flex_1())
            .child(
                div()
                    .id("sftp-toggle-sync")
                    .h_flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(sync_bg)
                    .hover(move |s| s.opacity(0.9))
                    .child(icon(IconName::Link2, 13., sync_fg))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(sync_fg)
                            .child("同步浏览"),
                    )
                    .child(switch_track(("sftp-sync-switch", 0u64), sync_browse, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sync_browse(cx))),
            )
            .child(
                div()
                    .id("sftp-toggle-backup")
                    .h_flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(backup_bg)
                    .hover(move |s| s.opacity(0.9))
                    .child(icon(IconName::ShieldCheck, 13., backup_fg))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(backup_fg)
                            .child("传输备份"),
                    )
                    .child(switch_track(
                        ("sftp-backup-switch", 0u64),
                        backup_enabled,
                        cx,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_backup(cx))),
            )
            .child(
                div()
                    .id("sftp-toggle-verify")
                    .h_flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(verify_bg)
                    .hover(move |s| s.opacity(0.9))
                    .child(icon(IconName::Check, 13., verify_fg))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(verify_fg)
                            .child(S::VERIFY_TOGGLE),
                    )
                    .child(switch_track(
                        ("sftp-verify-switch", 0u64),
                        verify_enabled,
                        cx,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_verify(cx))),
            );

        let local_pane = self.render_pane(PaneSide::Local, window, cx);
        let remote_pane = self.render_pane(PaneSide::Remote, window, cx);

        let local_has_sel = self.local.has_selection();
        let remote_has_sel = self.remote.has_selection();
        let running = self
            .transfers
            .iter()
            .filter(|t| matches!(t.status, TransferStatus::Running))
            .count();

        let mid_upload_bg = if local_has_sel {
            theme.primary
        } else {
            theme.muted
        };
        let mid_upload_fg = if local_has_sel {
            theme.primary_foreground
        } else {
            theme.muted_foreground
        };
        let mid_download_bg = if remote_has_sel {
            theme.popover
        } else {
            theme.muted
        };
        let mid_download_fg = if remote_has_sel {
            theme.primary
        } else {
            theme.muted_foreground
        };
        let mid_border = theme.border;

        let mid = div()
            .v_flex()
            .w(px(56.))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(theme.background)
            .border_l_1()
            .border_r_1()
            .border_color(mid_border)
            .child(
                div()
                    .id("sftp-upload")
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .rounded(px(10.))
                            .bg(mid_upload_bg)
                            .cursor_pointer()
                            .hover(move |s| {
                                if local_has_sel {
                                    s.opacity(0.9)
                                } else {
                                    s.opacity(0.7)
                                }
                            })
                            .child(icon(IconName::ArrowRight, 17., mid_upload_fg)),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.muted_foreground)
                            .child("上传"),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.start_upload(cx))),
            )
            .child(
                div()
                    .id("sftp-download")
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(mid_download_bg)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.85))
                            .child(icon(IconName::ArrowLeft, 17., mid_download_fg)),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.muted_foreground)
                            .child("下载"),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.start_download(cx))),
            )
            .when(running > 0, |s| {
                s.child(
                    div()
                        .text_size(px(10.))
                        .text_color(theme.primary)
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{running} 传输中")),
                )
            });

        let panes = div()
            .h_flex()
            .items_stretch()
            .flex_1()
            .min_h_0()
            .gap(px(0.))
            .child(local_pane)
            .child(mid)
            .child(remote_pane);

        let queue = self.render_queue(cx);
        let context_menu = self.render_context_menu(cx);
        let dialog = self.render_dialog(cx);
        let root_bounds = self.root_bounds.clone();

        div()
            .id("sftp-root")
            .v_flex()
            .relative()
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .track_focus(&self.focus_handle)
            .on_prepaint(move |bounds, _, _| root_bounds.set(bounds))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.upload_external_paths(paths.paths().to_vec(), cx);
            }))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.on_key_down(ev, window, cx);
            }))
            .child(top)
            .child(panes)
            .child(queue)
            .children(context_menu)
            .children(dialog)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ChecksumAlgorithm, FileRow, LocalChecksumInput, PaneSide, PaneSort, SortColumn,
        SortDirection, checksum_local_files, classify_editor_bytes, collect_local_folder_inputs,
        finalize_checksum_results, pane_is_root, remap_selection_by_name, resolve_sort_click,
        sort_file_rows, text_language_for,
    };
    use lilac_sftp::ChecksumHasher;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    fn test_row(name: &str, is_dir: bool, size: u64, modified: Option<i64>) -> FileRow {
        FileRow {
            name: name.to_string(),
            is_dir,
            is_symlink: false,
            size,
            modified,
            type_label: if is_dir {
                "文件夹".into()
            } else {
                "文件".into()
            },
        }
    }

    #[test]
    fn pane_root_detection_hides_parent_row_at_root() {
        assert!(pane_is_root(PaneSide::Remote, "/"));
        assert!(!pane_is_root(PaneSide::Remote, "/home"));
        assert!(!pane_is_root(PaneSide::Remote, "/home/lilac"));
        #[cfg(unix)]
        {
            assert!(pane_is_root(PaneSide::Local, "/"));
            assert!(!pane_is_root(PaneSide::Local, "/home/lilac"));
        }
    }

    fn sorted_names(rows: &[FileRow]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn sort_click_toggles_direction_and_switches_column() {
        let initial = PaneSort::default();
        assert_eq!(
            resolve_sort_click(initial, SortColumn::Name),
            PaneSort {
                column: SortColumn::Name,
                direction: SortDirection::Desc,
            }
        );
        assert_eq!(
            resolve_sort_click(
                PaneSort {
                    column: SortColumn::Name,
                    direction: SortDirection::Desc,
                },
                SortColumn::Size,
            ),
            PaneSort {
                column: SortColumn::Size,
                direction: SortDirection::Asc,
            }
        );
    }

    #[test]
    fn file_rows_sort_by_each_column_with_folders_first() {
        let base = || {
            vec![
                test_row("b.txt", false, 20, Some(200)),
                test_row("a_dir", true, 0, Some(300)),
                test_row("a.md", false, 10, Some(100)),
                test_row("z_dir", true, 0, Some(50)),
                test_row("c.txt", false, 30, None),
            ]
        };

        // 名称升序：文件夹在前，组内按名称。
        let mut rows = base();
        sort_file_rows(
            &mut rows,
            PaneSort {
                column: SortColumn::Name,
                direction: SortDirection::Asc,
            },
        );
        assert_eq!(
            sorted_names(&rows),
            vec!["a_dir", "z_dir", "a.md", "b.txt", "c.txt"]
        );

        // 大小降序：文件夹仍在最前，文件按大小从大到小。
        let mut rows = base();
        sort_file_rows(
            &mut rows,
            PaneSort {
                column: SortColumn::Size,
                direction: SortDirection::Desc,
            },
        );
        assert_eq!(
            sorted_names(&rows),
            vec!["a_dir", "z_dir", "c.txt", "b.txt", "a.md"]
        );

        // 修改时间升序：无时间戳排最前，然后按时间。
        let mut rows = base();
        sort_file_rows(
            &mut rows,
            PaneSort {
                column: SortColumn::Modified,
                direction: SortDirection::Asc,
            },
        );
        assert_eq!(
            sorted_names(&rows),
            vec!["z_dir", "a_dir", "c.txt", "a.md", "b.txt"]
        );

        // 类型（扩展名）升序：无扩展名在前，然后按扩展名字母序（md < txt）。
        let mut rows = base();
        sort_file_rows(
            &mut rows,
            PaneSort {
                column: SortColumn::Type,
                direction: SortDirection::Asc,
            },
        );
        assert_eq!(
            sorted_names(&rows),
            vec!["a_dir", "z_dir", "a.md", "b.txt", "c.txt"]
        );
    }

    #[test]
    fn language_detection_any_file_opens_in_editor() {
        // 语言判定仅决定高亮着色：未知/无扩展名回退纯文本，但仍可打开编辑。
        assert_eq!(text_language_for("main.rs"), Some("rust"));
        assert_eq!(text_language_for("deploy.sh"), Some("bash"));
        assert_eq!(text_language_for("data.json"), Some("json"));
        assert_eq!(text_language_for("readme.md"), Some("markdown"));
        assert_eq!(text_language_for("app.TOML"), Some("toml"));
        assert_eq!(text_language_for("x.bin"), None);
        assert_eq!(text_language_for("Makefile"), None);
        assert_eq!(text_language_for(".bashrc"), None);

        // 任意文件名的内容都经分类器决定可编辑/只读预览（详见编辑器窗口测试）。
        assert!(classify_editor_bytes(b"hello\nworld", false).editable);
        assert!(classify_editor_bytes(&[0x89, b'P', b'N', b'G'], false).binary);
    }

    #[test]
    fn selection_remaps_by_name_after_sorting() {
        let mut rows = vec![
            test_row("b.txt", false, 20, Some(200)),
            test_row("a.md", false, 10, Some(100)),
            test_row("c.txt", false, 30, Some(300)),
        ];
        let selected_names: BTreeSet<String> = ["c.txt".to_string()].into_iter().collect();
        sort_file_rows(
            &mut rows,
            PaneSort {
                column: SortColumn::Name,
                direction: SortDirection::Asc,
            },
        );
        assert_eq!(sorted_names(&rows), vec!["a.md", "b.txt", "c.txt"]);
        let (selected, anchor) = remap_selection_by_name(&rows, &selected_names, Some("c.txt"));
        assert_eq!(selected, BTreeSet::from([2]));
        assert_eq!(anchor, Some(2));
    }

    #[test]
    fn local_checksum_files_known_vectors_and_errors() {
        let dir = std::env::temp_dir().join(crate::runtime::next_id("lilac-checksum-test"));
        std::fs::create_dir_all(&dir).unwrap();
        let abc = dir.join("abc.txt");
        std::fs::write(&abc, b"abc").unwrap();
        let missing = dir.join("missing.txt");

        let input = |name: &str, path: PathBuf| LocalChecksumInput {
            name: name.to_string(),
            path,
            folder: None,
        };
        let md5 = checksum_local_files(
            vec![input("abc.txt", abc.clone()), input("missing.txt", missing)],
            ChecksumAlgorithm::Md5,
        );
        assert_eq!(md5.len(), 2);
        assert_eq!(
            md5[0].digest.as_deref(),
            Some("900150983cd24fb0d6963f7d28e17f72")
        );
        assert_eq!(md5[0].size, Some(3));
        assert!(md5[0].error.is_none());
        assert!(md5[1].digest.is_none());
        assert!(md5[1].error.as_deref().unwrap().contains("无法打开文件"));

        let sha1 = checksum_local_files(vec![input("abc", abc.clone())], ChecksumAlgorithm::Sha1);
        assert_eq!(
            sha1[0].digest.as_deref(),
            Some("a9993e364706816aba3e25717850c26c9cd0d89d")
        );
        let sha256 = checksum_local_files(vec![input("abc", abc)], ChecksumAlgorithm::Sha256);
        assert_eq!(
            sha256[0].digest.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_folder_checksum_collects_recursively_and_builds_summary() {
        let dir = std::env::temp_dir().join(crate::runtime::next_id("lilac-checksum-folder-test"));
        let folder = dir.join("my folder");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::write(folder.join("a.txt"), b"abc").unwrap();
        std::fs::write(folder.join("sub").join("b.txt"), b"xyz").unwrap();

        let mut inputs = Vec::new();
        collect_local_folder_inputs(&folder, "my folder", &mut inputs).unwrap();
        assert_eq!(inputs.len(), 2);
        assert!(inputs.iter().any(|i| i.name == "my folder/a.txt"));
        assert!(inputs.iter().any(|i| i.name == "my folder/sub/b.txt"));
        assert!(
            inputs
                .iter()
                .all(|i| i.folder.as_deref() == Some("my folder"))
        );

        let raw = checksum_local_files(inputs, ChecksumAlgorithm::Sha256);
        let results = finalize_checksum_results(ChecksumAlgorithm::Sha256, raw);
        assert_eq!(results.len(), 3);
        assert!(results[0].folder_summary);
        assert_eq!(results[0].name, "my folder · 目录汇总");
        assert_eq!(results[0].size, Some(6));

        let mut expected = ChecksumHasher::new(ChecksumAlgorithm::Sha256);
        for (digest, rel) in [
            (
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                "a.txt",
            ),
            (
                "3608bca1e44ea6c4d268eb6db02260269892c0b42b86bbf1e77a6fa16c3c9282",
                "sub/b.txt",
            ),
        ] {
            expected.update(format!("{digest}  {rel}\n").as_bytes());
        }
        assert_eq!(
            results[0].digest.as_deref(),
            Some(expected.finalize_hex().as_str())
        );
        let file_names: Vec<&str> = results[1..].iter().map(|r| r.name.as_str()).collect();
        assert_eq!(file_names, vec!["my folder/a.txt", "my folder/sub/b.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
