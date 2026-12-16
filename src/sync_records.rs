//! 传输备份与同步记录。
//!
//! 每次通过 SFTP 上传 / 下载前，若开启了「传输备份」，会在覆盖目标文件之前先把
//! 目标端已存在的文件备份到本地 `<data_dir>/sync-records/records/<record_id>/`
//! 下，并把本次传输涉及的文件、方向、主机、原始目标路径写入
//! `<data_dir>/sync-records/index.json`。用户可在「同步记录」窗口查看历史记录，
//! 并把任意备份文件（或整条记录）恢复到原始目标位置。
//!
//! 本模块不依赖 UI：`sftp_backend` 工作线程负责在传输前写备份与记录，`app` 负责
//! 恢复本地备份与调度远程恢复，`sync_records_view` 负责展示。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// 传输方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncDirection {
    Upload,
    Download,
}

impl SyncDirection {
    pub fn label(self) -> &'static str {
        match self {
            SyncDirection::Upload => "上传",
            SyncDirection::Download => "下载",
        }
    }

    pub fn icon_is_upload(self) -> bool {
        matches!(self, SyncDirection::Upload)
    }
}

/// 一条同步记录中的单个文件。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncRecordFile {
    /// 传输显示名称（目录内文件为相对路径）。
    pub name: String,
    /// 源路径（本地路径或远端 POSIX 路径）。
    #[serde(default)]
    pub source: String,
    /// 原始目标路径：上传为远端路径，下载为本地绝对路径。
    pub target: String,
    /// 源文件大小。
    #[serde(default)]
    pub size: u64,
    /// 传输前目标已存在且已成功备份时为 `true`。
    #[serde(default)]
    pub backed_up: bool,
    /// 备份文件相对于记录目录的路径。
    #[serde(default)]
    pub backup_rel: Option<String>,
    /// 备份文件大小。
    #[serde(default)]
    pub backup_size: Option<u64>,
    /// 已恢复到目标位置的时间戳（毫秒）。
    #[serde(default)]
    pub restored_at: Option<i64>,
}

impl SyncRecordFile {
    pub fn restored(&self) -> bool {
        self.restored_at.is_some()
    }

    pub fn size_label_bytes(&self) -> u64 {
        self.backup_size.unwrap_or(self.size)
    }
}

/// 一次传输（一个批次）的同步记录。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncRecord {
    pub id: String,
    /// 创建时间戳（毫秒）。
    pub created_at: i64,
    pub direction: SyncDirection,
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub host_label: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    /// 操作发生时的远端目录。
    #[serde(default)]
    pub remote_dir: String,
    /// 操作发生时的本地目录。
    #[serde(default)]
    pub local_dir: String,
    #[serde(default)]
    pub files: Vec<SyncRecordFile>,
    /// 所有备份文件的总字节数。
    #[serde(default)]
    pub backup_bytes: u64,
    /// 整条记录的全部备份都恢复完成的时间戳。
    #[serde(default)]
    pub restored_at: Option<i64>,
}

impl SyncRecord {
    pub fn backed_up_count(&self) -> usize {
        self.files.iter().filter(|f| f.backed_up).count()
    }

    pub fn total_files(&self) -> usize {
        self.files.len()
    }

    /// 尚未恢复的备份文件索引。
    pub fn pending_restore_indices(&self) -> Vec<usize> {
        self.files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.backed_up && f.restored_at.is_none())
            .map(|(i, _)| i)
            .collect()
    }

    /// 是否所有备份文件都已恢复（无备份记录返回 false）。
    pub fn all_restored(&self) -> bool {
        let count = self.backed_up_count();
        count > 0
            && self
                .files
                .iter()
                .all(|f| !f.backed_up || f.restored_at.is_some())
    }

    pub fn host_display(&self) -> String {
        let name = self.host_label.trim();
        let target = if self.username.trim().is_empty() {
            format!("{}:{}", self.address, self.port)
        } else {
            format!("{}@{}:{}", self.username, self.address, self.port)
        };
        if name.is_empty() || name == self.address || name == target {
            target
        } else {
            format!("{name}（{target}）")
        }
    }
}

/// 持久化的同步记录索引。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncIndex {
    #[serde(default = "default_index_version")]
    pub version: u32,
    #[serde(default)]
    pub records: Vec<SyncRecord>,
}

