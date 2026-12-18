//! 应用状态、业务动作与快捷键。
//!
//! 所有界面状态集中在 `LilacApp`；数据持久化走 `backend::Store`（`lilac-vault`
//! 加密保险库）；终端由 `terminal_pane`（`lilac-ssh` + `lilac-terminal-view`）提供，
//! SFTP 由 `sftp_view` / `sftp_backend`（`lilac-ssh` + `lilac-sftp`）提供。

use crate::backend::{Store, VaultInfo, resolve_data_dir};
use crate::bookmarks::{BookmarkSide, DirectoryBookmark};
use crate::command_palette::{
    PaletteAction, PaletteItem, build_palette_items, filter_palette_items,
};
use crate::dialogs::*;
use crate::dialogs_extra::*;
use crate::models::*;
use crate::session::{SessionState, SessionTab, SftpSession, TerminalSession};
use crate::sftp_backend::SftpWorkerCommand;
use crate::sftp_view::{SftpPaneSession, SftpSessionInfo, SftpView, SftpViewEvent};
use crate::ssh_backend::{self, PrepError, UiEvent};
use crate::strings::{sidebar, toasts, unlock as unlock_strings, welcome};
use crate::sync_records::{self, SyncDirection, SyncRecord, SyncSessionMeta};
use crate::sync_records_view::{SyncRecordsView, SyncRecordsViewEvent};
use crate::terminal_pane::{SessionCommand, TerminalStatus, TerminalTab};
use crate::theme::{self, ThemeKind};
use crate::toast::{Toast, ToastKind};
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use lilac_sftp::{FileState, TransferId, TransferView};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use zeroize::Zeroizing;

/// 侧栏当前面板。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarTab {
    Hosts,
    Credentials,
    Forwards,
}

impl SidebarTab {
    pub fn label(self) -> &'static str {
        match self {
            SidebarTab::Hosts => sidebar::TAB_HOSTS,
            SidebarTab::Credentials => sidebar::TAB_CREDENTIALS,
            SidebarTab::Forwards => sidebar::TAB_FORWARDS,
        }
    }
}

/// 标签页类型。
#[derive(Clone)]
pub enum TabKind {
    Welcome,
    Terminal(String),
    Sftp(Entity<SftpView>),
    Settings,
}

pub struct TabEntry {
    pub id: String,
    pub kind: TabKind,
}

/// 右键菜单状态。
#[derive(Clone)]
pub struct HostContextMenu {
    pub host_id: String,
    pub position: Point<Pixels>,
}

/// 快速打开 SFTP 时的临时目标（未保存主机）。
#[derive(Clone, Debug)]
pub struct SftpTarget {
    pub title: String,
    pub username: String,
    pub address: String,
    pub port: u16,
}

/// 会话恢复占位 SFTP 标签点「重新连接」后待父级处理的重连请求
/// （需要在有 Window 的渲染路径弹出密码询问，故先暂存）。
enum PendingSftpReconnect {
    Saved(String),
    Quick(SftpTarget),
}

/// 根视图实体。
pub struct LilacApp {
    pub store: Store,
    pub vault_info: VaultInfo,
    pub data_dir: PathBuf,

    // 缓存的数据
    pub hosts: Vec<HostEntry>,
    pub credentials: Vec<CredentialEntry>,
    pub forwards: Vec<ForwardRuleUi>,
    /// 正在运行的转发：rule_id -> 承载会话 term_id（侧栏卡片状态徽标）。
    pub forwards_running: HashMap<String, String>,
    /// 启动失败的转发：rule_id -> (归属 term_id, 错误文案)。
    pub forwards_failed: HashMap<String, (String, String)>,
    pub recents: Vec<RecentEntry>,
    pub settings: SettingsUi,
    /// 目录书签（加密存放在保险库秘密槽；解锁后由 reload_data 加载）。
    pub bookmarks: Vec<DirectoryBookmark>,

    // 命令面板（Ctrl+K）
    pub palette_open: bool,
    pub palette_input: Entity<InputState>,
    pub palette_selected: usize,
    pub palette_enter_pending: bool,
    pub palette_last_query: String,

    // 侧栏
    pub sidebar_tab: SidebarTab,
    pub host_search: Entity<InputState>,
    pub cred_search: Entity<InputState>,
    pub forward_search: Entity<InputState>,
    pub selected_host: Option<String>,
    pub collapsed_groups: HashSet<String>,
    pub selected_credential: Option<String>,
    pub selected_forward: Option<String>,

    // 标签页
    pub tabs: Vec<TabEntry>,
    pub active_tab: usize,
    pub terminals: Vec<TerminalTab>,
    pub sftp_subs: Vec<Subscription>,
    next_tab_id: u64,
    /// 会话恢复是否已执行（每次启动只恢复一次，解锁后触发）。
    session_restored: bool,
    pending_sftp_reconnect: Option<PendingSftpReconnect>,

    // 欢迎页快速连接
    pub quick_connect: Entity<InputState>,

    // 解锁 / 首次设置主密码
    pub unlock_password: Entity<InputState>,
    pub unlock_confirm: Entity<InputState>,
    pub unlock_error: Option<String>,

    // 设置页输入
    pub settings_font_family: Entity<InputState>,
    pub settings_proxy_host: Entity<InputState>,
    pub settings_proxy_port: Entity<InputState>,
    pub settings_proxy_username: Entity<InputState>,
    pub settings_proxy_password: Entity<InputState>,

    // 全局传输中心：所有 SFTP 会话的传输镜像（标签关闭后仍可在此管理）。
    pub transfer_sessions: Vec<GlobalTransferSession>,
    pub transfer_cmd_txs: HashMap<u64, UnboundedSender<SftpWorkerCommand>>,
    /// 校验事件先于条目生成时的待定结果：(会话, 批次, 文件) -> 状态。
    pending_global_verify: HashMap<(u64, TransferId, u64), VerifyState>,
    pub transfer_center_open: bool,
    pub transfer_rate_bps: Option<u64>,
    pub transfers_paused: bool,

    // 同步记录（传输备份）独立窗口
    pub sync_records_view: Option<Entity<SyncRecordsView>>,
    sync_records_window: Option<AnyWindowHandle>,
    pub sync_record_count: usize,

    // 浮层
    pub dialog: Option<DialogState>,
    pub context_menu: Option<HostContextMenu>,
    pub tab_menu_open: bool,
    pub toasts: Vec<Toast>,
    next_toast_id: u64,

    pub focus_handle: FocusHandle,
    /// 后台 SSH/SFTP 任务向 UI 线程发送事件的通道。
    pub event_tx: UnboundedSender<UiEvent>,
    _subs: Vec<Subscription>,
}

/// 应用内创建单行输入框。
pub fn new_input(
    window: &mut Window,
    cx: &mut Context<LilacApp>,
    placeholder: &str,
    default: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.to_string();
    let default = default.to_string();
    cx.new(|cx| {
        let state = InputState::new(window, cx)
            .placeholder(placeholder)
            .submit_on_enter(true);
        if default.is_empty() {
            state
        } else {
            state.default_value(default)
        }
    })
}

/// 应用内创建掩码输入框。
pub fn new_masked_input_app(
    window: &mut Window,
    cx: &mut Context<LilacApp>,
    placeholder: &str,
    default: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.to_string();
    let default = default.to_string();
    cx.new(|cx| {
        let state = InputState::new(window, cx)
            .placeholder(placeholder)
            .masked(true)
            .submit_on_enter(true);
        if default.is_empty() {
            state
        } else {
            state.default_value(default)
        }
    })
}

/// 应用内创建多行文本框（私钥粘贴）。
pub fn new_textarea(
    window: &mut Window,
    cx: &mut Context<LilacApp>,
    placeholder: &str,
    default: &str,
) -> Entity<TextareaState> {
    let placeholder = placeholder.to_string();
    let default = default.to_string();
    cx.new(|cx| {
        let state = TextareaState::new(window, cx).placeholder(placeholder);
        if default.is_empty() {
            state
        } else {
            state.default_value(default)
        }
    })
}

