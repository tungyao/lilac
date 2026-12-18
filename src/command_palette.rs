//! 命令面板（`Ctrl+K`）：模糊搜索标签页、已保存主机、目录书签与常用命令，
//! 回车或点击直接执行。项目构建与过滤是纯逻辑（可单测），执行动作由
//! `LilacApp::run_palette_action` 完成。

use crate::app::{LilacApp, TabKind};
use crate::bookmarks::{BookmarkSide, DirectoryBookmark};
use crate::strings::{self, palette as P};
use gpui_kit::assets::IconName;
use gpui_kit::*;

/// 命令面板条目执行后要做的事（由 App 层统一执行，携带 Window 上下文）。
#[derive(Clone, Debug, PartialEq)]
pub enum PaletteAction {
    /// 切换到第 n 个标签页。
    SwitchTab(usize),
    /// 打开已保存主机的终端/SFTP。
    OpenTerminal(String),
    OpenSftp(String),
    /// 跳转到目录书签（App 负责激活合适标签页再跳转，必要时先打开 SFTP）。
    JumpBookmark(String),
    /// 对当前 SFTP 标签页的当前本地/远程目录加入或移除书签。
    BookmarkCurrent {
        side: BookmarkSide,
        add: bool,
    },
    NewHost,
    NewCredential,
    NewForward,
    QuickConnect,
    OpenWelcome,
    OpenSettings,
    OpenSyncRecords,
    ToggleTheme,
    CloseActiveTab,
    LockVault,
}

/// 命令面板中的一条候选项。
#[derive(Clone, Debug)]
pub struct PaletteItem {
    pub title: String,
    pub subtitle: String,
    /// 额外的搜索关键词（分组名、地址、路径等拼进 haystack）。
    pub keywords: String,
    pub icon: IconName,
    pub group: &'static str,
    pub action: PaletteAction,
}

impl PaletteItem {
    fn haystack(&self) -> String {
        format!(
            "{} {} {} {}",
            self.title, self.subtitle, self.keywords, self.group
        )
        .to_lowercase()
    }
}

/// 子序列模糊匹配：查询的每个字符按序出现在 haystack 中（大小写不敏感，
/// 对中文与拼音无要求，适合短查询）。
pub fn subsequence_match(haystack: &str, query: &str) -> bool {
    let haystack = haystack.to_lowercase();
    let query_owned = query.to_lowercase();
    let query = query_owned.as_str();
    let mut rest = haystack.chars();
    'outer: for qc in query.chars() {
        for hc in rest.by_ref() {
            if hc == qc {
                continue 'outer;
            }
        }
        return false;
    }
    true
}

/// 多词查询：每个词都必须能子序列命中条目文本。
pub fn palette_item_matches(item: &PaletteItem, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let haystack = item.haystack();
    query
        .split_whitespace()
        .all(|word| subsequence_match(&haystack, word))
}

/// 按查询过滤条目（保持构建顺序；空查询返回全部）。
pub fn filter_palette_items<'a>(items: &'a [PaletteItem], query: &str) -> Vec<&'a PaletteItem> {
    items
        .iter()
        .filter(|item| palette_item_matches(item, query))
        .collect()
}

fn bookmark_item(bookmark: &DirectoryBookmark) -> PaletteItem {
    let (icon, subtitle) = match bookmark.side {
        BookmarkSide::Local => (IconName::FolderOpen, format!("本地 · {}", bookmark.path)),
        BookmarkSide::Remote => (
            IconName::Folder,
            if bookmark.host_label.is_empty() {
                format!("远程 · {}", bookmark.path)
            } else {
                format!("远程 · {} · {}", bookmark.host_label, bookmark.path)
            },
        ),
    };
    PaletteItem {
        title: bookmark.name.clone(),
        subtitle,
        keywords: bookmark.path.clone(),
        icon,
        group: P::GROUP_BOOKMARKS,
        action: PaletteAction::JumpBookmark(bookmark.id.clone()),
    }
}