fn default_index_version() -> u32 {
    1
}

impl Default for SyncIndex {
    fn default() -> Self {
        Self {
            version: default_index_version(),
            records: Vec::new(),
        }
    }
}

/// 当前 SFTP 会话的元信息：用于创建同步记录及远程恢复。
#[derive(Clone, Debug)]
pub struct SyncSessionMeta {
    pub data_dir: PathBuf,
    pub host_id: Option<String>,
    pub host_label: String,
    pub address: String,
    pub port: u16,
    pub username: String,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn sync_root(data_dir: &Path) -> PathBuf {
    data_dir.join("sync-records")
}

pub fn index_path(data_dir: &Path) -> PathBuf {
    sync_root(data_dir).join("index.json")
}

pub fn records_root(data_dir: &Path) -> PathBuf {
    sync_root(data_dir).join("records")
}

pub fn record_dir(data_dir: &Path, record_id: &str) -> PathBuf {
    records_root(data_dir).join(record_id)
}

/// 备份文件的绝对路径。
pub fn backup_abs_path(
    data_dir: &Path,
    record: &SyncRecord,
    file: &SyncRecordFile,
) -> Option<PathBuf> {
    let rel = file.backup_rel.as_ref()?;
    if rel.is_empty() {
        return None;
    }
    Some(record_dir(data_dir, &record.id).join(rel))
}

fn index_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn with_index_lock<R>(f: impl FnOnce() -> R) -> R {
    let guard = index_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let result = f();
    drop(guard);
    result
}

/// 给新记录生成唯一 id（时间戳 + 随机后缀）。
pub fn new_record_id() -> String {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("{}-{}", now_ms(), &suffix[..8])
}

/// 读取索引；文件不存在或损坏时返回空索引。
pub fn load_index(data_dir: &Path) -> SyncIndex {
    let path = index_path(data_dir);
    let Ok(text) = fs::read_to_string(&path) else {
        return SyncIndex::default();
    };
    serde_json::from_str::<SyncIndex>(&text).unwrap_or_default()
}

/// 原子写入索引（先写临时文件再改名）。
pub fn save_index(data_dir: &Path, index: &SyncIndex) -> Result<(), String> {
    let root = sync_root(data_dir);
    fs::create_dir_all(&root).map_err(|e| format!("无法创建同步记录目录：{e}"))?;
    let body =
        serde_json::to_string_pretty(index).map_err(|e| format!("序列化同步记录失败：{e}"))?;
    let tmp = root.join("index.json.tmp");
    let target = index_path(data_dir);
    fs::write(&tmp, body).map_err(|e| format!("写入同步记录失败：{e}"))?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("保存同步记录失败：{e}")
    })
}

/// 将新记录插入到索引最前面。
pub fn append_record(data_dir: &Path, record: SyncRecord) -> Result<(), String> {
    with_index_lock(|| {
        let mut index = load_index(data_dir);
        index.records.retain(|r| r.id != record.id);
        index.records.insert(0, record);
        save_index(data_dir, &index)
    })
}

/// 更新一条已有记录并落盘。
pub fn update_record(
    data_dir: &Path,
    record_id: &str,
    f: impl FnOnce(&mut SyncRecord),
) -> Result<(), String> {
    with_index_lock(|| {
        let mut index = load_index(data_dir);
        let Some(record) = index.records.iter_mut().find(|r| r.id == record_id) else {
            return Err("同步记录不存在或已被删除。".into());
        };
        f(record);
        save_index(data_dir, &index)
    })
}

/// 标记某条记录中的某个备份文件已恢复，并同步整条记录的恢复状态。
pub fn mark_file_restored(
    data_dir: &Path,
    record_id: &str,
    file_index: usize,
) -> Result<(), String> {
    let now = now_ms();
    update_record(data_dir, record_id, |record| {
        if let Some(file) = record.files.get_mut(file_index) {
            file.restored_at = Some(now);
        }
        if record.all_restored() {
            record.restored_at = Some(now);
        }
    })
}