impl LilacApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let data_dir = resolve_data_dir();
        let store = Store::open(&data_dir);
        let settings = store.settings();
        let vault_info = store.info();

        let host_search = new_input(window, cx, sidebar::SEARCH_HOSTS, "");
        let cred_search = new_input(window, cx, sidebar::SEARCH_CREDENTIALS, "");
        let forward_search = new_input(window, cx, sidebar::SEARCH_FORWARDS, "");
        let quick_connect = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(welcome::QUICK_CONNECT_PLACEHOLDER)
                .submit_on_enter(true)
        });
        let unlock_password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(unlock_strings::PASSWORD_PLACEHOLDER)
                .masked(true)
                .submit_on_enter(true)
        });
        let unlock_confirm = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(unlock_strings::SETUP_CONFIRM)
                .masked(true)
                .submit_on_enter(true)
        });
        let palette_input = new_input(window, cx, crate::strings::palette::PLACEHOLDER, "");
        let settings_font_family = new_input(
            window,
            cx,
            crate::strings::settings::TERMINAL_FONT_PLACEHOLDER,
            &settings.terminal_font_family,
        );
        let settings_proxy_host = new_input(window, cx, "例如 127.0.0.1", &settings.proxy_host);
        let settings_proxy_port = new_input(window, cx, "1080", &settings.proxy_port.to_string());
        let settings_proxy_username =
            new_input(window, cx, "用户名（可选）", &settings.proxy_username);
        let settings_proxy_password = new_masked_input_app(window, cx, "密码（可选）", "");

        let focus_handle = cx.focus_handle();
        let sync_record_count = sync_records::load_index(&data_dir).records.len();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
        let mut app = Self {
            store,
            vault_info,
            data_dir,
            hosts: Vec::new(),
            credentials: Vec::new(),
            forwards: Vec::new(),
            forwards_running: HashMap::new(),
            forwards_failed: HashMap::new(),
            recents: Vec::new(),
            settings,
            bookmarks: Vec::new(),
            palette_open: false,
            palette_input,
            palette_selected: 0,
            palette_enter_pending: false,
            palette_last_query: String::new(),
            sidebar_tab: SidebarTab::Hosts,
            host_search,
            cred_search,
            forward_search,
            selected_host: None,
            collapsed_groups: HashSet::new(),
            selected_credential: None,
            selected_forward: None,
            tabs: Vec::new(),
            active_tab: 0,
            terminals: Vec::new(),
            sftp_subs: Vec::new(),
            next_tab_id: 1,
            session_restored: false,
            pending_sftp_reconnect: None,
            quick_connect,
            unlock_password,
            unlock_confirm,
            unlock_error: None,
            settings_font_family,
            settings_proxy_host,
            settings_proxy_port,
            settings_proxy_username,
            settings_proxy_password,
            transfer_sessions: Vec::new(),
            transfer_cmd_txs: HashMap::new(),
            pending_global_verify: HashMap::new(),
            transfer_center_open: false,
            transfer_rate_bps: None,
            transfers_paused: false,
            sync_records_view: None,
            sync_records_window: None,
            sync_record_count,
            dialog: None,
            context_menu: None,
            tab_menu_open: false,
            toasts: Vec::new(),
            next_toast_id: 1,
            focus_handle,
            event_tx,
            _subs: Vec::new(),
        };

        // 搜索框变化时重绘侧栏
        let s1 = cx.subscribe(&app.host_search, |_this, _state, _ev: &InputEvent, cx| {
            cx.notify()
        });
        let s2 = cx.subscribe(&app.cred_search, |_this, _state, _ev: &InputEvent, cx| {
            cx.notify()
        });
        let s3 = cx.subscribe(
            &app.forward_search,
            |_this, _state, _ev: &InputEvent, cx| cx.notify(),
        );
        app._subs.extend([s1, s2, s3]);
        // 命令面板搜索框：输入变化刷新浮层；回车键可能被输入框消费，
        // 经事件订阅置 pending 标记，在下次 render（持有 Window）时执行。
        let s4 = cx.subscribe(&app.palette_input, |this, _state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.palette_enter_pending = true;
            }
            cx.notify();
        });
        app._subs.push(s4);

        app.reload_data(cx);
        app.apply_theme_prefs(cx);
        let first_tab_id = app.alloc_tab_id();
        app.tabs.push(TabEntry {
            id: first_tab_id,
            kind: TabKind::Welcome,
        });

        if let Some(warning) = app.store.open_warning.clone() {
            app.add_toast(ToastKind::Warning, "本地数据提示", warning, cx);
        }

        let root_focus = app.focus_handle.clone();
        window.focus(&root_focus, cx);
        if app.store.init_error().is_none()
            && (app.store.needs_setup()
                || (app.store.is_locked() && app.store.has_master_password()))
        {
            let input = app.unlock_password.clone();
            app.focus_entity_input(&input, window, cx);
        }

        // 周期性内存完整性扫描（仅保险库解锁状态下执行）；失败时自动锁定并清空秘密。
        let sweep_tx = app.event_tx.clone();
        if let Some(handle) = crate::runtime::handle() {
            handle.spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(10));
                interval.tick().await; // consume the immediate first tick
                loop {
                    interval.tick().await;
                    if sweep_tx.send(UiEvent::SecuritySweep).is_err() {
                        break;
                    }
                }
            });
        }

        // 后台会话事件循环：把 SSH/SFTP 任务事件转成 UI 更新（带窗口上下文，可弹出对话框）。
        cx.spawn(async move |this, cx| {
            while let Some(event) = event_rx.recv().await {
                let alive = cx.update(|cx| {
                    let handles = cx.windows();
                    if let Some(handle) = handles.into_iter().next() {
                        cx.update_window(handle, |_, window, cx| {
                            let _ =
                                this.update(cx, |app, cx| app.handle_ui_event(event, window, cx));
                        })
                        .is_ok()
                    } else {
                        true
                    }
                });
                if !alive {
                    break;
                }
            }
        })
        .detach();

        app
    }

    fn alloc_tab_id(&mut self) -> String {
        let id = format!("tab-{}", self.next_tab_id);
        self.next_tab_id += 1;
        id
    }

    // ------------------------------------------------------------ 数据刷新与主题

    pub fn refresh_vault_info(&mut self, cx: &mut Context<Self>) {
        self.vault_info = self.store.info();
        cx.notify();
    }

    pub fn reload_data(&mut self, cx: &mut Context<Self>) {
        self.vault_info = self.store.info();
        self.sync_record_count = sync_records::load_index(&self.data_dir).records.len();
        if self.store.is_locked() {
            self.hosts.clear();
            self.credentials.clear();
            self.forwards.clear();
            self.recents.clear();
            self.bookmarks.clear();
            self.forwards_running.clear();
            self.forwards_failed.clear();
            self.palette_open = false;
            // 锁定时释放全部 SFTP 工作器通道（工作器随之退出），镜像一并清除。
            self.transfer_cmd_txs.clear();
            self.transfer_sessions.clear();
            self.pending_global_verify.clear();
            self.transfer_center_open = false;
            cx.notify();
            return;
        }
        self.hosts = self.store.list_hosts().unwrap_or_default();
        self.credentials = self.store.list_credentials().unwrap_or_default();
        self.forwards = self.store.list_forwards().unwrap_or_default();
        self.recents = self.store.recents().unwrap_or_default();
        self.bookmarks = self.store.bookmarks().unwrap_or_default();
        self.broadcast_bookmarks(cx);
        self.settings = self.store.settings();
        cx.notify();
    }

    pub fn apply_theme_prefs(&mut self, cx: &mut Context<Self>) {
        theme::apply_theme(
            cx,
            self.settings.theme,
            self.settings.ui_font_size,
            &self.settings.terminal_font_family,
            self.settings.terminal_font_size,
        );
        // 已打开的终端视图同步新的主题配色与字体设置。
        let dark = cx.theme().is_dark();
        let family = if self.settings.terminal_font_family.trim().is_empty() {
            cx.theme().mono_font_family.to_string()
        } else {
            self.settings.terminal_font_family.clone()
        };
        let size = self.settings.terminal_font_size;
        let options = crate::terminal_pane::terminal_view_options(dark, &family, size);
        let views: Vec<_> = self
            .terminals
            .iter()
            .filter_map(|t| t.real_view())
            .collect();
        for view in views {
            let options = options.clone();
            view.update(cx, |view, cx| view.set_options(options, cx));
        }
        if let Some(view) = &self.sync_records_view {
            view.update(cx, |_, cx| cx.notify());
        }
    }

    pub fn persist_settings(&mut self, _cx: &mut Context<Self>) -> Result<(), String> {
        if self.store.is_locked() {
            return Ok(());
        }
        self.store.save_settings(self.settings.clone())
    }

    pub fn set_theme(&mut self, kind: ThemeKind, cx: &mut Context<Self>) {
        if self.settings.theme == kind {
            return;
        }
        self.settings.theme = kind;
        self.apply_theme_prefs(cx);
        if self.store.is_locked() {
            // 锁定状态下也允许预览/保存主题（设置缓存会随解锁后的保存落盘）
        } else if let Err(err) = self.persist_settings(cx) {
            self.add_toast(ToastKind::Error, "保存设置失败", err, cx);
        }
        cx.notify();
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next = self.settings.theme.toggled();
        self.set_theme(next, cx);
    }

    pub fn change_ui_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        let next = (self.settings.ui_font_size + delta).clamp(11., 20.);
        if (next - self.settings.ui_font_size).abs() > f32::EPSILON {
            self.settings.ui_font_size = next;
            self.apply_theme_prefs(cx);
            let _ = self.persist_settings(cx);
            cx.notify();
        }
    }

    pub fn change_terminal_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        let next = (self.settings.terminal_font_size + delta).clamp(10., 28.);
        if (next - self.settings.terminal_font_size).abs() > f32::EPSILON {
            self.settings.terminal_font_size = next;
            self.apply_theme_prefs(cx);
            let _ = self.persist_settings(cx);
            cx.notify();
        }
    }

    pub fn change_sftp_parallel(&mut self, delta: i32, cx: &mut Context<Self>) {
        let current = self.settings.sftp_parallel as i32;
        let next = (current + delta).clamp(1, 10) as u32;
        if next != self.settings.sftp_parallel {
            self.settings.sftp_parallel = next;
            let _ = self.persist_settings(cx);
            cx.notify();
        }
    }

    pub fn set_settings_proxy_kind(&mut self, kind: AppProxyKind, cx: &mut Context<Self>) {
        if self.settings.proxy_kind != kind {
            self.settings.proxy_kind = kind;
            let _ = self.persist_settings(cx);
            cx.notify();
        }
    }

    pub fn sync_settings_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let font_family = self.settings.terminal_font_family.clone();
        let proxy_host = self.settings.proxy_host.clone();
        let proxy_port = self.settings.proxy_port.to_string();
        let proxy_username = self.settings.proxy_username.clone();
        let font_input = self.settings_font_family.clone();
        font_input.update(cx, |state, cx| state.set_value(font_family, window, cx));
        let host_input = self.settings_proxy_host.clone();
        host_input.update(cx, |state, cx| state.set_value(proxy_host, window, cx));
        let port_input = self.settings_proxy_port.clone();
        port_input.update(cx, |state, cx| state.set_value(proxy_port, window, cx));
        let user_input = self.settings_proxy_username.clone();
        user_input.update(cx, |state, cx| state.set_value(proxy_username, window, cx));
        let pw_input = self.settings_proxy_password.clone();
        pw_input.update(cx, |state, cx| state.set_value("", window, cx));
    }

    pub fn save_settings_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let font_family = self
            .settings_font_family
            .read(cx)
            .value()
            .trim()
            .to_string();
        let proxy_host = self.settings_proxy_host.read(cx).value().trim().to_string();
        let proxy_port_raw = self.settings_proxy_port.read(cx).value().trim().to_string();
        let proxy_port: u32 = if proxy_port_raw.is_empty() {
            self.settings.proxy_port as u32
        } else {
            match proxy_port_raw.parse() {
                Ok(p) if (1..=65535).contains(&p) => p,
                _ => {
                    self.add_toast(
                        ToastKind::Error,
                        "设置未保存",
                        "代理端口必须是 1–65535 之间的数字。",
                        cx,
                    );
                    return;
                }
            }
        };
        let proxy_username = self
            .settings_proxy_username
            .read(cx)
            .value()
            .trim()
            .to_string();
        let proxy_password =
            Zeroizing::new(self.settings_proxy_password.read(cx).value().to_string());

        self.settings.terminal_font_family = font_family;
        self.settings.proxy_host = proxy_host;
        self.settings.proxy_port = proxy_port as u16;
        self.settings.proxy_username = proxy_username;
        let result = (|| -> Result<(), String> {
            if !proxy_password.is_empty() {
                self.store.set_secret(
                    "app",
                    "settings",
                    "proxy_password",
                    proxy_password.as_str(),
                )?;
            }
            self.persist_settings(cx)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.apply_theme_prefs(cx);
                let pw_input = self.settings_proxy_password.clone();
                pw_input.update(cx, |state, cx| state.set_value("", window, cx));
                self.add_toast(
                    ToastKind::Success,
                    crate::strings::settings::SAVED,
                    "外观与网络设置已更新。",
                    cx,
                );
                cx.notify();
            }
            Err(err) => self.add_toast(ToastKind::Error, "保存设置失败", err, cx),
        }
        let _ = window;
    }

    pub fn reset_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme_keep = self.settings.theme;
        self.settings = SettingsUi {
            theme: if theme_keep == ThemeKind::LavenderDark {
                ThemeKind::LavenderDark
            } else {
                ThemeKind::LavenderLight
            },
            ..Default::default()
        };
        let _ = self.persist_settings(cx);
        self.sync_settings_inputs(window, cx);
        self.apply_theme_prefs(cx);
        self.add_toast(
            ToastKind::Info,
            "已恢复默认设置",
            "外观与传输设置已重置。",
            cx,
        );
        cx.notify();
    }

    // ------------------------------------------------------------ Toast / 剪贴板

    pub fn add_toast(
        &mut self,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.toasts.push(Toast {
            id,
            kind,
            title: title.into(),
            message: message.into(),
        });
        if self.toasts.len() > 5 {
            let drop = self.toasts.len() - 5;
            self.toasts.drain(0..drop);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(4600))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.toasts.retain(|t| t.id != id);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.id != id);
        cx.notify();
    }

    pub fn copy_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.add_toast(
            ToastKind::Success,
            toasts::COPIED,
            "内容已写入系统剪贴板。",
            cx,
        );
    }

    // ------------------------------------------------------------ 焦点辅助

    pub fn focus_entity_input(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    pub fn focus_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.focus_handle.clone();
        window.focus(&handle, cx);
    }

    pub fn input_is_focused(&self, input: &Entity<InputState>, window: &Window, cx: &App) -> bool {
        let handle = input.read(cx).focus_handle(cx);
        window.focused(cx).as_ref() == Some(&handle)
    }

    pub fn focus_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_welcome_tab(cx);
        let input = self.quick_connect.clone();
        self.focus_entity_input(&input, window, cx);
        cx.notify();
    }

    // ------------------------------------------------------------ 锁定 / 解锁

    /// 用户态内存完整性门禁：解锁、连接、打开 SFTP 前强制重新校验。
    /// 校验失败时锁定保险库、关闭会话并提示用户。
    fn ensure_integrity(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Err(msg) = self.store.check_integrity(true) {
            if !self.store.is_locked() {
                self.lock_vault(window, cx);
            }
            self.add_toast(ToastKind::Error, "内存完整性校验失败", msg, cx);
            cx.notify();
            false
        } else {
            true
        }
    }

    /// 用户主动锁定保险库。若尚未设置主密码，先要求设置主密码并锁定，
    /// 避免锁到一个没有可用密码的解锁界面。完整性失败等强制锁定直接调用
    /// [`Self::lock_vault`]。
    pub fn request_lock_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.is_locked() {
            return;
        }
        if !self.store.has_master_password() {
            self.open_master_password_dialog(MasterMode::EnableAndLock, window, cx);
            return;
        }
        self.lock_vault(window, cx);
    }

    pub fn lock_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.is_locked() {
            return;
        }
        if let Err(err) = self.store.lock() {
            self.add_toast(ToastKind::Error, "锁定失败", err, cx);
            return;
        }
        // 关闭同步记录窗口与所有会话/标签，清除内存中的秘密副本。
        self.close_sync_records_window(cx);
        self.sync_records_view = None;
        self.terminals.clear();
        self.tabs.clear();
        let welcome_id = self.alloc_tab_id();
        self.tabs.push(TabEntry {
            id: welcome_id,
            kind: TabKind::Welcome,
        });
        self.active_tab = 0;
        self.dialog = None;
        self.context_menu = None;
        self.tab_menu_open = false;
        self.unlock_error = None;
        let input = self.unlock_password.clone();
        input.update(cx, |state, cx| state.set_value("", window, cx));
        let confirm = self.unlock_confirm.clone();
        confirm.update(cx, |state, cx| state.set_value("", window, cx));
        self.unlock_error = None;
        self.reload_data(cx);
        self.refresh_vault_info(cx);
        self.focus_entity_input(&input, window, cx);
        self.add_toast(
            ToastKind::Info,
            "保险库已锁定",
            "所有会话已关闭，保险库中的秘密已从内存清除。",
            cx,
        );
        cx.notify();
    }

    pub fn submit_unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = Zeroizing::new(self.unlock_password.read(cx).value().to_string());
        if password.is_empty() {
            self.unlock_error = Some(unlock_strings::ERR_EMPTY.into());
            cx.notify();
            return;
        }
        match self.store.unlock_with_password(password.as_str()) {
            Ok(()) => self.finish_unlock(window, cx),
            Err(err) => {
                self.unlock_error = Some(err);
                let input = self.unlock_password.clone();
                input.update(cx, |state, cx| state.set_value("", window, cx));
                cx.notify();
            }
        }
    }

    pub fn unlock_with_keychain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.store.unlock_with_keychain() {
            Ok(()) => self.finish_unlock(window, cx),
            Err(err) => {
                self.unlock_error = Some(err);
                cx.notify();
            }
        }
    }

    fn finish_unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unlock_error = None;
        let input = self.unlock_password.clone();
        input.update(cx, |state, cx| state.set_value("", window, cx));
        self.reload_data(cx);
        self.sync_settings_inputs(window, cx);
        self.apply_theme_prefs(cx);
        self.refresh_vault_info(cx);
        self.focus_root(window, cx);
        self.restore_session(window, cx);
        self.add_toast(
            ToastKind::Success,
            toasts::UNLOCKED,
            "保险库已解锁，主机与凭据已加载。",
            cx,
        );
        cx.notify();
    }

    /// 首次使用且保险库尚无任何保护（无钥匙串包裹）时：设置主密码并进入应用。
    pub fn submit_initial_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pw1 = Zeroizing::new(self.unlock_password.read(cx).value().to_string());
        let pw2 = Zeroizing::new(self.unlock_confirm.read(cx).value().to_string());
        if pw1.chars().count() < 8 {
            self.unlock_error = Some(unlock_strings::ERR_SHORT.into());
            cx.notify();
            return;
        }
        if pw1.as_str() != pw2.as_str() {
            self.unlock_error = Some(unlock_strings::ERR_MISMATCH.into());
            cx.notify();
            return;
        }
        match self.store.enable_master_password(pw1.as_str()) {
            Ok(()) => {
                self.unlock_error = None;
                let input = self.unlock_password.clone();
                input.update(cx, |state, cx| state.set_value("", window, cx));
                let confirm = self.unlock_confirm.clone();
                confirm.update(cx, |state, cx| state.set_value("", window, cx));
                self.reload_data(cx);
                self.sync_settings_inputs(window, cx);
                self.apply_theme_prefs(cx);
                self.refresh_vault_info(cx);
                self.focus_root(window, cx);
                self.restore_session(window, cx);
                self.add_toast(
                    ToastKind::Success,
                    "保险库已受保护",
                    "主密码已启用，主机与凭据将加密保存在本地保险库中。",
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                self.unlock_error = Some(err);
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------ 对话框开关

    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            match dialog {
                // 主机密钥确认被关闭视为拒绝。
                DialogState::HostKey(mut d) => {
                    if let Some(tx) = d.respond.take() {
                        let _ = tx.send(false);
                    }
                }
                // 异步询问被关闭视为取消。
                DialogState::PasswordPrompt(mut d) => {
                    if let PasswordPurpose::Prompt { respond } = &mut d.purpose
                        && let Some(tx) = respond.take()
                    {
                        let _ = tx.send(None);
                    }
                }
                _ => {}
            }
        }
        self.tab_menu_open = false;
        cx.notify();
    }

    pub fn open_host_dialog(
        &mut self,
        host: Option<&HostEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved_pw = host
            .map(|h| {
                self.store
                    .has_secret("host", &h.id, "password")
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let saved_totp = host
            .map(|h| {
                self.store
                    .has_secret("host", &h.id, "totp_secret")
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let saved_proxy = host
            .map(|h| {
                self.store
                    .has_secret("host", &h.id, "proxy_password")
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let form = HostForm::new(window, cx, host, saved_pw, saved_totp, saved_proxy);
        let focus_target = form.name.clone();
        self.dialog = Some(DialogState::HostEditor(form));
        self.context_menu = None;
        self.tab_menu_open = false;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    pub fn open_credential_dialog(
        &mut self,
        cred: Option<&CredentialEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (saved_pw, saved_key, saved_pass) = match cred {
            Some(c) => (
                self.store
                    .has_secret("credential", &c.id, "password")
                    .unwrap_or(false),
                self.store
                    .has_secret("credential", &c.id, "private_key")
                    .unwrap_or(false),
                self.store
                    .has_secret("credential", &c.id, "passphrase")
                    .unwrap_or(false),
            ),
            None => (false, false, false),
        };
        let form = CredentialForm::new(window, cx, cred, saved_pw, saved_key, saved_pass);
        let focus_target = form.name.clone();
        self.dialog = Some(DialogState::CredentialEditor(form));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    pub fn open_forward_dialog(
        &mut self,
        rule: Option<&ForwardRuleUi>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut form = ForwardForm::new(window, cx, rule);
        if rule.is_none() && form.host_id.is_none() {
            form.host_id = self.hosts.first().map(|h| h.id.clone());
        }
        let focus_target = form.name.clone();
        self.dialog = Some(DialogState::ForwardEditor(form));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    pub fn open_import_dialog(
        &mut self,
        source: ImportSourceUi,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = ImportDialog::new(window, cx, source);
        let focus_target = dialog.path.clone();
        self.dialog = Some(DialogState::Import(dialog));
        self.context_menu = None;
        self.tab_menu_open = false;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    pub fn open_master_password_dialog(
        &mut self,
        mode: MasterMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pw1 = new_masked_input_app(
            window,
            cx,
            if mode.enables() {
                unlock_strings::SETUP_PASSWORD
            } else {
                "当前主密码"
            },
            "",
        );
        let pw2 = new_masked_input_app(window, cx, unlock_strings::SETUP_CONFIRM, "");
        let focus_target = pw1.clone();
        self.dialog = Some(DialogState::MasterPassword(MasterPasswordForm {
            mode,
            pw1,
            pw2,
            error: None,
        }));
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    pub fn open_confirm(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        detail: Option<String>,
        confirm_label: impl Into<String>,
        danger: bool,
        action: ConfirmAction,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.dialog = Some(DialogState::Confirm(ConfirmDialog {
            title: title.into(),
            message: message.into(),
            detail,
            confirm_label: confirm_label.into(),
            danger,
            action,
        }));
        cx.notify();
    }

    /// 供 `lilac-ssh::Prompts` 适配器调用：弹出主机密钥确认对话框。
    pub fn prompt_host_key(
        &mut self,
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
        expected: Option<String>,
        respond: tokio::sync::oneshot::Sender<bool>,
        cx: &mut Context<Self>,
    ) {
        self.dialog = Some(DialogState::HostKey(HostKeyDialog {
            host,
            port,
            key_type,
            fingerprint,
            expected,
            respond: Some(respond),
        }));
        cx.notify();
    }

    // ------------------------------------------------------------ 主机操作

    pub fn select_host(&mut self, host_id: Option<String>, cx: &mut Context<Self>) {
        self.selected_host = host_id;
        cx.notify();
    }

    pub fn open_host_context_menu(
        &mut self,
        host_id: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.selected_host = Some(host_id.clone());
        self.context_menu = Some(HostContextMenu { host_id, position });
        self.tab_menu_open = false;
        cx.notify();
    }

    pub fn duplicate_host(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let Some(src) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
            return;
        };
        let now = crate::runtime::now_ms();
        let mut copy = src.clone();
        copy.id = Store::new_id("host");
        copy.name = format!("{} 副本", src.display_name());
        copy.created_at = now;
        copy.updated_at = now;
        let new_id = copy.id.clone();
        let new_name = copy.name.clone();
        if let Ok(Some(pw)) = self.store.get_secret("host", host_id, "password") {
            let _ = self
                .store
                .set_secret("host", &new_id, "password", pw.as_str());
        }
        if let Ok(Some(src_secret)) = self.store.get_secret("host", host_id, "totp_secret") {
            let _ = self
                .store
                .set_secret("host", &new_id, "totp_secret", src_secret.as_str());
        }
        if let Ok(Some(proxy_pw)) = self.store.get_secret("host", host_id, "proxy_password") {
            let _ = self
                .store
                .set_secret("host", &new_id, "proxy_password", proxy_pw.as_str());
        }
        match self.store.upsert_host(copy) {
            Ok(()) => {
                self.reload_data(cx);
                self.selected_host = Some(new_id);
                self.sidebar_tab = SidebarTab::Hosts;
                self.add_toast(
                    ToastKind::Success,
                    toasts::HOST_DUPLICATED,
                    format!("已创建「{new_name}」"),
                    cx,
                );
            }
            Err(err) => self.add_toast(ToastKind::Error, "创建副本失败", err, cx),
        }
        cx.notify();
    }

    pub fn request_delete_host(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
            return;
        };
        let message = format!("确定要删除主机「{}」吗？", host.display_name());
        let detail = Some(format!(
            "{} · 该主机保存的密码、TOTP 与代理密码会一并从保险库删除，且无法恢复。",
            host.user_at_address()
        ));
        self.open_confirm(
            "删除主机",
            message,
            detail,
            sidebar::CTX_DELETE,
            true,
            ConfirmAction::DeleteHost(host.id.clone()),
            cx,
        );
    }

    pub fn request_delete_credential(&mut self, cred_id: &str, cx: &mut Context<Self>) {
        let Some(cred) = self.credentials.iter().find(|c| c.id == cred_id).cloned() else {
            return;
        };
        let used = self.store.credentials_used_by(cred_id).unwrap_or_default();
        let detail = if used.is_empty() {
            Some("此凭据保存的秘密会一并删除，且无法恢复。".to_string())
        } else {
            Some(format!(
                "有 {} 个主机正在引用它（{}）；删除后这些主机将改为「无密码」。",
                used.len(),
                used.join("、")
            ))
        };
        self.open_confirm(
            "删除凭据",
            format!("确定要删除凭据「{}」吗？", cred.name),
            detail,
            sidebar::CTX_DELETE,
            true,
            ConfirmAction::DeleteCredential(cred.id.clone()),
            cx,
        );
    }

    // ------------------------------------------------------------ 连接与会话

    fn open_host_connect_prompt(
        &mut self,
        host: &HostEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = new_masked_input_app(window, cx, "输入 SSH 密码", "");
        let focus_target = input.clone();
        self.dialog = Some(DialogState::PasswordPrompt(PasswordPromptDialog {
            title: "输入 SSH 密码".into(),
            subtitle: "保险库中尚未保存此主机的密码；输入后将加密保存并可自动登录。".into(),
            context_label: format!("连接到 {}", host.display_name()),
            target: host.user_at_address(),
            field_label: "SSH 密码".into(),
            input,
            remember: true,
            show_remember: true,
            error: None,
            purpose: PasswordPurpose::HostConnect {
                host_id: host.id.clone(),
            },
        }));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    fn open_passphrase_prompt(
        &mut self,
        host: &HostEntry,
        credential_id: String,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cred_name = self
            .credentials
            .iter()
            .find(|c| c.id == credential_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "私钥凭据".into());
        let input = new_masked_input_app(window, cx, "输入私钥口令", "");
        let focus_target = input.clone();
        self.dialog = Some(DialogState::PasswordPrompt(PasswordPromptDialog {
            title: "输入私钥口令".into(),
            subtitle: format!("凭据「{cred_name}」的私钥已加密，请输入口令以解密并继续连接。"),
            context_label: format!("连接到 {}", host.display_name()),
            target: host.user_at_address(),
            field_label: "私钥口令".into(),
            input,
            remember: true,
            show_remember: true,
            error: None,
            purpose: PasswordPurpose::ConnectPassphrase {
                host_id: host.id.clone(),
                credential_id,
                password,
            },
        }));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    fn open_quick_connect_prompt(
        &mut self,
        title: &str,
        username: &str,
        host: &str,
        port: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = new_masked_input_app(window, cx, "输入 SSH 密码", "");
        let focus_target = input.clone();
        self.dialog = Some(DialogState::PasswordPrompt(PasswordPromptDialog {
            title: "输入 SSH 密码".into(),
            subtitle: "快速连接不会把密码写入保险库；如需记住密码，请先保存为主机。".into(),
            context_label: format!("快速连接到 {title}"),
            target: format!("{host}:{port}"),
            field_label: "SSH 密码".into(),
            input,
            remember: false,
            show_remember: false,
            error: None,
            purpose: PasswordPurpose::QuickConnect {
                title: title.to_string(),
                username: username.to_string(),
                host: host.to_string(),
                port,
            },
        }));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    pub fn connect_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
            self.add_toast(ToastKind::Error, "无法连接", "主机不存在或已被删除。", cx);
            return;
        };
        self.connect_host_now(&host, None, window, cx);
    }

    pub fn connect_host_now(
        &mut self,
        host: &HostEntry,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connect_host_inner(host, password, None, window, cx);
    }

    /// 携带私钥口令继续连接。
    pub fn connect_host_with_passphrase(
        &mut self,
        host: &HostEntry,
        password: Option<String>,
        passphrase: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connect_host_inner(host, password, passphrase, window, cx);
    }

    pub(crate) fn make_quick_host(
        title: &str,
        username: &str,
        host: &str,
        port: u16,
        auth: HostAuthUi,
    ) -> HostEntry {
        let now = crate::runtime::now_ms();
        HostEntry {
            id: format!("quick-{}", uuid::Uuid::new_v4()),
            name: title.to_string(),
            group: String::new(),
            address: host.to_string(),
            port,
            username: username.to_string(),
            auth,
            route: HostRouteUi::Direct,
            options: HostOptionsUi::default(),
            created_at: now,
            updated_at: now,
        }
    }

    /// 快速连接提交密码后继续。
    pub fn connect_quick_with_password(
        &mut self,
        title: &str,
        username: &str,
        host: &str,
        port: u16,
        password: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let temp = Self::make_quick_host(title, username, host, port, HostAuthUi::Password);
        self.connect_host_inner(&temp, Some(password), None, window, cx);
    }

    /// 建立会话：读取保险库秘密 → 构造 `lilac-ssh` 参数 → 创建 `TerminalView`
    /// 标签页 → 在 Tokio 运行时中执行连接/认证/读写循环。
    fn connect_host_inner(
        &mut self,
        host: &HostEntry,
        password_override: Option<String>,
        passphrase_override: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_integrity(window, cx) {
            return;
        }
        let is_saved_host = self.hosts.iter().any(|h| h.id == host.id);
        // 同一主机允许重复打开：每次连接都新建独立终端标签（服务端可能同时
        // 保持多个会话），不再切换到已打开的同主机标签。重复标签标题加序号区分。
        let tab_title = if is_saved_host {
            let same_host_tabs = self
                .terminals
                .iter()
                .filter(|term| term.host_id.as_deref() == Some(host.id.as_str()))
                .count();
            if same_host_tabs > 0 {
                format!("{} ({})", host.display_name(), same_host_tabs + 1)
            } else {
                host.display_name()
            }
        } else {
            host.display_name()
        };

        let prepared = match ssh_backend::prepare_connection(
            &self.data_dir,
            &self.hosts,
            &self.credentials,
            &self.store,
            host,
            password_override.as_deref(),
            passphrase_override.as_deref(),
        ) {
            Ok(prepared) => prepared,
            Err(PrepError::NeedPassword) => {
                if is_saved_host {
                    self.open_host_connect_prompt(host, window, cx);
                } else {
                    self.open_quick_connect_prompt(
                        &host.display_name(),
                        &host.username,
                        &host.address,
                        host.port,
                        window,
                        cx,
                    );
                }
                return;
            }
            Err(PrepError::PassphraseRequired { credential_id }) => {
                if is_saved_host {
                    self.open_passphrase_prompt(host, credential_id, password_override, window, cx);
                } else {
                    self.add_toast(
                        ToastKind::Error,
                        "无法连接",
                        "私钥已加密，请先将其保存为凭据并填写口令。",
                        cx,
                    );
                }
                return;
            }
            Err(PrepError::Message(message)) => {
                self.add_toast(ToastKind::Error, "无法连接", message, cx);
                return;
            }
        };

        let theme = cx.theme().clone();
        let has_saved_password = is_saved_host
            && self
                .store
                .has_secret("host", &host.id, "password")
                .unwrap_or(false);
        let encoding = if host.options.charset.eq_ignore_ascii_case("gbk") {
            "GBK".to_string()
        } else {
            "UTF-8".to_string()
        };
        let term_id = crate::runtime::next_id("term");
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<SessionCommand>();
        let font_family = self.settings.terminal_font_family.clone();
        let font_size = self.settings.terminal_font_size;
        let mut terminal = TerminalTab::new_connecting(
            term_id.clone(),
            if is_saved_host {
                Some(host.id.clone())
            } else {
                None
            },
            tab_title,
            host.display_name(),
            host.address.clone(),
            host.port,
            host.username.clone(),
            encoding,
            has_saved_password,
            &theme,
            &font_family,
            font_size,
            command_tx,
            cx,
        );
        if !is_saved_host {
            // 快速连接的解析结果仅留在本标签内存里，供「打开 SFTP」复用。
            terminal.quick_prepared = Some(Arc::new(prepared.clone()));
        }
        let view = terminal.real_view();
        self.terminals.push(terminal);
        let tab_id = self.alloc_tab_id();
        self.tabs.push(TabEntry {
            id: tab_id,
            kind: TabKind::Terminal(term_id.clone()),
        });
        self.active_tab = self.tabs.len() - 1;
        self.save_session(cx);
        self.context_menu = None;
        self.tab_menu_open = false;

        if let Some(view) = &view {
            let view = view.clone();
            view.update(cx, |view, cx| view.focus(window, cx));
        }
        let engine = view
            .as_ref()
            .map(|view| view.read(cx).engine())
            .expect("real terminal view");

        let recent = RecentEntry {
            host_id: if is_saved_host {
                Some(host.id.clone())
            } else {
                None
            },
            label: host.display_name(),
            username: host.username.clone(),
            address: host.address.clone(),
            port: host.port,
            last_connected_at: crate::runtime::now_ms(),
        };
        let _ = self.store.touch_recent(recent);
        self.reload_data(cx);

        // 端口转发初始规则集：同主机已有活跃终端时由既有会话承载，新会话不重复启动。
        let initial_forwards = {
            let host_active_elsewhere = self.terminals.iter().any(|t| {
                t.id != term_id
                    && is_saved_host
                    && t.host_id.as_deref() == Some(host.id.as_str())
                    && t.status.is_active()
            });
            if host_active_elsewhere {
                Vec::new()
            } else {
                self.desired_forwards(Some(&host.id))
            }
        };

        match crate::runtime::handle() {
            Some(handle) => {
                let event_tx = self.event_tx.clone();
                handle.spawn(ssh_backend::run_ssh_session(
                    term_id,
                    prepared,
                    event_tx,
                    engine,
                    command_rx,
                    80,
                    24,
                    initial_forwards,
                ));
            }
            None => {
                if let Some(tab) = self.terminals.iter_mut().find(|t| t.id == term_id) {
                    tab.status = TerminalStatus::Failed("后台运行时未初始化，无法连接。".into());
                }
                self.add_toast(
                    ToastKind::Error,
                    "无法连接",
                    "后台运行时未初始化，无法连接。",
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub fn connect_quick(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        let parsed = match parse_quick_target(raw) {
            Ok(p) => p,
            Err(err) => {
                self.add_toast(ToastKind::Error, "地址格式不正确", err, cx);
                return;
            }
        };
        // 优先匹配已保存主机
        if let Some(host) = self
            .hosts
            .iter()
            .find(|h| {
                h.address.eq_ignore_ascii_case(&parsed.host)
                    && h.port == parsed.port
                    && (parsed.username.is_empty() || h.username == parsed.username)
            })
            .cloned()
        {
            let input = self.quick_connect.clone();
            input.update(cx, |state, cx| state.set_value("", window, cx));
            self.connect_host(&host.id, window, cx);
            return;
        }
        let display_user = if parsed.username.is_empty() {
            String::new()
        } else {
            parsed.username.clone()
        };
        let title = if parsed.username.is_empty() {
            if parsed.port == 22 {
                parsed.host.clone()
            } else {
                format!("{}:{}", parsed.host, parsed.port)
            }
        } else if parsed.port == 22 {
            format!("{}@{}", parsed.username, parsed.host)
        } else {
            format!("{}@{}:{}", parsed.username, parsed.host, parsed.port)
        };
        let quick_input = self.quick_connect.clone();
        quick_input.update(cx, |state, cx| state.set_value("", window, cx));
        if display_user.is_empty() {
            let temp = Self::make_quick_host(
                &title,
                &display_user,
                &parsed.host,
                parsed.port,
                HostAuthUi::None,
            );
            self.connect_host_inner(&temp, None, None, window, cx);
        } else {
            self.open_quick_connect_prompt(
                &title,
                &display_user,
                &parsed.host,
                parsed.port,
                window,
                cx,
            );
        }
    }

    pub fn connect_recent(
        &mut self,
        recent: &RecentEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = &recent.host_id
            && self.hosts.iter().any(|h| &h.id == id)
        {
            self.connect_host(id, window, cx);
            return;
        }
        let target = recent.target();
        self.connect_quick(&target, window, cx);
    }

    pub fn connect_selected_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_host.clone() {
            self.connect_host(&id, window, cx);
        } else {
            self.add_toast(
                ToastKind::Info,
                "未选择主机",
                "请先在左侧选择或新建一个主机。",
                cx,
            );
        }
    }

    /// 处理后台 SSH/SFTP 任务事件。
    pub fn handle_ui_event(&mut self, event: UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            UiEvent::Status { term_id, status } => {
                let mut connected = None;
                if let Some(tab) = self.terminals.iter_mut().find(|t| t.id == term_id) {
                    tab.status = status.clone();
                    if !matches!(status, TerminalStatus::Connected) {
                        tab.latency_ms = None;
                    }
                    if matches!(status, TerminalStatus::Connected) {
                        connected = Some((
                            tab.title.clone(),
                            format!("{}@{}:{}", tab.username, tab.address, tab.port),
                        ));
                    }
                }
                if let Some(tab) = self.terminals.iter_mut().find(|t| t.id == term_id) {
                    tab.refresh_grid_size(cx);
                }
                if let Some((title, target)) = connected {
                    self.add_toast(
                        ToastKind::Success,
                        "已连接",
                        format!("{title}（{target}）"),
                        cx,
                    );
                }
                cx.notify();
            }
            UiEvent::Latency {
                term_id,
                latency_ms,
            } => {
                if let Some(tab) = self.terminals.iter_mut().find(|t| t.id == term_id) {
                    // 仅在已连接时接受数值；断开后探测器只会报 None。
                    tab.latency_ms =
                        if latency_ms.is_some() && tab.status != TerminalStatus::Connected {
                            None
                        } else {
                            latency_ms
                        };
                }
                cx.notify();
            }
            UiEvent::ForwardState {
                term_id,
                rule_id,
                running,
                error,
            } => {
                if running {
                    self.forwards_running.insert(rule_id.clone(), term_id);
                    self.forwards_failed.remove(&rule_id);
                } else if let Some(message) = error {
                    self.forwards_running.remove(&rule_id);
                    self.forwards_failed.insert(rule_id, (term_id, message));
                } else {
                    self.forwards_running.remove(&rule_id);
                    self.forwards_failed.remove(&rule_id);
                }
                cx.notify();
            }
            UiEvent::Output { term_id } => {
                let view = self
                    .terminals
                    .iter()
                    .find(|t| t.id == term_id)
                    .and_then(|t| t.real_view());
                if let Some(view) = view {
                    view.update(cx, |view, cx| view.notify_update(cx));
                }
                if let Some(tab) = self.terminals.iter_mut().find(|t| t.id == term_id) {
                    tab.refresh_grid_size(cx);
                }
                cx.notify();
            }
            UiEvent::PromptHostKey {
                host,
                port,
                key_type,
                fingerprint,
                expected,
                respond,
            } => {
                self.prompt_host_key(host, port, key_type, fingerprint, expected, respond, cx);
            }
            UiEvent::PromptSecret {
                title,
                subtitle,
                context_label,
                target,
                field_label,
                respond,
            } => {
                let input = new_masked_input_app(window, cx, &field_label, "");
                let focus_target = input.clone();
                self.dialog = Some(DialogState::PasswordPrompt(PasswordPromptDialog {
                    title,
                    subtitle,
                    context_label,
                    target,
                    field_label,
                    input,
                    remember: false,
                    show_remember: false,
                    error: None,
                    purpose: PasswordPurpose::Prompt {
                        respond: Some(respond),
                    },
                }));
                self.context_menu = None;
                self.focus_entity_input(&focus_target, window, cx);
                cx.notify();
            }
            UiEvent::SecuritySweep => {
                if self.store.is_locked() {
                    return;
                }
                if let Err(err) = lilac_integrity::security_gate(Duration::ZERO) {
                    self.lock_vault(window, cx);
                    self.add_toast(
                        ToastKind::Error,
                        "内存完整性校验失败",
                        format!("{}（已自动锁定保险库并清除秘密）", err.message()),
                        cx,
                    );
                    cx.notify();
                }
            }
            UiEvent::Finished { term_id, status } => {
                self.forwards_running.retain(|_, owner| owner != &term_id);
                self.forwards_failed
                    .retain(|_, (owner, _)| owner != &term_id);
                let mut failure = None;
                if let Some(tab) = self.terminals.iter_mut().find(|t| t.id == term_id) {
                    let was_connected = tab.status == TerminalStatus::Connected;
                    tab.status = status.clone();
                    tab.latency_ms = None;
                    match &status {
                        TerminalStatus::Failed(message) => {
                            failure = Some((tab.title.clone(), message.clone()));
                        }
                        TerminalStatus::Closed if was_connected => {
                            failure = Some((tab.title.clone(), "远端已关闭连接。".into()));
                        }
                        _ => {}
                    }
                }
                if let Some((title, message)) = failure {
                    self.add_toast(ToastKind::Info, format!("{title} 会话已结束"), message, cx);
                }
                // 转发所有权转移：刚结束会话若是承载者，把规则下发给同主机其余已连接终端。
                let finished_host = self
                    .terminals
                    .iter()
                    .find(|t| t.id == term_id)
                    .and_then(|t| t.host_id.clone());
                if let Some(host_id) = finished_host {
                    self.push_forwards_to_terminals(Some(&host_id), cx);
                }
                cx.notify();
            }
            UiEvent::Toast {
                kind,
                title,
                message,
            } => self.add_toast(kind, title, message, cx),
            UiEvent::TransferVerified {
                session_id,
                batch,
                file_key,
                state,
            } => {
                self.apply_transfer_verified(session_id, batch, file_key, state, cx);
            }
            UiEvent::TransfersUpdated {
                session_id,
                label,
                verify_enabled,
                snapshot,
            } => {
                self.apply_transfers_updated(session_id, label, verify_enabled, snapshot, cx);
            }
            UiEvent::SftpSessionEnded { session_id } => {
                self.transfer_cmd_txs.remove(&session_id);
                if let Some(session) = self
                    .transfer_sessions
                    .iter_mut()
                    .find(|s| s.session_id == session_id)
                {
                    session.ended = true;
                }
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------ 全局传输中心

    /// 合并一份工作器传输快照进全局镜像；标签已关闭的会话在文件完成时弹通知
    /// （标签打开时由 SftpView 队列自己的完成提示负责，避免重复）。
    fn apply_transfers_updated(
        &mut self,
        session_id: u64,
        label: String,
        verify_enabled: bool,
        snapshot: Vec<TransferView>,
        cx: &mut Context<Self>,
    ) {
        let idx = match self
            .transfer_sessions
            .iter()
            .position(|s| s.session_id == session_id)
        {
            Some(i) => i,
            None => {
                // 初始空快照不建条目（面板只展示有文件行的会话）。
                if snapshot.iter().all(|v| v.files.is_empty()) {
                    return;
                }
                self.transfer_sessions.push(GlobalTransferSession {
                    session_id,
                    label: label.clone(),
                    detached: false,
                    ended: false,
                    files: Vec::new(),
                });
                self.transfer_sessions.len() - 1
            }
        };
        let prev_files = self.transfer_sessions[idx].files.clone();
        let detached = self.transfer_sessions[idx].detached;
        let session_label = self.transfer_sessions[idx].label.clone();
        let mut merged = merge_global_files(&prev_files, &snapshot, verify_enabled);
        // 校验事件可能先于条目生成到达：待定结果在此落位（与 SftpView 同款竞态兜底）。
        let pending_keys: Vec<(u64, TransferId, u64)> = self
            .pending_global_verify
            .keys()
            .filter(|(sid, _, _)| *sid == session_id)
            .copied()
            .collect();
        for key in pending_keys {
            if let Some(state) = self.pending_global_verify.remove(&key)
                && let Some(file) = merged
                    .iter_mut()
                    .find(|f| f.batch == key.1 && f.file_key == key.2)
            {
                file.verify = state;
            }
        }
        if detached {
            for file in &merged {
                let was_running = prev_files
                    .iter()
                    .find(|p| p.batch == file.batch && p.file_key == file.file_key)
                    .map(|p| p.is_running())
                    .unwrap_or(false);
                if was_running && file.is_finished() {
                    match file.state {
                        FileState::Completed => self.add_toast(
                            ToastKind::Success,
                            format!("传输完成 · {}", file.name),
                            format!(
                                "{}「{}」已完成（{}）。",
                                if file.upload {
                                    "上传到"
                                } else {
                                    "下载自"
                                },
                                session_label,
                                format_size(file.total)
                            ),
                            cx,
                        ),
                        FileState::Failed => self.add_toast(
                            ToastKind::Error,
                            format!("传输失败 · {}", file.name),
                            file.error.clone().unwrap_or_else(|| "传输失败".into()),
                            cx,
                        ),
                        _ => {}
                    }
                }
            }
        }
        self.transfer_sessions[idx].label = label;
        self.transfer_sessions[idx].files = merged;
        self.maybe_release_detached(session_id);
        cx.notify();
    }

    /// 单文件校验结果落位；条目未生成时存待定表。标签已关闭的会话额外弹通知。
    fn apply_transfer_verified(
        &mut self,
        session_id: u64,
        batch: TransferId,
        file_key: u64,
        state: VerifyState,
        cx: &mut Context<Self>,
    ) {
        let mut matched = false;
        let mut notice: Option<(ToastKind, String, String)> = None;
        if let Some(session) = self
            .transfer_sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            if let Some(file) = session
                .files
                .iter_mut()
                .find(|f| f.batch == batch && f.file_key == file_key)
            {
                matched = true;
                file.verify = state.clone();
                if session.detached {
                    notice = match &state {
                        VerifyState::Mismatch { local, remote } => Some((
                            ToastKind::Error,
                            format!("传输校验不一致 · {}", file.name),
                            format!("本地摘要 {local} ≠ 远端摘要 {remote}，请重新传输。"),
                        )),
                        VerifyState::Unavailable(reason) => Some((
                            ToastKind::Warning,
                            format!("无法自动校验 · {}", file.name),
                            reason.clone(),
                        )),
                        _ => None,
                    };
                }
            }
        }
        if !matched {
            self.pending_global_verify
                .insert((session_id, batch, file_key), state);
        }
        if let Some((kind, title, message)) = notice {
            self.add_toast(kind, title, message, cx);
        }
        self.maybe_release_detached(session_id);
        cx.notify();
    }

    /// 标签已关闭且本会话全部文件终态（含校验终态）后，释放其命令通道，
    /// 工作器随之退出并断开（保留镜像记录供查看，直到用户清除）。
    fn maybe_release_detached(&mut self, session_id: u64) {
        let ready = self
            .transfer_sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .is_some_and(|s| {
                s.detached
                    && !s.ended
                    && !s.files.is_empty()
                    && s.files
                        .iter()
                        .all(|f| f.is_finished() && f.verify.is_terminal())
            });
        if ready {
            self.transfer_cmd_txs.remove(&session_id);
            if let Some(session) = self
                .transfer_sessions
                .iter_mut()
                .find(|s| s.session_id == session_id)
            {
                session.ended = true;
            }
        }
    }

    /// 全部会话在途文件数（标题栏「传输」按钮徽标）。
    pub fn running_transfer_count(&self) -> usize {
        self.transfer_sessions
            .iter()
            .map(|s| s.running_count())
            .sum()
    }

    /// 设置全局聚合限速（下发到所有存活工作器，新会话建立时自动套用）。
    pub fn set_global_rate_limit(&mut self, bps: Option<u64>, cx: &mut Context<Self>) {
        self.transfer_rate_bps = bps;
        for tx in self.transfer_cmd_txs.values() {
            let _ = tx.send(SftpWorkerCommand::SetRateLimit { bps });
        }
        cx.notify();
    }

    /// 暂停/继续全部会话传输（下发到所有存活工作器，新会话建立时自动套用）。
    pub fn set_transfers_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        self.transfers_paused = paused;
        for tx in self.transfer_cmd_txs.values() {
            let _ = tx.send(SftpWorkerCommand::SetPaused { paused });
        }
        cx.notify();
    }

    /// 取消全局中心中某个批次（会话可在标签关闭后继续存在）。
    pub fn cancel_global_batch(
        &mut self,
        session_id: u64,
        batch: TransferId,
        cx: &mut Context<Self>,
    ) {
        if let Some(tx) = self.transfer_cmd_txs.get(&session_id) {
            let _ = tx.send(SftpWorkerCommand::CancelBatch { id: batch });
        }
        cx.notify();
    }

    /// 清除某会话已完成的镜像行（工作器侧同步清理已完成批次）。
    pub fn clear_global_finished(&mut self, session_id: u64, cx: &mut Context<Self>) {
        if let Some(tx) = self.transfer_cmd_txs.get(&session_id) {
            let _ = tx.send(SftpWorkerCommand::ClearFinished);
        }
        if let Some(session) = self
            .transfer_sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            session.files.retain(|f| f.is_running());
        }
        cx.notify();
    }

    /// 关闭某个全局会话：释放通道（工作器退出并断开），镜像行保留并标记已结束。
    pub fn close_global_session(&mut self, session_id: u64, cx: &mut Context<Self>) {
        self.transfer_cmd_txs.remove(&session_id);
        if let Some(session) = self
            .transfer_sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            session.ended = true;
        }
        cx.notify();
    }

    // ------------------------------------------------------------ 终端标签操作

    pub fn disconnect_terminal(&mut self, terminal_index: usize, cx: &mut Context<Self>) {
        let title = if let Some(tab) = self.terminals.get_mut(terminal_index) {
            tab.disconnect();
            Some(tab.title.clone())
        } else {
            None
        };
        if let Some(title) = title {
            self.add_toast(
                ToastKind::Info,
                toasts::DISCONNECTED,
                format!("{title} 的会话已断开"),
                cx,
            );
        }
        cx.notify();
    }

    pub fn reconnect_terminal(
        &mut self,
        terminal_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.terminals.get(terminal_index) else {
            return;
        };
        if tab.mock {
            let title = if let Some(tab) = self.terminals.get_mut(terminal_index) {
                tab.reconnect_demo();
                Some(tab.title.clone())
            } else {
                None
            };
            if let Some(title) = title {
                self.add_toast(
                    ToastKind::Success,
                    toasts::CONNECTED_MOCK,
                    format!("已重新连接到 {title}"),
                    cx,
                );
            }
            cx.notify();
            return;
        }

        // 真实会话：关闭旧标签并重新建立连接
        let term_id = tab.id.clone();
        let host_id = tab.host_id.clone();
        let username = tab.username.clone();
        let address = tab.address.clone();
        let port = tab.port;
        let Some(tab_pos) = self
            .tabs
            .iter()
            .position(|t| matches!(&t.kind, TabKind::Terminal(tid) if tid == &term_id))
        else {
            return;
        };
        if let Some(id) = &host_id
            && self.hosts.iter().any(|h| &h.id == id)
        {
            self.close_tab(tab_pos, cx);
            self.connect_host(id, window, cx);
            return;
        }
        let target = if username.is_empty() {
            if port == 22 {
                address
            } else {
                format!("{address}:{port}")
            }
        } else if port == 22 {
            format!("{username}@{address}")
        } else {
            format!("{username}@{address}:{port}")
        };
        self.close_tab(tab_pos, cx);
        self.connect_quick(&target, window, cx);
    }

    pub fn submit_terminal_input(
        &mut self,
        terminal_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.terminals.get_mut(terminal_index) else {
            return;
        };
        let Some(input) = tab.demo_input() else {
            return;
        };
        let raw = input.read(cx).value().to_string();
        input.update(cx, |state, cx| state.set_value("", window, cx));
        tab.handle_command(&raw);
        let closed = tab.status == TerminalStatus::Closed;
        if closed {
            let title = tab.title.clone();
            self.add_toast(
                ToastKind::Info,
                toasts::DISCONNECTED,
                format!("{title} 的会话已断开"),
                cx,
            );
        }
        cx.notify();
    }

    /// 当前获得键盘焦点的演示终端页签（真实终端由 `TerminalView` 自行处理按键）。
    fn focused_demo_terminal_index(&self, window: &Window, cx: &App) -> Option<usize> {
        let focused = window.focused(cx)?;
        self.terminals.iter().position(|t| {
            t.demo_input()
                .map(|input| input.read(cx).focus_handle(cx) == focused)
                .unwrap_or(false)
        })
    }

    /// 是否任意终端（演示或真实）持有键盘焦点。
    pub fn any_terminal_focused(&self, window: &Window, cx: &App) -> bool {
        if self.focused_demo_terminal_index(window, cx).is_some() {
            return true;
        }
        let Some(focused) = window.focused(cx) else {
            return false;
        };
        self.terminals.iter().any(|t| {
            t.real_view()
                .map(|view| view.read(cx).focus_handle() == focused)
                .unwrap_or(false)
        })
    }

    // ------------------------------------------------------------ SFTP 标签

    fn open_sftp_password_prompt(
        &mut self,
        host: &HostEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = new_masked_input_app(window, cx, "输入 SSH 密码", "");
        let focus_target = input.clone();
        self.dialog = Some(DialogState::PasswordPrompt(PasswordPromptDialog {
            title: "输入 SSH 密码".into(),
            subtitle: "打开 SFTP 前需要先登录主机；密码将加密保存到保险库（可取消勾选）。".into(),
            context_label: format!("打开 SFTP · {}", host.display_name()),
            target: host.user_at_address(),
            field_label: "SSH 密码".into(),
            input,
            remember: true,
            show_remember: true,
            error: None,
            purpose: PasswordPurpose::OpenSftp {
                host_id: host.id.clone(),
            },
        }));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    fn open_sftp_quick_prompt(
        &mut self,
        title: &str,
        username: &str,
        address: &str,
        port: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = new_masked_input_app(window, cx, "输入 SSH 密码", "");
        let focus_target = input.clone();
        self.dialog = Some(DialogState::PasswordPrompt(PasswordPromptDialog {
            title: "输入 SSH 密码".into(),
            subtitle: "快速连接打开 SFTP 需要登录主机；密码仅用于本次连接，不会保存到保险库。"
                .into(),
            context_label: format!("打开 SFTP · {title}"),
            target: format!("{username}@{address}:{port}"),
            field_label: "SSH 密码".into(),
            input,
            remember: false,
            show_remember: false,
            error: None,
            purpose: PasswordPurpose::OpenSftpQuick {
                title: title.to_string(),
                username: username.to_string(),
                address: address.to_string(),
                port,
            },
        }));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    fn open_sftp_passphrase_prompt(
        &mut self,
        host: &HostEntry,
        credential_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cred_name = self
            .credentials
            .iter()
            .find(|c| c.id == credential_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "私钥凭据".into());
        let input = new_masked_input_app(window, cx, "输入私钥口令", "");
        let focus_target = input.clone();
        self.dialog = Some(DialogState::PasswordPrompt(PasswordPromptDialog {
            title: "输入私钥口令".into(),
            subtitle: format!("凭据「{cred_name}」的私钥已加密，请输入口令以打开 SFTP 连接。"),
            context_label: format!("打开 SFTP · {}", host.display_name()),
            target: host.user_at_address(),
            field_label: "私钥口令".into(),
            input,
            remember: true,
            show_remember: true,
            error: None,
            purpose: PasswordPurpose::OpenSftpPassphrase {
                host_id: host.id.clone(),
                credential_id,
            },
        }));
        self.context_menu = None;
        self.focus_entity_input(&focus_target, window, cx);
        cx.notify();
    }

    pub fn open_sftp_tab(
        &mut self,
        host_id: Option<String>,
        quick: Option<SftpTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_integrity(window, cx) {
            return;
        }
        let mut prepared: Option<ssh_backend::PreparedConnection> = None;
        let mut info = if let Some(id) = host_id {
            let Some(host) = self.hosts.iter().find(|h| h.id == id).cloned() else {
                self.add_toast(
                    ToastKind::Error,
                    "无法打开 SFTP",
                    "主机不存在或已被删除。",
                    cx,
                );
                return;
            };
            match ssh_backend::prepare_connection(
                &self.data_dir,
                &self.hosts,
                &self.credentials,
                &self.store,
                &host,
                None,
                None,
            ) {
                Ok(p) => prepared = Some(p),
                Err(PrepError::NeedPassword) => {
                    self.open_sftp_password_prompt(&host, window, cx);
                    return;
                }
                Err(PrepError::PassphraseRequired { credential_id }) => {
                    self.open_sftp_passphrase_prompt(&host, credential_id, window, cx);
                    return;
                }
                Err(PrepError::Message(message)) => {
                    self.add_toast(ToastKind::Error, "无法打开 SFTP", message, cx);
                    return;
                }
            }
            SftpSessionInfo {
                host_id: Some(host.id.clone()),
                title: host.display_name(),
                address: host.address.clone(),
                port: host.port,
                username: host.username.clone(),
                demo: true,
            }
        } else if let Some(t) = quick {
            SftpSessionInfo {
                host_id: None,
                title: t.title,
                address: t.address,
                port: t.port,
                username: t.username,
                demo: true,
            }
        } else {
            self.add_toast(
                ToastKind::Info,
                "打开 SFTP",
                "请先在左侧选择主机，或先连接一个主机后再打开 SFTP。",
                cx,
            );
            return;
        };

        // 同一主机允许重复打开多个 SFTP 标签（各自独立的 SSH/SFTP 会话）；
        // 重复标签标题加序号区分。需要回到已有标签时直接点标签即可。
        if let Some(existing_id) = &info.host_id {
            let existing_id = existing_id.clone();
            let same_host_tabs = self
                .tabs
                .iter()
                .filter(|t| match &t.kind {
                    TabKind::Sftp(view) => {
                        view.read(cx).host_id.as_deref() == Some(existing_id.as_str())
                    }
                    _ => false,
                })
                .count();
            if same_host_tabs > 0 {
                info.title = format!("{} ({})", info.title, same_host_tabs + 1);
            }
        }

        self.attach_sftp_view(info, prepared, window, cx);
    }

    /// 创建并挂载一个 SFTP 标签页；`prepared` 为 `None` 时退回临时/演示会话。
    pub(crate) fn attach_sftp_view(
        &mut self,
        info: SftpSessionInfo,
        prepared: Option<ssh_backend::PreparedConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = match prepared {
            Some(prepared) => {
                let parallel_files = self.settings.sftp_parallel.clamp(1, 10) as usize;
                let app_event_tx = self.event_tx.clone();
                let sync_meta = SyncSessionMeta {
                    data_dir: self.data_dir.clone(),
                    host_id: info.host_id.clone(),
                    host_label: info.title.clone(),
                    address: info.address.clone(),
                    port: info.port,
                    username: info.username.clone(),
                };
                cx.new(|cx| {
                    SftpView::new_real(
                        info,
                        prepared,
                        app_event_tx,
                        sync_meta,
                        parallel_files,
                        window,
                        cx,
                    )
                })
            }
            None => cx.new(|cx| SftpView::new(info, window, cx)),
        };
        let (session_id, cmd_tx) = view.update(cx, |view, cx| {
            view.set_bookmarks(self.bookmarks.clone(), cx);
            (view.worker_session_id(), view.worker_tx_clone())
        });
        if session_id != 0
            && let Some(tx) = cmd_tx.clone()
        {
            // 全局限速/暂停对新会话自动生效；登记通道供全局中心后续下发命令。
            let _ = tx.send(SftpWorkerCommand::SetRateLimit {
                bps: self.transfer_rate_bps,
            });
            let _ = tx.send(SftpWorkerCommand::SetPaused {
                paused: self.transfers_paused,
            });
            self.transfer_cmd_txs.insert(session_id, tx);
        }
        let sub = cx.subscribe(
            &view,
            |this, entity, event: &SftpViewEvent, cx| match event {
                SftpViewEvent::Toast {
                    kind,
                    title,
                    message,
                } => {
                    this.add_toast(*kind, title.clone(), message.clone(), cx);
                }
                SftpViewEvent::SyncRecordsChanged => {
                    this.refresh_sync_records(cx);
                }
                SftpViewEvent::SessionStateChanged => {
                    this.save_session(cx);
                }
                SftpViewEvent::ReconnectRequested => {
                    this.handle_sftp_reconnect_requested(entity.clone(), cx);
                }
                SftpViewEvent::RemoteRestoreFinished { result } => {
                    this.refresh_sync_records(cx);
                    match result {
                        Ok(()) => {
                            this.set_sync_notice(true, "远端数据恢复完成，已写回原始位置。", cx)
                        }
                        Err(err) => {
                            this.set_sync_notice(false, format!("远端数据恢复失败：{err}"), cx)
                        }
                    }
                }
                SftpViewEvent::BookmarkAddRequested { bookmark } => {
                    this.add_bookmark(bookmark.clone(), cx);
                }
                SftpViewEvent::BookmarkRemoveRequested { id } => {
                    this.remove_bookmark(id, cx);
                }
            },
        );
        self.sftp_subs.push(sub);
        let tab_id = self.alloc_tab_id();
        self.tabs.push(TabEntry {
            id: tab_id,
            kind: TabKind::Sftp(view),
        });
        self.active_tab = self.tabs.len() - 1;
        self.context_menu = None;
        self.tab_menu_open = false;
        self.save_session(cx);
        cx.notify();
    }

    // ------------------------------------------------------------ 会话恢复

    fn build_session_state(&self, cx: &App) -> SessionState {
        let mut tabs = Vec::new();
        let mut active_tab = 0usize;
        let mut restorable = 0usize;
        for (idx, tab) in self.tabs.iter().enumerate() {
            match &tab.kind {
                TabKind::Terminal(term_id) => {
                    let Some(term) = self.terminals.iter().find(|t| &t.id == term_id) else {
                        continue;
                    };
                    if term.mock {
                        continue;
                    }
                    if idx == self.active_tab {
                        active_tab = restorable + 1;
                    }
                    restorable += 1;
                    tabs.push(SessionTab::Terminal(TerminalSession {
                        host_id: term.host_id.clone(),
                        title: term.title.clone(),
                        username: term.username.clone(),
                        address: term.address.clone(),
                        port: term.port,
                        encoding: term.encoding.clone(),
                    }));
                }
                TabKind::Sftp(view) => {
                    if idx == self.active_tab {
                        active_tab = restorable + 1;
                    }
                    restorable += 1;
                    let snap = view.read(cx);
                    tabs.push(SessionTab::Sftp(SftpSession {
                        host_id: snap.host_id.clone(),
                        title: snap.title.clone(),
                        username: snap.username.clone(),
                        address: snap.address.clone(),
                        port: snap.port,
                        pane: snap.session_snapshot(),
                    }));
                }
                _ => {}
            }
        }
        SessionState { active_tab, tabs }
    }

    fn save_session(&self, cx: &mut Context<Self>) {
        let state = self.build_session_state(cx);
        crate::session::save_session(&self.data_dir, &state);
    }

    fn apply_pane_to_last_sftp(
        &mut self,
        pane: &SftpPaneSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = match self.tabs.last().map(|t| &t.kind) {
            Some(TabKind::Sftp(view)) => view.clone(),
            _ => return,
        };
        view.update(cx, |view, cx| view.apply_restored_state(pane, window, cx));
    }

    /// 挂载一个已创建的 SFTP 视图为新标签（连接型与恢复占位共用）。
    fn mount_sftp_view(&mut self, view: Entity<SftpView>, cx: &mut Context<Self>) {
        let (session_id, cmd_tx) = view.update(cx, |view, cx| {
            view.set_bookmarks(self.bookmarks.clone(), cx);
            (view.worker_session_id(), view.worker_tx_clone())
        });
        if session_id != 0
            && let Some(tx) = cmd_tx.clone()
        {
            // 全局限速/暂停对新会话自动生效；登记通道供全局中心后续下发命令。
            let _ = tx.send(SftpWorkerCommand::SetRateLimit {
                bps: self.transfer_rate_bps,
            });
            let _ = tx.send(SftpWorkerCommand::SetPaused {
                paused: self.transfers_paused,
            });
            self.transfer_cmd_txs.insert(session_id, tx);
        }
        let sub = cx.subscribe(
            &view,
            |this, entity, event: &SftpViewEvent, cx| match event {
                SftpViewEvent::Toast {
                    kind,
                    title,
                    message,
                } => {
                    this.add_toast(*kind, title.clone(), message.clone(), cx);
                }
                SftpViewEvent::SyncRecordsChanged => {
                    this.refresh_sync_records(cx);
                }
                SftpViewEvent::SessionStateChanged => {
                    this.save_session(cx);
                }
                SftpViewEvent::ReconnectRequested => {
                    this.handle_sftp_reconnect_requested(entity.clone(), cx);
                }
                SftpViewEvent::RemoteRestoreFinished { result } => {
                    this.refresh_sync_records(cx);
                    match result {
                        Ok(()) => {
                            this.set_sync_notice(true, "远端数据恢复完成，已写回原始位置。", cx)
                        }
                        Err(err) => {
                            this.set_sync_notice(false, format!("远端数据恢复失败：{err}"), cx)
                        }
                    }
                }
                SftpViewEvent::BookmarkAddRequested { bookmark } => {
                    this.add_bookmark(bookmark.clone(), cx);
                }
                SftpViewEvent::BookmarkRemoveRequested { id } => {
                    this.remove_bookmark(id, cx);
                }
            },
        );
        self.sftp_subs.push(sub);
        let tab_id = self.alloc_tab_id();
        self.tabs.push(TabEntry {
            id: tab_id,
            kind: TabKind::Sftp(view),
        });
        self.active_tab = self.tabs.len() - 1;
        self.context_menu = None;
        self.tab_menu_open = false;
        self.save_session(cx);
        cx.notify();
    }

    fn handle_sftp_reconnect_requested(
        &mut self,
        entity: Entity<SftpView>,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self.tabs.iter().position(|t| match &t.kind {
            TabKind::Sftp(v) => v.entity_id() == entity.entity_id(),
            _ => false,
        }) else {
            return;
        };
        let (host_id, title, username, address, port) = match &self.tabs[pos].kind {
            TabKind::Sftp(view) => {
                let r = view.read(cx);
                (
                    r.host_id.clone(),
                    r.title.clone(),
                    r.username.clone(),
                    r.address.clone(),
                    r.port,
                )
            }
            _ => return,
        };
        self.close_tab(pos, cx);
        self.pending_sftp_reconnect = Some(if let Some(host_id) = host_id {
            PendingSftpReconnect::Saved(host_id)
        } else {
            PendingSftpReconnect::Quick(SftpTarget {
                title,
                username,
                address,
                port,
            })
        });
        cx.notify();
    }

    /// 解锁后恢复上次会话：已保存主机自动重连，快速连接恢复为需手动重连的标签。
    fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_restored {
            return;
        }
        self.session_restored = true;
        let Some(state) = crate::session::load_session(&self.data_dir) else {
            return;
        };
        if state.tabs.is_empty() {
            return;
        }
        let mut restored = 0usize;
        for tab in state.tabs {
            match tab {
                SessionTab::Terminal(ts) => {
                    let saved_host = ts
                        .host_id
                        .as_deref()
                        .and_then(|id| self.hosts.iter().find(|h| h.id == id).cloned());
                    if let Some(host) = saved_host {
                        self.connect_host_now(&host, None, window, cx);
                        restored += 1;
                    } else {
                        // 快速连接（或主机已删除）：恢复为已关闭标签，点「重连」走原有快速重连流程。
                        let term_id = crate::runtime::next_id("term");
                        let (command_tx, _rx) =
                            tokio::sync::mpsc::unbounded_channel::<SessionCommand>();
                        let theme = cx.theme().clone();
                        let font_family = self.settings.terminal_font_family.clone();
                        let font_size = self.settings.terminal_font_size;
                        let mut terminal = TerminalTab::new_connecting(
                            term_id.clone(),
                            ts.host_id.clone(),
                            ts.title.clone(),
                            ts.title.clone(),
                            ts.address.clone(),
                            ts.port,
                            ts.username.clone(),
                            ts.encoding.clone(),
                            false,
                            &theme,
                            &font_family,
                            font_size,
                            command_tx,
                            cx,
                        );
                        terminal.status = TerminalStatus::Closed;
                        self.terminals.push(terminal);
                        let tab_id = self.alloc_tab_id();
                        self.tabs.push(TabEntry {
                            id: tab_id,
                            kind: TabKind::Terminal(term_id),
                        });
                        self.active_tab = self.tabs.len() - 1;
                        restored += 1;
                    }
                }
                SessionTab::Sftp(ss) => {
                    let saved_host = ss
                        .host_id
                        .as_deref()
                        .and_then(|id| self.hosts.iter().find(|h| h.id == id).cloned());
                    if let Some(host) = saved_host {
                        let before = self.tabs.len();
                        self.open_sftp_tab(Some(host.id.clone()), None, window, cx);
                        if self.tabs.len() > before {
                            self.apply_pane_to_last_sftp(&ss.pane, window, cx);
                            restored += 1;
                        }
                    } else {
                        let info = SftpSessionInfo {
                            host_id: ss.host_id.clone(),
                            title: ss.title.clone(),
                            address: ss.address.clone(),
                            port: ss.port,
                            username: ss.username.clone(),
                            demo: false,
                        };
                        let pane = ss.pane.clone();
                        let view = cx
                            .new(|cx| SftpView::new_restored_unconnected(info, &pane, window, cx));
                        self.mount_sftp_view(view, cx);
                        self.apply_pane_to_last_sftp(&pane, window, cx);
                        restored += 1;
                    }
                }
            }
        }
        if restored > 0 {
            if state.active_tab < self.tabs.len() {
                self.active_tab = state.active_tab;
            }
            self.add_toast(
                ToastKind::Info,
                "会话已恢复",
                format!("已恢复 {restored} 个标签（终端 / SFTP），快速连接标签需手动重连。"),
                cx,
            );
        }
        self.save_session(cx);
        cx.notify();
    }

    // ------------------------------------------------------------ 标签页管理

    pub fn open_welcome_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(pos) = self
            .tabs
            .iter()
            .position(|t| matches!(t.kind, TabKind::Welcome))
        {
            self.active_tab = pos;
        } else {
            let id = self.alloc_tab_id();
            self.tabs.insert(
                0,
                TabEntry {
                    id,
                    kind: TabKind::Welcome,
                },
            );
            self.active_tab = 0;
        }
        self.save_session(cx);
        cx.notify();
    }

    pub fn open_settings_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(pos) = self
            .tabs
            .iter()
            .position(|t| matches!(t.kind, TabKind::Settings))
        {
            self.active_tab = pos;
        } else {
            let id = self.alloc_tab_id();
            self.tabs.push(TabEntry {
                id,
                kind: TabKind::Settings,
            });
            self.active_tab = self.tabs.len() - 1;
        }
        self.tab_menu_open = false;
        self.save_session(cx);
        cx.notify();
    }

    pub fn select_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.active_tab = index;
            self.tab_menu_open = false;
            self.context_menu = None;
            self.save_session(cx);
            cx.notify();
        }
    }

    pub fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if matches!(self.tabs[index].kind, TabKind::Welcome) {
            // 欢迎页是常驻标签，不关闭
            return;
        }
        let removed = self.tabs.remove(index);
        match &removed.kind {
            TabKind::Terminal(term_id) => {
                let term_id = term_id.clone();
                self.terminals.retain(|t| t.id != term_id);
            }
            TabKind::Sftp(entity) => {
                // 有在途传输时把工作器移交全局传输中心保活；否则释放通道克隆，
                // 视图销毁后工作器通道关闭、会话随之清理。
                let session_id = entity.update(cx, |view, _cx| view.worker_session_id());
                let detached = entity.update(cx, |view, _cx| view.detach_for_global_center());
                match detached {
                    Some((detached_id, label)) => {
                        if let Some(session) = self
                            .transfer_sessions
                            .iter_mut()
                            .find(|s| s.session_id == detached_id)
                        {
                            session.detached = true;
                        } else {
                            self.transfer_sessions.push(GlobalTransferSession {
                                session_id: detached_id,
                                label,
                                detached: true,
                                ended: false,
                                files: Vec::new(),
                            });
                        }
                        self.add_toast(
                            ToastKind::Info,
                            "标签已关闭，传输继续",
                            "在途传输已移交全局传输中心，可在右上角「传输」中查看、暂停、限速或取消。",
                            cx,
                        );
                    }
                    None => {
                        if session_id != 0 {
                            self.transfer_cmd_txs.remove(&session_id);
                        }
                    }
                }
            }
            _ => {}
        }
        if self.tabs.is_empty() {
            let id = self.alloc_tab_id();
            self.tabs.push(TabEntry {
                id,
                kind: TabKind::Welcome,
            });
            self.active_tab = 0;
        } else if self.active_tab > index {
            self.active_tab -= 1;
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.save_session(cx);
        cx.notify();
    }

    pub fn close_active_tab(&mut self, cx: &mut Context<Self>) {
        self.close_tab(self.active_tab, cx);
    }

    /// 当前上下文关联的主机 id：终端标签取会话主机；否则取侧栏选中主机。
    pub fn current_context_host_id(&self) -> Option<String> {
        if let Some(tab) = self.tabs.get(self.active_tab) {
            if let TabKind::Terminal(term_id) = &tab.kind {
                if let Some(term) = self.terminals.iter().find(|t| &t.id == term_id) {
                    if term.host_id.is_some() {
                        return term.host_id.clone();
                    }
                }
            }
            if let TabKind::Sftp(view) = &tab.kind {
                let _ = view;
            }
        }
        self.selected_host.clone()
    }

    pub fn open_sftp_for_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 快速连接（未保存主机）的终端标签：复用其内存中的已解析连接参数直接开 SFTP，
        // 不再要求用户重新输入密码（该凭据只存在于该标签的内存里，关闭标签即释放）。
        if let Some(tab) = self.tabs.get(self.active_tab)
            && let TabKind::Terminal(term_id) = &tab.kind
        {
            let term_id = term_id.clone();
            if let Some(term) = self.terminals.iter().find(|t| t.id == term_id)
                && term.host_id.is_none()
                && let Some(prepared) = term.quick_prepared.clone()
            {
                let info = SftpSessionInfo {
                    host_id: None,
                    title: term.title.clone(),
                    address: term.address.clone(),
                    port: term.port,
                    username: term.username.clone(),
                    demo: false,
                };
                self.attach_sftp_view(info, Some((*prepared).clone()), window, cx);
                return;
            }
        }
        let host_id = self.current_context_host_id();
        if host_id.is_some() {
            self.open_sftp_tab(host_id, None, window, cx);
        } else {
            self.add_toast(
                ToastKind::Info,
                "打开 SFTP",
                "请先选择一个主机或连接一个终端会话。",
                cx,
            );
        }
    }

    /// 某主机当前启用的转发规则（会话初始集与下发集共用同一口径）。
    pub fn desired_forwards(&self, host_id: Option<&str>) -> Vec<ForwardRuleUi> {
        self.forwards
            .iter()
            .filter(|f| f.enabled && f.host_id.as_deref() == host_id)
            .cloned()
            .collect()
    }

    /// 把某主机最新规则集下发给其第一个已连接终端会话（其余同主机终端不重复承载，
    /// 避免监听端口冲突）。无已连接会话时无操作，下次连接时由初始规则集生效。
    pub fn push_forwards_to_terminals(&mut self, host_id: Option<&str>, cx: &mut Context<Self>) {
        let Some(host_id) = host_id else {
            return;
        };
        let desired = self.desired_forwards(Some(host_id));
        if let Some(tab) = self
            .terminals
            .iter()
            .find(|t| t.host_id.as_deref() == Some(host_id) && t.status.is_connected())
        {
            if let Some(tx) = &tab.command_tx {
                let _ = tx.send(SessionCommand::SetForwards(desired));
            }
        }
        cx.notify();
    }

    pub fn toggle_forward_enabled(&mut self, rule_id: &str, cx: &mut Context<Self>) {
        let Some(rule) = self.forwards.iter().find(|f| f.id == rule_id).cloned() else {
            return;
        };
        let mut updated = rule.clone();
        updated.enabled = !updated.enabled;
        match self.store.upsert_forward(updated) {
            Ok(()) => {
                self.reload_data(cx);
                self.push_forwards_to_terminals(rule.host_id.as_deref(), cx);
                self.add_toast(
                    ToastKind::Info,
                    if rule.enabled {
                        "转发规则已停用"
                    } else {
                        "转发规则已启用"
                    },
                    format!(
                        "「{}」{}（将在关联主机的终端会话期间生效）",
                        rule.name,
                        if rule.enabled {
                            "已停用"
                        } else {
                            "已启用"
                        }
                    ),
                    cx,
                );
            }
            Err(err) => self.add_toast(ToastKind::Error, "操作失败", err, cx),
        }
        cx.notify();
    }

    pub fn active_sftp_view(&self) -> Option<Entity<SftpView>> {
        match self.tabs.get(self.active_tab).map(|t| &t.kind) {
            Some(TabKind::Sftp(view)) => Some(view.clone()),
            _ => None,
        }
    }

    // ------------------------------------------------------------ 同步记录 / 传输备份

    /// 打开「同步记录」独立窗口（已打开时刷新并激活）。
    pub fn open_sync_records_window(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.sync_records_window {
            let alive = handle
                .update(cx, |_, window, _| {
                    window.activate_window();
                })
                .is_ok();
            if alive {
                self.refresh_sync_records(cx);
                return;
            }
            self.sync_records_window = None;
        }
        let data_dir = self.data_dir.clone();
        let view = if let Some(view) = &self.sync_records_view {
            view.update(cx, |view, cx| view.reload(cx));
            view.clone()
        } else {
            let view = cx.new(|cx| SyncRecordsView::new(data_dir, cx));
            let sub = cx.subscribe(&view, |this, _view, event: &SyncRecordsViewEvent, cx| {
                this.handle_sync_records_event(event.clone(), cx);
            });
            self._subs.push(sub);
            self.sync_records_view = Some(view.clone());
            view
        };
        let bounds = Bounds::centered(None, size(px(1040.), px(680.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Lilac · 同步记录".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(px(820.), px(520.))),
            app_id: Some("lilac-sync-records".into()),
            ..Default::default()
        };
        let view_for_window = view.clone();
        let task = gpui_kit::open_window(options, cx, move |_window, _cx| view_for_window.clone());
        cx.spawn(async move |this, cx| match task.await {
            Ok((handle, _)) => {
                let _ = this.update(cx, |app, cx| {
                    app.sync_records_window = Some(handle);
                    app.refresh_sync_records(cx);
                });
            }
            Err(err) => tracing::error!("打开同步记录窗口失败: {err:#}"),
        })
        .detach();
        self.refresh_sync_records(cx);
    }

    fn close_sync_records_window(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.sync_records_window.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    /// 重新加载同步记录索引、刷新计数与已打开的同步记录窗口。
    pub fn refresh_sync_records(&mut self, cx: &mut Context<Self>) {
        let index = sync_records::load_index(&self.data_dir);
        self.sync_record_count = index.records.len();
        if let Some(view) = &self.sync_records_view {
            view.update(cx, |view, cx| view.reload(cx));
        }
        cx.notify();
    }

    fn set_sync_notice(&self, ok: bool, text: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(view) = &self.sync_records_view {
            let text = text.into();
            view.update(cx, |view, cx| view.set_notice(ok, text, cx));
        }
    }

    fn handle_sync_records_event(&mut self, event: SyncRecordsViewEvent, cx: &mut Context<Self>) {
        match event {
            SyncRecordsViewEvent::RestoreFile {
                record_id,
                file_index,
            } => self.restore_sync_file(&record_id, file_index, cx),
            SyncRecordsViewEvent::RestoreRecord { record_id } => {
                self.restore_sync_record(&record_id, cx)
            }
            SyncRecordsViewEvent::DeleteRecord { record_id } => {
                self.delete_sync_record(&record_id, cx)
            }
        }
    }

    fn find_sftp_view_for_record(&self, record: &SyncRecord, cx: &App) -> Option<Entity<SftpView>> {
        for tab in &self.tabs {
            if let TabKind::Sftp(view) = &tab.kind
                && view.read(cx).can_restore_remote(record)
            {
                return Some(view.clone());
            }
        }
        None
    }

    fn restore_sync_file(&mut self, record_id: &str, file_index: usize, cx: &mut Context<Self>) {
        let index = sync_records::load_index(&self.data_dir);
        let Some(record) = index.records.iter().find(|r| r.id == record_id).cloned() else {
            self.set_sync_notice(false, "同步记录不存在或已被删除。", cx);
            return;
        };
        let Some(file) = record.files.get(file_index).cloned() else {
            self.set_sync_notice(false, "备份文件条目不存在。", cx);
            return;
        };
        if !file.backed_up {
            self.set_sync_notice(false, "该文件在传输前没有已存在的目标文件，无需恢复。", cx);
            return;
        }
        let Some(backup_path) = sync_records::backup_abs_path(&self.data_dir, &record, &file)
        else {
            self.set_sync_notice(false, "备份路径缺失，无法恢复。", cx);
            return;
        };
        if !backup_path.is_file() {
            self.set_sync_notice(
                false,
                format!("备份文件不存在：{}", backup_path.display()),
                cx,
            );
            return;
        }
        match record.direction {
            SyncDirection::Download => {
                match sync_records::restore_local_backup(&self.data_dir, &record, &file) {
                    Ok(()) => {
                        let _ = sync_records::mark_file_restored(
                            &self.data_dir,
                            &record.id,
                            file_index,
                        );
                        let msg = format!("已恢复「{}」到 {}", file.name, file.target);
                        self.add_toast(ToastKind::Success, "数据恢复完成", msg.clone(), cx);
                        self.refresh_sync_records(cx);
                        self.set_sync_notice(true, msg, cx);
                    }
                    Err(err) => {
                        self.add_toast(ToastKind::Error, "数据恢复失败", err.clone(), cx);
                        self.set_sync_notice(false, err, cx);
                    }
                }
            }
            SyncDirection::Upload => {
                self.dispatch_remote_restore(&record, file_index, &backup_path, cx);
            }
        }
    }

    fn restore_sync_record(&mut self, record_id: &str, cx: &mut Context<Self>) {
        let index = sync_records::load_index(&self.data_dir);
        let Some(record) = index.records.iter().find(|r| r.id == record_id).cloned() else {
            self.set_sync_notice(false, "同步记录不存在或已被删除。", cx);
            return;
        };
        let pending = record.pending_restore_indices();
        if pending.is_empty() {
            self.set_sync_notice(
                false,
                "这条记录没有需要恢复的备份文件（无覆盖备份或已全部恢复）。",
                cx,
            );
            return;
        }
        match record.direction {
            SyncDirection::Download => {
                let mut ok_count = 0usize;
                let mut errors: Vec<String> = Vec::new();
                for file_index in pending {
                    let Some(file) = record.files.get(file_index) else {
                        continue;
                    };
                    match sync_records::restore_local_backup(&self.data_dir, &record, file) {
                        Ok(()) => {
                            let _ = sync_records::mark_file_restored(
                                &self.data_dir,
                                &record.id,
                                file_index,
                            );
                            ok_count += 1;
                        }
                        Err(err) => errors.push(err),
                    }
                }
                if errors.is_empty() {
                    let msg = format!("已恢复 {ok_count} 个本地文件到原始位置。");
                    self.add_toast(ToastKind::Success, "数据恢复完成", msg.clone(), cx);
                    self.refresh_sync_records(cx);
                    self.set_sync_notice(true, msg, cx);
                } else {
                    let msg = format!(
                        "已恢复 {ok_count} 个文件，{} 个失败：{}",
                        errors.len(),
                        errors.join("；")
                    );
                    self.add_toast(ToastKind::Error, "部分恢复失败", msg.clone(), cx);
                    self.refresh_sync_records(cx);
                    self.set_sync_notice(false, msg, cx);
                }
            }
            SyncDirection::Upload => {
                let Some(view) = self.find_sftp_view_for_record(&record, cx) else {
                    let msg =
                        "没有已连接该主机的 SFTP 会话；请先打开该主机的 SFTP 标签页，再回来恢复。";
                    self.add_toast(ToastKind::Warning, "无法恢复远端文件", msg, cx);
                    self.set_sync_notice(false, msg, cx);
                    return;
                };
                let mut submitted = 0usize;
                let mut skipped = 0usize;
                for file_index in pending {
                    let Some(file) = record.files.get(file_index) else {
                        continue;
                    };
                    let Some(backup_path) =
                        sync_records::backup_abs_path(&self.data_dir, &record, file)
                    else {
                        skipped += 1;
                        continue;
                    };
                    if !backup_path.is_file() {
                        skipped += 1;
                        continue;
                    }
                    let rid = record.id.clone();
                    let remote_path = file.target.clone();
                    let ok = view.update(cx, |v, cx| {
                        v.submit_remote_restore(rid, file_index, backup_path, remote_path, cx)
                    });
                    if ok {
                        submitted += 1;
                    } else {
                        skipped += 1;
                    }
                }
                if submitted > 0 {
                    let msg = if skipped > 0 {
                        format!(
                            "已提交 {submitted} 个远端恢复任务（{skipped} 个备份缺失或跳过）；完成后自动更新记录。"
                        )
                    } else {
                        format!("已提交 {submitted} 个远端恢复任务；完成后自动更新记录状态。")
                    };
                    self.add_toast(ToastKind::Info, "正在恢复远端数据", msg.clone(), cx);
                    self.set_sync_notice(true, msg, cx);
                } else {
                    let msg = "没有可用的备份文件，或 SFTP 会话当前不可用。";
                    self.add_toast(ToastKind::Warning, "无法恢复远端文件", msg, cx);
                    self.set_sync_notice(false, msg, cx);
                }
            }
        }
    }

    fn dispatch_remote_restore(
        &mut self,
        record: &SyncRecord,
        file_index: usize,
        backup_path: &Path,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = record.files.get(file_index) else {
            return;
        };
        let Some(view) = self.find_sftp_view_for_record(record, cx) else {
            let msg = "没有已连接该主机的 SFTP 会话；请先打开该主机的 SFTP 标签页，再回来恢复。";
            self.add_toast(ToastKind::Warning, "无法恢复远端文件", msg, cx);
            self.set_sync_notice(false, msg, cx);
            return;
        };
        let record_id = record.id.clone();
        let local_path = backup_path.to_path_buf();
        let remote_path = file.target.clone();
        let ok = view.update(cx, |v, cx| {
            v.submit_remote_restore(record_id, file_index, local_path, remote_path, cx)
        });
        if ok {
            let msg = format!(
                "已将「{}」的恢复任务提交到 SFTP 会话，写回 {}。",
                file.name, file.target
            );
            self.add_toast(ToastKind::Info, "正在恢复远端数据", msg.clone(), cx);
            self.set_sync_notice(true, msg, cx);
        } else {
            let msg = "SFTP 会话当前不可用，请等待连接完成后重试。";
            self.set_sync_notice(false, msg, cx);
        }
    }

    fn delete_sync_record(&mut self, record_id: &str, cx: &mut Context<Self>) {
        match sync_records::remove_record(&self.data_dir, record_id) {
            Ok(()) => {
                self.add_toast(
                    ToastKind::Info,
                    "同步记录已删除",
                    "记录及其备份文件已移除，已恢复到目标的文件不受影响。",
                    cx,
                );
                self.refresh_sync_records(cx);
                self.set_sync_notice(true, "同步记录已删除。", cx);
            }
            Err(err) => {
                self.add_toast(ToastKind::Error, "删除同步记录失败", err.clone(), cx);
                self.set_sync_notice(false, err, cx);
            }
        }
    }

    // ------------------------------------------------------------ 命令面板与目录书签

    /// 加入书签（SFTP 视图事件入口）：去重更新后加密落库并广播到全部 SFTP 标签。
    pub fn add_bookmark(&mut self, bookmark: DirectoryBookmark, cx: &mut Context<Self>) {
        crate::bookmarks::upsert_bookmark(&mut self.bookmarks, bookmark);
        if let Err(err) = self.store.save_bookmarks(&self.bookmarks) {
            self.add_toast(
                ToastKind::Error,
                "书签保存失败",
                format!("{err} 书签仅在本次运行中保留。"),
                cx,
            );
        }
        self.broadcast_bookmarks(cx);
    }

    /// 移除书签（SFTP 视图事件入口）。
    pub fn remove_bookmark(&mut self, id: &str, cx: &mut Context<Self>) {
        if crate::bookmarks::remove_bookmark(&mut self.bookmarks, id) {
            if let Err(err) = self.store.save_bookmarks(&self.bookmarks) {
                self.add_toast(
                    ToastKind::Error,
                    "书签保存失败",
                    format!("{err} 删除仅在本次运行中生效。"),
                    cx,
                );
            }
            self.broadcast_bookmarks(cx);
        }
    }

    fn broadcast_bookmarks(&self, cx: &mut Context<Self>) {
        if self.bookmarks.is_empty()
            && self
                .tabs
                .iter()
                .all(|t| !matches!(t.kind, TabKind::Sftp(_)))
        {
            return;
        }
        let list = self.bookmarks.clone();
        for tab in &self.tabs {
            if let TabKind::Sftp(view) = &tab.kind {
                let list = list.clone();
                let _ = view.update(cx, |view, cx| view.set_bookmarks(list, cx));
            }
        }
    }

    fn first_sftp_view(&self) -> Option<Entity<SftpView>> {
        self.tabs.iter().find_map(|t| match &t.kind {
            TabKind::Sftp(view) => Some(view.clone()),
            _ => None,
        })
    }

    /// 命令面板打开：清空查询、选中首项、聚焦搜索框。
    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.is_locked() || self.store.needs_setup() || self.dialog.is_some() {
            return;
        }
        self.palette_open = true;
        self.palette_selected = 0;
        self.palette_last_query.clear();
        let input = self.palette_input.clone();
        input.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.focus_entity_input(&input, window, cx);
        cx.notify();
    }

    pub fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.palette_enter_pending = false;
        self.focus_root(window, cx);
        cx.notify();
    }

    /// 按当前查询过滤出的可见命令项（浮层渲染与键盘导航共用）。
    pub fn palette_visible_items(&self, cx: &App) -> Vec<PaletteItem> {
        let query = self.palette_input.read(cx).value().to_string();
        let items = build_palette_items(self, cx);
        filter_palette_items(&items, &query)
            .into_iter()
            .cloned()
            .collect()
    }

    fn palette_move(&mut self, delta: i32, cx: &mut Context<Self>) {
        let count = self.palette_visible_items(cx).len();
        if count == 0 {
            return;
        }
        let current = self.palette_selected.min(count - 1) as i32;
        self.palette_selected = (current + delta).rem_euclid(count as i32) as usize;
        cx.notify();
    }

    /// 执行当前选中项（回车路径：先关面板再执行，含打开对话框等需要 Window 的动作）。
    pub fn run_palette_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.palette_visible_items(cx);
        if items.is_empty() {
            return;
        }
        let index = self.palette_selected.min(items.len() - 1);
        let action = items[index].action.clone();
        self.activate_palette_action(action, window, cx);
    }

    /// 点击条目路径：关闭面板并执行动作。
    pub fn activate_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_command_palette(window, cx);
        self.run_palette_action(action, window, cx);
    }

    fn run_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PaletteAction::SwitchTab(index) => self.select_tab(index, cx),
            PaletteAction::OpenTerminal(host_id) => self.connect_host(&host_id, window, cx),
            PaletteAction::OpenSftp(host_id) => self.open_sftp_tab(Some(host_id), None, window, cx),
            PaletteAction::JumpBookmark(id) => self.jump_to_bookmark_by_id(&id, window, cx),
            PaletteAction::BookmarkCurrent { side, add } => {
                if let Some(view) = self.active_sftp_view() {
                    view.update(cx, |view, cx| {
                        if add {
                            view.open_bookmark_dialog_current(side, window, cx);
                        } else {
                            view.remove_bookmark_current(side, cx);
                        }
                    });
                }
            }
            PaletteAction::NewHost => self.open_host_dialog(None, window, cx),
            PaletteAction::NewCredential => self.open_credential_dialog(None, window, cx),
            PaletteAction::NewForward => self.open_forward_dialog(None, window, cx),
            PaletteAction::QuickConnect => self.focus_quick_connect(window, cx),
            PaletteAction::OpenWelcome => self.open_welcome_tab(cx),
            PaletteAction::OpenSettings => self.open_settings_tab(cx),
            PaletteAction::OpenSyncRecords => self.open_sync_records_window(window, cx),
            PaletteAction::ToggleTheme => self.toggle_theme(cx),
            PaletteAction::CloseActiveTab => self.close_active_tab(cx),
            PaletteAction::LockVault => self.request_lock_vault(window, cx),
        }
    }

    /// 跳转目录书签：本地跳到任一 SFTP 标签（优先当前）；远程跳到归属主机的
    /// SFTP 标签，没有则先打开该主机的 SFTP（连接中排队跳转）。
    fn jump_to_bookmark_by_id(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bookmark) = self.bookmarks.iter().find(|b| b.id == id).cloned() else {
            return;
        };
        match bookmark.side {
            BookmarkSide::Local => {
                // 优先当前 SFTP 标签，否则任意已打开的 SFTP 标签。
                let target = self.active_sftp_view().or_else(|| self.first_sftp_view());
                match target {
                    Some(view) => {
                        let _ = view
                            .update(cx, |view, cx| view.jump_to_bookmark(&bookmark, window, cx));
                    }
                    None => self.add_toast(
                        ToastKind::Warning,
                        "无 SFTP 标签页",
                        "本地书签需要在 SFTP 标签页中跳转，请先打开任意 SFTP 会话。",
                        cx,
                    ),
                }
            }
            BookmarkSide::Remote => {
                // 先找已打开且归属匹配的 SFTP 标签。
                let mut found: Option<(usize, Entity<SftpView>)> = None;
                for (index, tab) in self.tabs.iter().enumerate() {
                    if let TabKind::Sftp(view) = &tab.kind
                        && bookmark
                            .host_matches(view.read(cx).host_id.as_deref(), &view.read(cx).title)
                    {
                        found = Some((index, view.clone()));
                        break;
                    }
                }
                if let Some((index, view)) = found {
                    self.active_tab = index;
                    let _ =
                        view.update(cx, |view, cx| view.jump_to_bookmark(&bookmark, window, cx));
                    cx.notify();
                    return;
                }
                // 没有现成标签：已保存主机直接打开 SFTP 并排队跳转。
                if let Some(host_id) = bookmark.host_id.clone() {
                    self.open_sftp_tab(Some(host_id), None, window, cx);
                    if let Some(view) = self.active_sftp_view() {
                        let _ = view
                            .update(cx, |view, cx| view.jump_to_bookmark(&bookmark, window, cx));
                    }
                } else {
                    self.add_toast(
                        ToastKind::Warning,
                        "未找到对应 SFTP 会话",
                        format!(
                            "书签「{}」属于快速连接 {}，请先打开该主机的 SFTP 会话后跳转。",
                            bookmark.name, bookmark.host_label
                        ),
                        cx,
                    );
                }
            }
        }
    }

    // ------------------------------------------------------------ 快捷键与按键处理

    pub fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &ev.keystroke;
        let key = keystroke.key.to_lowercase();
        let modifiers = keystroke.modifiers;
        let cmd = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control || modifiers.platform
        };
        let shift = modifiers.shift;
        let alt = modifiers.alt;

        // 1. 锁定 / 首次设置主密码
        if self.store.is_locked() {
            if key == "enter" && !modifiers.control && !modifiers.platform && !modifiers.alt {
                if self.store.init_error().is_some() {
                    return;
                }
                if !self.store.has_master_password() {
                    if self.vault_info.keychain_available {
                        cx.stop_propagation();
                        self.unlock_with_keychain(window, cx);
                    }
                    return;
                }
                let focused = self.input_is_focused(&self.unlock_password.clone(), window, cx);
                if focused || window.focused(cx).is_none() {
                    cx.stop_propagation();
                    self.submit_unlock(window, cx);
                }
            }
            return;
        }
        if self.store.needs_setup() {
            if key == "enter" && !modifiers.control && !modifiers.platform && !modifiers.alt {
                let pw1_focused = self.input_is_focused(&self.unlock_password.clone(), window, cx);
                let pw2_focused = self.input_is_focused(&self.unlock_confirm.clone(), window, cx);
                if pw1_focused {
                    cx.stop_propagation();
                    let confirm = self.unlock_confirm.clone();
                    self.focus_entity_input(&confirm, window, cx);
                } else if pw2_focused || window.focused(cx).is_none() {
                    cx.stop_propagation();
                    self.submit_initial_setup(window, cx);
                }
            }
            return;
        }

        // 2. 模态对话框
        if self.dialog.is_some() {
            if key == "escape" && !modifiers.control && !modifiers.platform && !modifiers.alt {
                cx.stop_propagation();
                self.close_dialog(cx);
                self.focus_root(window, cx);
                return;
            }
            if key == "enter" && !modifiers.control && !modifiers.platform && !modifiers.alt {
                let dialog_kind = match self.dialog.as_ref() {
                    Some(DialogState::PasswordPrompt(_)) => 1,
                    Some(DialogState::MasterPassword(_)) => 2,
                    _ => 0,
                };
                if dialog_kind == 1 {
                    let focused = match self.dialog.as_ref() {
                        Some(DialogState::PasswordPrompt(d)) => {
                            self.input_is_focused(&d.input.clone(), window, cx)
                        }
                        _ => false,
                    };
                    if focused {
                        cx.stop_propagation();
                        self.submit_password_prompt(window, cx);
                        return;
                    }
                } else if dialog_kind == 2 {
                    let focused = match self.dialog.as_ref() {
                        Some(DialogState::MasterPassword(d)) => {
                            self.input_is_focused(&d.pw1.clone(), window, cx)
                                || self.input_is_focused(&d.pw2.clone(), window, cx)
                        }
                        _ => false,
                    };
                    if focused {
                        cx.stop_propagation();
                        self.submit_master_password(window, cx);
                        return;
                    }
                }
            }
            return;
        }

        // 2b. 命令面板打开时优先处理导航/确认/关闭，普通字符放行给搜索框输入。
        if self.palette_open {
            let clean = !modifiers.control && !modifiers.platform && !modifiers.alt;
            if key == "escape" && clean {
                cx.stop_propagation();
                self.close_command_palette(window, cx);
                return;
            }
            if cmd && !alt && key == "k" {
                cx.stop_propagation();
                self.close_command_palette(window, cx);
                return;
            }
            if key == "enter" && clean {
                cx.stop_propagation();
                self.palette_enter_pending = true;
                cx.notify();
                return;
            }
            if key == "down" && !modifiers.control && !modifiers.alt {
                cx.stop_propagation();
                self.palette_move(1, cx);
                return;
            }
            if key == "up" && !modifiers.control && !modifiers.alt {
                cx.stop_propagation();
                self.palette_move(-1, cx);
                return;
            }
            if cmd && !alt && key == "n" {
                cx.stop_propagation();
                self.palette_move(1, cx);
                return;
            }
            if cmd && !alt && key == "p" {
                cx.stop_propagation();
                self.palette_move(-1, cx);
                return;
            }
            return;
        }

        // 3. 输入回车
        if key == "enter" && !modifiers.control && !modifiers.platform && !modifiers.alt {
            if self.input_is_focused(&self.quick_connect.clone(), window, cx) {
                cx.stop_propagation();
                let raw = self.quick_connect.read(cx).value().to_string();
                self.connect_quick(&raw, window, cx);
                return;
            }
            if let Some(term_idx) = self.focused_demo_terminal_index(window, cx) {
                cx.stop_propagation();
                self.submit_terminal_input(term_idx, window, cx);
                return;
            }
        }

        // 4. 取消浮层 / 内部对话框
        if key == "escape" && !modifiers.control && !modifiers.platform && !modifiers.alt {
            if self.transfer_center_open {
                self.transfer_center_open = false;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.tab_menu_open {
                self.tab_menu_open = false;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.context_menu.is_some() {
                self.context_menu = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if let Some(view) = self.active_sftp_view() {
                let handled = view.update(cx, |view, cx| view.handle_escape(cx));
                if handled {
                    cx.stop_propagation();
                }
            }
            return;
        }

        // 5. 全局快捷键（避开纯 Ctrl+C / Ctrl+V 等终端按键）
        if !cmd || alt {
            return;
        }
        let terminal_focused = self.any_terminal_focused(window, cx);
        match key.as_str() {
            "k" if !alt => {
                cx.stop_propagation();
                self.open_command_palette(window, cx);
            }
            "n" if shift => {
                cx.stop_propagation();
                self.open_host_dialog(None, window, cx);
            }
            "n" if cfg!(target_os = "macos") => {
                cx.stop_propagation();
                self.open_host_dialog(None, window, cx);
            }
            "t" if shift => {
                cx.stop_propagation();
                if let Some(id) = self.current_context_host_id() {
                    self.connect_host(&id, window, cx);
                } else {
                    self.open_host_dialog(None, window, cx);
                }
            }
            "t" if cfg!(target_os = "macos") => {
                cx.stop_propagation();
                if let Some(id) = self.current_context_host_id() {
                    self.connect_host(&id, window, cx);
                } else {
                    self.open_host_dialog(None, window, cx);
                }
            }
            "s" if shift => {
                cx.stop_propagation();
                self.open_sftp_for_current(window, cx);
            }
            "p" if shift => {
                cx.stop_propagation();
                self.focus_quick_connect(window, cx);
            }
            "p" if cfg!(target_os = "macos") || !terminal_focused => {
                cx.stop_propagation();
                self.focus_quick_connect(window, cx);
            }
            "l" if shift => {
                cx.stop_propagation();
                self.request_lock_vault(window, cx);
            }
            "w" if shift => {
                cx.stop_propagation();
                self.close_active_tab(cx);
            }
            _ => {}
        }
    }
}

impl Render for LilacApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 命令面板回车（输入框订阅置标记）：在此（持有 Window）执行选中项。
        if self.palette_enter_pending {
            self.palette_enter_pending = false;
            if self.palette_open {
                self.run_palette_selected(window, cx);
            }
        }
        // 会话恢复的快速 SFTP 占位标签点了「重新连接」：在此（有 Window）弹密码询问。
        if let Some(pending) = self.pending_sftp_reconnect.take() {
            match pending {
                PendingSftpReconnect::Saved(host_id) => {
                    self.open_sftp_tab(Some(host_id), None, window, cx);
                }
                PendingSftpReconnect::Quick(target) => {
                    self.open_sftp_quick_prompt(
                        &target.title,
                        &target.username,
                        &target.address,
                        target.port,
                        window,
                        cx,
                    );
                }
            }
        }
        self.render_root(window, cx)
    }
}
