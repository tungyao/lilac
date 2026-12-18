//! SFTP 目录书签：本地/远程目录的命名快捷方式。
//!
//! 持久化走加密保险库：整个列表以 JSON 形式存放在保险库逐字段加密的
//! 秘密槽（`owner_kind="app"`, `owner_id="directory_bookmarks"`,
//! `field="list"`，见 `backend::Store::bookmarks` / `save_bookmarks`），
//! 与密码同等加密强度，不另起明文文件。
//!
//! 远程书签按主机 id 归属（快速连接归属为标题），在对应主机的 SFTP
//! 标签页中一键跳转。列表由 `LilacApp` 持有并广播给所有 SFTP 视图。

use serde::{Deserialize, Serialize};
use std::path::Path;

/// 书签所属面板侧。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum BookmarkSide {
    #[default]
    Local,
    Remote,
}

impl BookmarkSide {
    pub fn label(self) -> &'static str {
        match self {
            BookmarkSide::Local => "本地",
            BookmarkSide::Remote => "远程",
        }
    }
}

/// 一个目录书签。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DirectoryBookmark {
    pub id: String,
    pub name: String,
    pub side: BookmarkSide,
    /// 本地绝对路径或远端绝对路径。
    pub path: String,
    /// 远程书签归属的已保存主机 id；快速连接为 `None`。
    #[serde(default)]
    pub host_id: Option<String>,
    /// 远程书签归属主机标题（快速连接靠标题匹配；已保存主机靠 id）。
    #[serde(default)]
    pub host_label: String,
}

impl DirectoryBookmark {
    pub fn new(
        name: String,
        side: BookmarkSide,
        path: String,
        host_id: Option<String>,
        host_label: String,
    ) -> Self {
        Self {
            id: crate::runtime::next_id("bm"),
            name,
            side,
            path,
            host_id,
            host_label,
        }
    }

    /// 远程书签是否归属给定的远端会话（按主机 id；快速连接按标题）。
    pub fn host_matches(&self, host_id: Option<&str>, host_label: &str) -> bool {
        if self.side != BookmarkSide::Remote {
            return false;
        }
        if self.host_id.is_some() || host_id.is_some() {
            self.host_id.as_deref() == host_id
        } else {
            self.host_label == host_label
        }
    }

    /// 该书签是否正对应某面板当前目录（头部星标填充态）。
    pub fn is_current_for(
        &self,
        side: BookmarkSide,
        cwd: &str,
        host_id: Option<&str>,
        host_label: &str,
    ) -> bool {
        if self.side != side || self.path != cwd {
            return false;
        }
        side == BookmarkSide::Local || self.host_matches(host_id, host_label)
    }

    /// 同一侧 + 同一主机 + 同一路径视为同一书签（去重键）。
    fn same_target(&self, other: &DirectoryBookmark) -> bool {
        self.side == other.side
            && self.path == other.path
            && self.host_id == other.host_id
            && self.host_label == other.host_label
    }
}

/// 插入书签；同目标已存在时更新名称并返回新 id，否则追加。返回是否新增。
pub fn upsert_bookmark(list: &mut Vec<DirectoryBookmark>, bookmark: DirectoryBookmark) -> bool {
    if let Some(existing) = list.iter_mut().find(|b| b.same_target(&bookmark)) {
        existing.name = bookmark.name;
        false
    } else {
        list.push(bookmark);
        true
    }
}

/// 按 id 删除书签，返回是否删掉。
pub fn remove_bookmark(list: &mut Vec<DirectoryBookmark>, id: &str) -> bool {
    let before = list.len();
    list.retain(|b| b.id != id);
    list.len() != before
}