/// 删除一条同步记录及其备份目录。
pub fn remove_record(data_dir: &Path, record_id: &str) -> Result<(), String> {
    with_index_lock(|| -> Result<(), String> {
        let mut index = load_index(data_dir);
        let before = index.records.len();
        index.records.retain(|r| r.id != record_id);
        if index.records.len() != before {
            save_index(data_dir, &index)?;
        }
        Ok(())
    })?;
    let dir = record_dir(data_dir, record_id);
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    Ok(())
}

/// 将本地备份文件复制回原始目标路径（下载方向的恢复）。
pub fn restore_local_backup(
    data_dir: &Path,
    record: &SyncRecord,
    file: &SyncRecordFile,
) -> Result<(), String> {
    if !file.backed_up {
        return Err("该文件传输前没有已存在的目标文件，无需恢复。".into());
    }
    let backup = backup_abs_path(data_dir, record, file)
        .ok_or_else(|| "备份路径缺失，无法恢复。".to_string())?;
    if !backup.is_file() {
        return Err(format!("备份文件不存在：{}", backup.display()));
    }
    let target = PathBuf::from(&file.target);
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("无法创建目标目录：{e}"))?;
    }
    fs::copy(&backup, &target).map_err(|e| format!("恢复文件失败：{e}"))?;
    Ok(())
}

/// 清理所有已恢复记录对应的备份目录？保留数据，暂不自动清理。
pub fn total_stats(index: &SyncIndex) -> (usize, usize, u64) {
    let records = index.records.len();
    let backed_up_files: usize = index.records.iter().map(|r| r.backed_up_count()).sum();
    let bytes: u64 = index.records.iter().map(|r| r.backup_bytes).sum();
    (records, backed_up_files, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_data_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lilac-sync-records-test-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_record(data_dir: &Path) -> SyncRecord {
        let id = new_record_id();
        let backup_dir = record_dir(data_dir, &id).join("files/000");
        fs::create_dir_all(&backup_dir).unwrap();
        let backup_file = backup_dir.join("hello.txt");
        fs::write(&backup_file, b"old-content").unwrap();
        SyncRecord {
            id,
            created_at: now_ms(),
            direction: SyncDirection::Download,
            host_id: Some("h1".into()),
            host_label: "测试主机".into(),
            address: "127.0.0.1".into(),
            port: 2222,
            username: "lilac".into(),
            remote_dir: "/tmp".into(),
            local_dir: "/tmp/local".into(),
            files: vec![SyncRecordFile {
                name: "hello.txt".into(),
                source: "/tmp/hello.txt".into(),
                target: "/tmp/does-not-matter-hello.txt".into(),
                size: 11,
                backed_up: true,
                backup_rel: Some("files/000/hello.txt".into()),
                backup_size: Some(11),
                restored_at: None,
            }],
            backup_bytes: 11,
            restored_at: None,
        }
    }

    #[test]
    fn persist_append_update_and_remove() {
        let data_dir = temp_data_dir("persist");
        let record = sample_record(&data_dir);
        let id = record.id.clone();
        append_record(&data_dir, record).unwrap();
        let index = load_index(&data_dir);
        assert_eq!(index.records.len(), 1);
        assert_eq!(index.records[0].id, id);
        assert_eq!(index.records[0].backed_up_count(), 1);
        assert_eq!(index.records[0].pending_restore_indices(), vec![0]);
        assert_eq!(total_stats(&index), (1, 1, 11));

        mark_file_restored(&data_dir, &id, 0).unwrap();
        let index = load_index(&data_dir);
        assert!(index.records[0].files[0].restored());
        assert!(index.records[0].all_restored());
        assert!(index.records[0].restored_at.is_some());

        remove_record(&data_dir, &id).unwrap();
        assert!(load_index(&data_dir).records.is_empty());
        assert!(!record_dir(&data_dir, &id).exists());
        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn restore_local_copy() {
        let data_dir = temp_data_dir("restore");
        let record = sample_record(&data_dir);
        let target_dir = data_dir.join("target");
        fs::create_dir_all(&target_dir).unwrap();
        let target = target_dir.join("hello.txt");
        fs::write(&target, b"new-content").unwrap();
        let mut record = record;
        record.files[0].target = target.to_string_lossy().into_owned();
        let file = record.files[0].clone();
        restore_local_backup(&data_dir, &record, &file).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"old-content");
        let _ = fs::remove_dir_all(&data_dir);
    }
}