/// 构建命令面板的全部候选项：标签页 → 主机（终端/SFTP）→ 目录书签 → 命令。
pub fn build_palette_items(app: &LilacApp, cx: &App) -> Vec<PaletteItem> {
    let mut items = Vec::new();

    // 标签页
    for (index, tab) in app.tabs.iter().enumerate() {
        let (icon, title, subtitle) = match &tab.kind {
            TabKind::Welcome => (
                IconName::House,
                strings::tabs::WELCOME.to_string(),
                String::new(),
            ),
            TabKind::Terminal(term_id) => {
                let term = app.terminals.iter().find(|t| &t.id == term_id);
                let title = term
                    .map(|t| t.title.clone())
                    .unwrap_or_else(|| strings::tabs::TERMINAL.to_string());
                let subtitle = term.map_or_else(String::new, |t| {
                    format!("终端 · {}@{}:{}", t.username, t.address, t.port)
                });
                (IconName::Terminal, title, subtitle)
            }
            TabKind::Sftp(view) => {
                let snap = view.read(cx);
                (
                    IconName::Folder,
                    snap.tab_title(),
                    format!("SFTP · {}@{}:{}", snap.username, snap.address, snap.port),
                )
            }
            TabKind::Settings => (
                IconName::Settings,
                strings::tabs::SETTINGS.to_string(),
                String::new(),
            ),
        };
        items.push(PaletteItem {
            keywords: title.clone(),
            title,
            subtitle,
            icon,
            group: P::GROUP_TABS,
            action: PaletteAction::SwitchTab(index),
        });
    }

    // 已保存主机：每台主机提供「打开终端」与「打开 SFTP」两条。
    for host in &app.hosts {
        let title = host.display_name();
        let subtitle = host.user_at_address();
        let mut keywords = format!("{} {} {} {}", title, subtitle, host.address, host.username);
        if !host.group.trim().is_empty() {
            keywords.push_str(" ");
            keywords.push_str(&host.group);
        }
        items.push(PaletteItem {
            title: title.clone(),
            subtitle: subtitle.clone(),
            keywords: keywords.clone(),
            icon: IconName::Terminal,
            group: P::GROUP_HOSTS,
            action: PaletteAction::OpenTerminal(host.id.clone()),
        });
        items.push(PaletteItem {
            title: format!("{} · SFTP", title),
            subtitle,
            keywords,
            icon: IconName::Folder,
            group: P::GROUP_HOSTS,
            action: PaletteAction::OpenSftp(host.id.clone()),
        });
    }

    // 目录书签
    for bookmark in &app.bookmarks {
        items.push(bookmark_item(bookmark));
    }

    // 当前 SFTP 标签页的书签快捷命令（加入/移除当前目录）夹在书签组之后、命令组之前，
    // 归入书签分组显示。
    if let Some(view) = app.active_sftp_view() {
        let snap = view.read(cx);
        for side in [BookmarkSide::Local, BookmarkSide::Remote] {
            let is_current = snap.current_bookmark_id(side).is_some();
            let (title, subtitle) = match (side, is_current) {
                (BookmarkSide::Local, false) => (
                    P::ADD_LOCAL_BOOKMARK.to_string(),
                    snap.local_cwd().to_string(),
                ),
                (BookmarkSide::Local, true) => (
                    P::REMOVE_LOCAL_BOOKMARK.to_string(),
                    snap.local_cwd().to_string(),
                ),
                (BookmarkSide::Remote, false) => (
                    P::ADD_REMOTE_BOOKMARK.to_string(),
                    snap.remote_cwd().to_string(),
                ),
                (BookmarkSide::Remote, true) => (
                    P::REMOVE_REMOTE_BOOKMARK.to_string(),
                    snap.remote_cwd().to_string(),
                ),
            };
            items.push(PaletteItem {
                title,
                subtitle,
                keywords: String::new(),
                icon: if is_current {
                    IconName::X
                } else {
                    IconName::Plus
                },
                group: P::GROUP_BOOKMARKS,
                action: PaletteAction::BookmarkCurrent {
                    side,
                    add: !is_current,
                },
            });
        }
    }

    // 常用命令
    fn action_item(
        title: &'static str,
        subtitle: &'static str,
        keywords: &'static str,
        icon: IconName,
        action: PaletteAction,
    ) -> PaletteItem {
        PaletteItem {
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            keywords: keywords.to_string(),
            icon,
            group: P::GROUP_ACTIONS,
            action,
        }
    }
    let actions: Vec<PaletteItem> = vec![
        action_item(
            P::NEW_HOST,
            "Ctrl+Shift+N",
            "新建 主机 new host",
            IconName::Server,
            PaletteAction::NewHost,
        ),
        action_item(
            P::QUICK_CONNECT,
            "Ctrl+P",
            "快速 连接 quick connect",
            IconName::Zap,
            PaletteAction::QuickConnect,
        ),
        action_item(
            P::NEW_CREDENTIAL,
            "",
            "新建 凭据 credential key password",
            IconName::KeyRound,
            PaletteAction::NewCredential,
        ),
        action_item(
            P::NEW_FORWARD,
            "",
            "新建 转发 forward port",
            IconName::ArrowLeftRight,
            PaletteAction::NewForward,
        ),
        action_item(
            P::OPEN_SYNC_RECORDS,
            "",
            "同步 记录 备份 sync records",
            IconName::DatabaseBackup,
            PaletteAction::OpenSyncRecords,
        ),
        action_item(
            P::OPEN_WELCOME,
            "",
            "欢迎 welcome 首页",
            IconName::House,
            PaletteAction::OpenWelcome,
        ),
        action_item(
            P::OPEN_SETTINGS,
            "",
            "设置 settings 偏好",
            IconName::Settings,
            PaletteAction::OpenSettings,
        ),
        action_item(
            P::TOGGLE_THEME,
            "",
            "主题 深色 浅色 theme dark light",
            IconName::Moon,
            PaletteAction::ToggleTheme,
        ),
        action_item(
            P::CLOSE_TAB,
            "Ctrl+Shift+W",
            "关闭 标签页 close tab",
            IconName::X,
            PaletteAction::CloseActiveTab,
        ),
        action_item(
            P::LOCK_VAULT,
            "Ctrl+Shift+L",
            "锁定 保险库 lock vault",
            IconName::Lock,
            PaletteAction::LockVault,
        ),
    ];
    items.extend(actions);
    items
}

