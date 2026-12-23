//! 会话恢复：把当前打开的终端 / SFTP 标签（及面板状态）保存到
//! `<data_dir>/session.json`，应用启动并解锁保险库后按原样重建。
//!
//! 只保存标签元数据（主机 id、地址、用户名、标题、目录、排序），
//! **不保存任何密码/凭据**：已保存主机的标签靠保险库自动重连；
//! 快速连接的终端恢复为已关闭标签（点「重连」重新输入密码），
//! 快速连接的 SFTP 恢复为未连接占位标签（点「重新连接」输入密码）。

use crate::sftp_view::SftpPaneSession;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct SessionState {
    /// 恢复后应激活的标签下标（含常驻欢迎页的完整标签序列）。
    pub active_tab: usize,
    pub tabs: Vec<SessionTab>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum SessionTab {
    Terminal(TerminalSession),
    Sftp(SftpSession),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TerminalSession {
    /// 已保存主机 id；`None` 为快速连接（恢复为已关闭标签）。
    pub host_id: Option<String>,
    pub title: String,
    pub username: String,
    pub address: String,
    pub port: u16,
    pub encoding: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SftpSession {
    pub host_id: Option<String>,
    pub title: String,
    pub username: String,
    pub address: String,
    pub port: u16,
    pub(crate) pane: SftpPaneSession,
}

pub fn session_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.json")
}

pub fn load_session(data_dir: &Path) -> Option<SessionState> {
    let text = std::fs::read_to_string(session_path(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 原子写会话文件（临时文件 + rename）；失败静默（恢复只是便利功能）。
pub fn save_session(data_dir: &Path, state: &SessionState) {
    let Ok(text) = serde_json::to_string_pretty(state) else {
        return;
    };
    let path = session_path(data_dir);
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp_view::{PaneSort, SortColumn, SortDirection};

    #[test]
    fn session_state_roundtrips_without_secrets() {
        let state = SessionState {
            active_tab: 2,
            tabs: vec![
                SessionTab::Terminal(TerminalSession {
                    host_id: Some("host-1".into()),
                    title: "prod".into(),
                    username: "lilac".into(),
                    address: "127.0.0.1".into(),
                    port: 2222,
                    encoding: "UTF-8".into(),
                }),
                SessionTab::Sftp(SftpSession {
                    host_id: None,
                    title: "lilac@127.0.0.1:2222".into(),
                    username: "lilac".into(),
                    address: "127.0.0.1".into(),
                    port: 2222,
                    pane: SftpPaneSession {
                        local_cwd: "/tmp".into(),
                        remote_cwd: "/home/lilac".into(),
                        local_sort: PaneSort {
                            column: SortColumn::Size,
                            direction: SortDirection::Desc,
                        },
                        remote_sort: PaneSort::default(),
                        show_hidden: true,
                        local_show_hidden: Some(true),
                        remote_show_hidden: Some(false),
                        sync_browse: false,
                        backup_enabled: true,
                        verify_enabled: true,
                    },
                }),
            ],
        };
        let dir = std::env::temp_dir().join(crate::runtime::next_id("lilac-session-test"));
        std::fs::create_dir_all(&dir).unwrap();
        save_session(&dir, &state);
        let loaded = load_session(&dir).expect("session should load");
        assert_eq!(loaded.active_tab, 2);
        assert_eq!(loaded.tabs.len(), 2);
        match &loaded.tabs[1] {
            SessionTab::Sftp(s) => {
                assert_eq!(s.pane.remote_sort.column, SortColumn::Name);
                assert_eq!(s.pane.local_sort.direction, SortDirection::Desc);
                assert!(s.pane.show_hidden);
                assert_eq!(s.pane.local_show_hidden, Some(true));
                assert_eq!(s.pane.remote_show_hidden, Some(false));
                assert!(s.pane.local_hidden_visible());
                assert!(!s.pane.remote_hidden_visible());
            }
            _ => panic!("expected sftp tab"),
        }
        // 文件内容不含密码类字段。
        let text = std::fs::read_to_string(session_path(&dir)).unwrap();
        assert!(!text.contains("password"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