/// 建议默认书签名：路径的最后一个组成部分；根目录回退到完整路径。
pub fn default_bookmark_name(path: &str, side: BookmarkSide) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let last = match side {
        BookmarkSide::Local => Path::new(path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned()),
        BookmarkSide::Remote => trimmed.rsplit('/').next().map(str::to_string),
    };
    match last {
        Some(name) if !name.is_empty() && name != "." && name != ".." => name,
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bm(name: &str, side: BookmarkSide, path: &str) -> DirectoryBookmark {
        DirectoryBookmark {
            id: format!("id-{name}"),
            name: name.into(),
            side,
            path: path.into(),
            host_id: (side == BookmarkSide::Remote).then(|| "host-1".into()),
            host_label: if side == BookmarkSide::Remote {
                "prod".into()
            } else {
                String::new()
            },
        }
    }

    #[test]
    fn bookmarks_serde_roundtrip_without_secret_fields() {
        // 列表整体序列化后存入保险库加密秘密槽；这里验证序列化形状不含凭据字段。
        let list = vec![
            bm("docs", BookmarkSide::Remote, "/var/www/docs"),
            bm("work", BookmarkSide::Local, "/home/user/work"),
        ];
        let text = serde_json::to_string(&list).unwrap();
        assert!(!text.contains("password"));
        assert!(!text.contains("private_key"));
        let loaded: Vec<DirectoryBookmark> = serde_json::from_str(&text).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].name, "docs");
        assert_eq!(loaded[0].side, BookmarkSide::Remote);
        assert_eq!(loaded[0].host_id.as_deref(), Some("host-1"));
        assert_eq!(loaded[1].path, "/home/user/work");
    }

    #[test]
    fn upsert_dedupes_by_target_and_remove_by_id() {
        let mut list = vec![bm("old", BookmarkSide::Remote, "/srv/a")];
        let inserted = upsert_bookmark(&mut list, bm("new", BookmarkSide::Remote, "/srv/a"));
        assert!(!inserted);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "new");
        assert!(upsert_bookmark(
            &mut list,
            bm("b", BookmarkSide::Local, "/srv/a")
        ));
        assert_eq!(list.len(), 2);
        // 去重更新保留已有 id（"id-old"），名称已更新为 "new"。
        assert_eq!(list[0].id, "id-old");
        assert!(remove_bookmark(&mut list, "id-old"));
        assert!(!remove_bookmark(&mut list, "id-missing"));
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn current_matching_by_side_host_and_path() {
        let remote = bm("r", BookmarkSide::Remote, "/srv/a");
        assert!(remote.is_current_for(BookmarkSide::Remote, "/srv/a", Some("host-1"), "x"));
        assert!(!remote.is_current_for(BookmarkSide::Remote, "/srv/a", Some("host-2"), "prod"));
        assert!(!remote.is_current_for(BookmarkSide::Remote, "/srv/b", Some("host-1"), "prod"));
        assert!(!remote.is_current_for(BookmarkSide::Local, "/srv/a", None, ""));
        let local = bm("l", BookmarkSide::Local, "/tmp/x");
        assert!(local.is_current_for(BookmarkSide::Local, "/tmp/x", None, ""));
        assert!(!local.is_current_for(BookmarkSide::Remote, "/tmp/x", Some("host-1"), "prod"));
        // 快速连接：无 host id 时按标题匹配。
        let mut quick = bm("q", BookmarkSide::Remote, "/home/u");
        quick.host_id = None;
        quick.host_label = "lilac@localhost:2222".into();
        assert!(quick.host_matches(None, "lilac@localhost:2222"));
        assert!(!quick.host_matches(None, "other"));
    }

    #[test]
    fn default_names_from_paths() {
        assert_eq!(
            default_bookmark_name("/var/www/docs", BookmarkSide::Remote),
            "docs"
        );
        assert_eq!(
            default_bookmark_name("/var/www/docs/", BookmarkSide::Remote),
            "docs"
        );
        assert_eq!(default_bookmark_name("/", BookmarkSide::Remote), "/");
        assert_eq!(
            default_bookmark_name("/home/u/work", BookmarkSide::Local),
            "work"
        );
    }
}