#[cfg(test)]
mod tests {
    // 注意：不能用 `use super::*`——会把 gpui_kit::* 的 `test` 宏一同引入遮蔽内置 #[test]。
    use super::{
        PaletteAction, PaletteItem, filter_palette_items, palette_item_matches, subsequence_match,
    };
    use gpui_kit::assets::IconName;

    fn item(title: &str, subtitle: &str, group: &'static str) -> PaletteItem {
        PaletteItem {
            title: title.into(),
            subtitle: subtitle.into(),
            keywords: String::new(),
            icon: IconName::Terminal,
            group,
            action: PaletteAction::ToggleTheme,
        }
    }

    #[test]
    fn subsequence_and_multiword_matching() {
        assert!(subsequence_match("duphost", "dh"));
        assert!(subsequence_match("duphost", "DUP"));
        assert!(!subsequence_match("duphost", "hd"));
        assert!(subsequence_match("duphost", "")); // 空查询真空匹配（上层已单独处理空查询）
        let it = item("prod-web", "lilac@10.0.0.8:22", "主机");
        assert!(palette_item_matches(&it, ""));
        assert!(palette_item_matches(&it, "prod"));
        assert!(palette_item_matches(&it, "10.0 web"));
        assert!(palette_item_matches(&it, "LILAC@10"));
        assert!(!palette_item_matches(&it, "prod sftp"));
        assert!(!palette_item_matches(&it, "xyz"));
    }

    #[test]
    fn filter_keeps_order_and_empty_query_returns_all() {
        let items = vec![
            item("alpha", "one", "主机"),
            item("beta", "two", "主机"),
            item("alphabet", "three", "命令"),
        ];
        let all = filter_palette_items(&items, "  ");
        assert_eq!(all.len(), 3);
        let hits = filter_palette_items(&items, "alp");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "alpha");
        assert_eq!(hits[1].title, "alphabet");
        assert!(filter_palette_items(&items, "zzz").is_empty());
    }
}
