//! 终端标签页：真实 `lilac-terminal-view::TerminalView` + `lilac-ssh` 会话。
//!
//! - `TerminalBackend::Real`：内嵌 `TerminalView`，共享 `TerminalEngine` 由后台
//!   SSH 读循环喂入字节；输入/尺寸变化通过 `SessionCommand` 通道送回会话任务。
//! - `TerminalBackend::Demo`：可交互的本地演示终端（无需网络即可体验界面）。
//!
//! 后台任务与 UI 线程之间通过 `crate::ssh_backend::UiEvent` 通道通信，不阻塞 UI。

use crate::app::LilacApp;
use crate::models::{ForwardRuleUi, format_timestamp};
use crate::runtime::now_ms;
use crate::ssh_backend::PreparedConnection;
use crate::theme::terminal_palette;
use crate::widgets::{dot, icon, pill};
use gpui_kit::assets::IconName;
use gpui_kit::component::Theme;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Sizable, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lilac_term::{Osc52Policy, TerminalConfig, TerminalEngine};
use lilac_terminal_view::{
    Rgb, SharedEngine, TerminalCallbacks, TerminalView, TerminalViewOptions, shared_engine,
};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

/// 会话连接状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalStatus {
    Disconnected,
    Connecting,
    Authenticating,
    Connected,
    Closed,
    Failed(String),
}

impl TerminalStatus {
    pub fn label(&self) -> String {
        match self {
            TerminalStatus::Disconnected => "未连接".into(),
            TerminalStatus::Connecting => "正在连接…".into(),
            TerminalStatus::Authenticating => "正在认证…".into(),
            TerminalStatus::Connected => "已连接".into(),
            TerminalStatus::Closed => "连接已断开".into(),
            TerminalStatus::Failed(_) => "连接失败".into(),
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self, TerminalStatus::Connected)
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            TerminalStatus::Connected | TerminalStatus::Connecting | TerminalStatus::Authenticating
        )
    }
}

/// 发往终端后台会话的命令。
#[derive(Clone, Debug)]
pub enum SessionCommand {
    Write(Vec<u8>),
    Resize(u16, u16),
    Close,
    /// 最新一组启用的端口转发规则（规则增删改/启停时由 App 下发，会话内对账启停）。
    SetForwards(Vec<ForwardRuleUi>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineStyle {
    Default,
    Muted,
    Prompt,
    Success,
    Warning,
    Danger,
    Accent,
    Bold,
}

#[derive(Clone, Debug)]
pub struct TermLine {
    pub text: String,
    pub style: LineStyle,
}

impl TermLine {
    pub fn new(text: impl Into<String>, style: LineStyle) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

/// 终端页签使用的后端。
pub enum TerminalBackend {
    Real {
        view: Entity<TerminalView>,
    },
    Demo {
        input: Entity<InputState>,
        lines: Vec<TermLine>,
    },
}

/// 终端页签状态。
pub struct TerminalTab {
    pub id: String,
    pub host_id: Option<String>,
    pub title: String,
    pub host_label: String,
    pub address: String,
    pub port: u16,
    pub username: String,
    pub encoding: String,
    pub status: TerminalStatus,
    pub latency_ms: Option<u32>,
    pub cols: u16,
    pub rows: u16,
    pub backend: TerminalBackend,
    pub command_tx: Option<UnboundedSender<SessionCommand>>,
    /// 是否为演示终端（非真实 SSH 会话）。
    pub mock: bool,
    pub has_saved_password: bool,
    /// 临时/快速连接（未保存主机）的已解析连接参数，仅供本标签在内存中复用：
    /// 从终端打开 SFTP 时免去再次输入密码（不落盘，关闭标签即释放）。
    pub quick_prepared: Option<Arc<PreparedConnection>>,
}

/// 根据明暗主题与字体偏好生成 `TerminalViewOptions`。
pub fn terminal_view_options(dark: bool, font_family: &str, font_size: f32) -> TerminalViewOptions {
    let (fg, bg, cursor, selection) = if dark {
        (0xE9E3F7, 0x17131F, 0x9B7DFF, 0x4A3A7A)
    } else {
        (0x2A2440, 0xFCFAFF, 0x6D4AFF, 0xE2D9FF)
    };
    TerminalViewOptions {
        font_family: font_family.to_string(),
        font_size: font_size.clamp(9.0, 32.0),
        foreground: Rgb::from_hex(fg),
        background: Rgb::from_hex(bg),
        cursor: Rgb::from_hex(cursor),
        selection: Rgb::from_hex(selection),
        ..Default::default()
    }
}

impl TerminalTab {
    /// 创建真实 SSH 终端标签页（初始为「正在连接」状态）。
    #[allow(clippy::too_many_arguments)]
    pub fn new_connecting(
        id: String,
        host_id: Option<String>,
        title: String,
        host_label: String,
        address: String,
        port: u16,
        username: String,
        encoding: String,
        has_saved_password: bool,
        theme: &Theme,
        font_family: &str,
        font_size: f32,
        command_tx: UnboundedSender<SessionCommand>,
        cx: &mut Context<LilacApp>,
    ) -> Self {
        let engine: SharedEngine = shared_engine(TerminalEngine::new(TerminalConfig {
            cols: 80,
            rows: 24,
            scrollback: 10_000,
            osc52: Osc52Policy::OnlyCopy,
        }));
        let tx_send = command_tx.clone();
        let tx_resize = command_tx.clone();
        let callbacks = TerminalCallbacks::new()
            .on_send(move |bytes| {
                let _ = tx_send.send(SessionCommand::Write(bytes.to_vec()));
            })
            .on_resize(move |cols, rows| {
                let cols = cols.clamp(2, u16::MAX as usize) as u16;
                let rows = rows.clamp(1, u16::MAX as usize) as u16;
                let _ = tx_resize.send(SessionCommand::Resize(cols, rows));
            });
        let effective_family = if font_family.trim().is_empty() {
            theme.mono_font_family.to_string()
        } else {
            font_family.to_string()
        };
        let options = terminal_view_options(theme.is_dark(), &effective_family, font_size);
        let view = cx.new(|cx| TerminalView::with_callbacks(engine, options, callbacks, cx));
        Self {
            id,
            host_id,
            title,
            host_label,
            address,
            port,
            username,
            encoding,
            status: TerminalStatus::Connecting,
            latency_ms: None,
            cols: 80,
            rows: 24,
            backend: TerminalBackend::Real { view },
            command_tx: Some(command_tx),
            mock: false,
            has_saved_password,
            quick_prepared: None,
        }
    }

    /// 创建可交互的演示终端（离线体验 / 模板示例）。
    #[allow(clippy::too_many_arguments)]
    pub fn new_demo(
        id: String,
        host_id: Option<String>,
        title: String,
        host_label: String,
        address: String,
        port: u16,
        username: String,
        encoding: String,
        has_saved_password: bool,
        window: &mut Window,
        cx: &mut Context<LilacApp>,
    ) -> Self {
        let placeholder_user = if username.is_empty() {
            "user".to_string()
        } else {
            username.clone()
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入命令后回车（演示终端，输入 help 查看可用命令）")
                .submit_on_enter(true)
        });
        let mut tab = Self {
            id,
            host_id,
            title,
            host_label,
            address,
            port,
            username,
            encoding,
            status: TerminalStatus::Connected,
            latency_ms: Some(12),
            cols: 120,
            rows: 32,
            backend: TerminalBackend::Demo {
                input,
                lines: Vec::new(),
            },
            command_tx: None,
            mock: true,
            has_saved_password,
            quick_prepared: None,
        };
        tab.greet(&placeholder_user);
        tab
    }

    pub fn demo_input(&self) -> Option<Entity<InputState>> {
        match &self.backend {
            TerminalBackend::Demo { input, .. } => Some(input.clone()),
            TerminalBackend::Real { .. } => None,
        }
    }

    pub fn real_view(&self) -> Option<Entity<TerminalView>> {
        match &self.backend {
            TerminalBackend::Real { view } => Some(view.clone()),
            TerminalBackend::Demo { .. } => None,
        }
    }

    pub fn prompt(&self) -> String {
        let user = if self.username.is_empty() {
            "user"
        } else {
            &self.username
        };
        let host = self
            .host_label
            .split_whitespace()
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.address);
        format!("{user}@{host}:~$")
    }

    pub fn home_dir(&self) -> String {
        let user = if self.username.is_empty() {
            "user"
        } else {
            &self.username
        };
        format!("/home/{user}")
    }

    fn greet(&mut self, user: &str) {
        if let TerminalBackend::Demo { lines, .. } = &mut self.backend {
            lines.clear();
            lines.push(TermLine::new(
                "Lilac 演示终端 · 无需连接远端即可预览终端界面",
                LineStyle::Accent,
            ));
            lines.push(TermLine::new(
                format!(
                    "模拟会话 {}@{}:{} · 编码 {} · 尺寸 {}×{}",
                    if self.username.is_empty() {
                        user
                    } else {
                        &self.username
                    },
                    self.address,
                    self.port,
                    self.encoding,
                    self.cols,
                    self.rows
                ),
                LineStyle::Muted,
            ));
            lines.push(TermLine::new(
                "提示：输入 help 查看演示命令；真实主机会话使用 lilac-ssh + lilac-term + lilac-terminal-view。",
                LineStyle::Muted,
            ));
            lines.push(TermLine::new("", LineStyle::Default));
        }
    }

    /// 处理演示命令（仅 Demo 后端有效）。
    pub fn handle_command(&mut self, raw: &str) {
        if self.status == TerminalStatus::Closed {
            if let TerminalBackend::Demo { lines, .. } = &mut self.backend {
                lines.push(TermLine::new(
                    "会话已关闭，点击右上角「重连」重新建立连接。",
                    LineStyle::Warning,
                ));
            }
            return;
        }
        let cmd = raw.trim().to_string();
        let prompt = self.prompt();
        let home = self.home_dir();
        let username = if self.username.is_empty() {
            "user".to_string()
        } else {
            self.username.clone()
        };
        let host_label = self.host_label.clone();
        let closed = self.status == TerminalStatus::Closed;
        let TerminalBackend::Demo { lines, .. } = &mut self.backend else {
            return;
        };
        if closed {
            return;
        }
        if cmd.is_empty() {
            lines.push(TermLine::new(format!("{prompt} "), LineStyle::Prompt));
            return;
        }
        lines.push(TermLine::new(format!("{prompt} {cmd}"), LineStyle::Prompt));

        let parts: Vec<&str> = cmd.split_whitespace().collect();
        let name = parts.first().copied().unwrap_or("");
        let mut close_session = false;
        match name {
            "clear" => lines.clear(),
            "help" => lines.push(TermLine::new(
                "演示终端可用命令：help · ls · pwd · whoami · hostname · date · uname · echo · cat README.md · clear · exit",
                LineStyle::Default,
            )),
            "ls" => lines.push(TermLine::new(
                "backups  deploy.sh  logs  projects  README.md  .ssh",
                LineStyle::Default,
            )),
            "pwd" => lines.push(TermLine::new(home, LineStyle::Default)),
            "whoami" => lines.push(TermLine::new(username, LineStyle::Default)),
            "hostname" => lines.push(TermLine::new(host_label, LineStyle::Default)),
            "date" => lines.push(TermLine::new(
                format_timestamp(now_ms()),
                LineStyle::Default,
            )),
            "uname" => lines.push(TermLine::new(
                "Linux lilac-demo 6.8.0-generic x86_64 GNU/Linux",
                LineStyle::Default,
            )),
            "echo" => {
                let text = cmd.strip_prefix("echo").unwrap_or("").trim_start();
                lines.push(TermLine::new(text.to_string(), LineStyle::Default));
            }
            "cat" if parts.get(1) == Some(&"README.md") => {
                lines.push(TermLine::new("# Lilac 演示会话", LineStyle::Accent));
                lines.push(TermLine::new(
                    "这是一段模拟输出。真实 SSH 会话接入后，你在这里运行 opencode、vim、htop、tmux 等终端程序，支持真彩色、OSC 52 复制与 Kitty 键盘协议。",
                    LineStyle::Default,
                ));
            }
            "exit" | "logout" => {
                lines.push(TermLine::new(
                    "与主机的连接已关闭。",
                    LineStyle::Warning,
                ));
                close_session = true;
            }
            other => lines.push(TermLine::new(
                format!("bash: {other}: 未找到命令（演示终端，输入 help 查看可用命令）"),
                LineStyle::Danger,
            )),
        }
        if !matches!(name, "clear") {
            lines.push(TermLine::new("", LineStyle::Default));
        }
        let max_lines = 600;
        if lines.len() > max_lines {
            let drain = lines.len() - max_lines;
            lines.drain(0..drain);
        }
        if close_session {
            self.status = TerminalStatus::Closed;
            self.latency_ms = None;
        }
    }

    /// 重新开始演示会话（仅 Demo 后端）。
    pub fn reconnect_demo(&mut self) {
        let user = if self.username.is_empty() {
            "user".to_string()
        } else {
            self.username.clone()
        };
        self.status = TerminalStatus::Connected;
        self.latency_ms = Some(12);
        self.greet(&user);
    }

    /// 断开当前会话。
    pub fn disconnect(&mut self) {
        match &mut self.backend {
            TerminalBackend::Demo { lines, .. } => {
                lines.push(TermLine::new("会话已断开。", LineStyle::Warning));
            }
            TerminalBackend::Real { .. } => {
                if let Some(tx) = &self.command_tx {
                    let _ = tx.send(SessionCommand::Close);
                }
            }
        }
        self.status = TerminalStatus::Closed;
        self.latency_ms = None;
    }

    /// 从共享引擎同步当前网格尺寸到状态栏字段。
    pub fn refresh_grid_size(&mut self, cx: &App) {
        if let TerminalBackend::Real { view } = &self.backend {
            let engine = view.read(cx).engine();
            let guard = engine.lock().unwrap_or_else(|p| p.into_inner());
            self.cols = guard.cols().clamp(2, u16::MAX as usize) as u16;
            self.rows = guard.rows().clamp(1, u16::MAX as usize) as u16;
        }
    }
}

fn style_color(style: LineStyle, p: &crate::theme::TerminalPalette) -> Hsla {
    match style {
        LineStyle::Default => p.foreground,
        LineStyle::Muted => p.muted,
        LineStyle::Prompt => p.prompt,
        LineStyle::Success => p.green,
        LineStyle::Warning => p.yellow,
        LineStyle::Danger => p.red,
        LineStyle::Accent => p.prompt,
        LineStyle::Bold => p.foreground,
    }
}

fn status_color(status: &TerminalStatus, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        TerminalStatus::Connected => theme.success,
        TerminalStatus::Connecting | TerminalStatus::Authenticating => theme.warning,
        TerminalStatus::Failed(_) => theme.danger,
        _ => theme.muted_foreground,
    }
}

impl LilacApp {
    /// 渲染当前终端标签页。
    pub fn render_terminal_tab(
        &mut self,
        tab_index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(tab) = self.terminals.get(tab_index) else {
            return div().into_any_element();
        };
        let theme = cx.theme().clone();
        let dark = theme.is_dark();
        let palette = terminal_palette(dark);
        let mono_family = theme.mono_font_family.clone();

        let title = tab.title.clone();
        let host_label = tab.host_label.clone();
        let host_line = format!("{}@{}:{}", tab.username, tab.address, tab.port);
        let status = tab.status.clone();
        let latency = tab.latency_ms;
        let encoding = tab.encoding.clone();
        let cols = tab.cols;
        let rows = tab.rows;
        let connected = status.is_connected();
        let status_active = status.is_active();
        let is_mock = tab.mock;
        let host_id = tab.host_id.clone();
        let prompt = tab.prompt();
        let demo_input = tab.demo_input();
        let demo_lines: Vec<TermLine> = match &tab.backend {
            TerminalBackend::Demo { lines, .. } => lines.clone(),
            TerminalBackend::Real { .. } => Vec::new(),
        };
        let real_view = tab.real_view();

        let scolor = status_color(&status, cx);
        let status_label = status.label();
        let success_bg = theme.success.opacity(0.14);
        let warning_bg = theme.warning.opacity(0.16);
        let danger_bg = theme.danger.opacity(0.14);
        let muted_bg = theme.muted;
        let (pill_bg, pill_fg) = match &status {
            TerminalStatus::Connected => (success_bg, theme.success),
            TerminalStatus::Connecting | TerminalStatus::Authenticating => {
                (warning_bg, theme.warning)
            }
            TerminalStatus::Failed(_) => (danger_bg, theme.danger),
            _ => (muted_bg, theme.muted_foreground),
        };

        // 顶部会话信息栏
        let header = div()
            .h(px(46.))
            .flex_shrink_0()
            .h_flex()
            .items_center()
            .gap_3()
            .px(px(16.))
            .bg(theme.popover)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(8.))
                    .bg(theme.accent)
                    .child(icon(IconName::Terminal, 15., theme.accent_foreground)),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(1.))
                    .min_w_0()
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .when(is_mock, |s| {
                                s.child(pill("演示会话", theme.accent, theme.accent_foreground))
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.muted_foreground)
                            .child(format!("{host_line} · {host_label}")),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(9.))
                    .h(px(24.))
                    .rounded(px(999.))
                    .bg(pill_bg)
                    .child(dot(scolor, 7.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pill_fg)
                            .child(status_label),
                    ),
            )
            .child(div().flex_1())
            .when_some(latency, |s, ms| {
                s.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap(px(5.))
                        .px(px(8.))
                        .h(px(24.))
                        .rounded(px(7.))
                        .bg(theme.muted)
                        .text_size(px(11.))
                        .text_color(theme.muted_foreground)
                        .child(icon(IconName::Activity, 12., theme.muted_foreground))
                        .child(format!("{ms} ms")),
                )
            })
            .child(
                Button::new("term-open-sftp")
                    .small()
                    .outline()
                    .icon(IconName::FolderOpen)
                    .label("打开 SFTP")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let host_id = host_id.clone();
                        if let Some(id) = host_id {
                            this.open_sftp_tab(Some(id), None, window, cx);
                        } else {
                            this.open_sftp_for_current(window, cx);
                        }
                    })),
            )
            .when(status_active, |s| {
                s.child(
                    Button::new("term-disconnect")
                        .small()
                        .ghost()
                        .icon(IconName::Unplug)
                        .label("断开")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.disconnect_terminal(tab_index, cx);
                        })),
                )
            })
            .when(!status_active, |s| {
                s.child(
                    Button::new("term-reconnect")
                        .small()
                        .primary()
                        .icon(IconName::RotateCw)
                        .label("重连")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reconnect_terminal(tab_index, window, cx);
                        })),
                )
            });

        // 终端主体
        let body: AnyElement = match real_view {
            Some(view) => {
                if let TerminalStatus::Failed(message) = &status {
                    let message = message.clone();
                    div()
                        .v_flex()
                        .flex_1()
                        .min_h_0()
                        .items_center()
                        .justify_center()
                        .gap_4()
                        .bg(palette.background)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(46.))
                                .rounded(px(13.))
                                .bg(theme.danger.opacity(0.12))
                                .child(icon(IconName::CircleAlert, 22., theme.danger)),
                        )
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("连接失败"),
                        )
                        .child(
                            div()
                                .max_w(px(540.))
                                .text_center()
                                .text_size(px(12.5))
                                .text_color(theme.muted_foreground)
                                .child(message),
                        )
                        .child(
                            div()
                                .h_flex()
                                .gap_2()
                                .child(
                                    Button::new("term-fail-retry")
                                        .primary()
                                        .small()
                                        .icon(IconName::RotateCw)
                                        .label("重试连接")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.reconnect_terminal(tab_index, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("term-fail-edit")
                                        .outline()
                                        .small()
                                        .icon(IconName::Pencil)
                                        .label("编辑主机")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let host = this
                                                .terminals
                                                .get(tab_index)
                                                .and_then(|t| t.host_id.as_ref())
                                                .and_then(|id| {
                                                    this.hosts.iter().find(|h| &h.id == id).cloned()
                                                });
                                            this.open_host_dialog(host.as_ref(), window, cx);
                                        })),
                                ),
                        )
                        .into_any_element()
                } else {
                    let connecting_overlay = if !connected {
                        Some(
                            div()
                                .absolute()
                                .bottom(px(14.))
                                .left(px(14.))
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(999.))
                                .bg(theme.popover)
                                .border_1()
                                .border_color(theme.border)
                                .child(dot(scolor, 7.))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.muted_foreground)
                                        .child(status.label()),
                                )
                                .into_any_element(),
                        )
                    } else {
                        None
                    };
                    div()
                        .v_flex()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .bg(palette.background)
                        .child(view)
                        .children(connecting_overlay)
                        .into_any_element()
                }
            }
            None => {
                // Demo 后端
                let lines_view = div()
                    .id(("term-lines", tab_index))
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(18.))
                    .pt(px(14.))
                    .pb(px(6.))
                    .gap(px(2.))
                    .font_family(mono_family.clone())
                    .text_size(px(13.))
                    .children(demo_lines.into_iter().map(|line| {
                        let color = style_color(line.style, &palette);
                        div()
                            .min_h(px(19.))
                            .text_color(color)
                            .whitespace_normal()
                            .when(
                                matches!(line.style, LineStyle::Bold | LineStyle::Accent),
                                |s| s.font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(line.text)
                    }));

                let prompt_row = div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px(px(18.))
                    .pb(px(14.))
                    .pt(px(4.))
                    .font_family(mono_family)
                    .text_size(px(13.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.green)
                            .child(prompt),
                    )
                    .child(
                        div().flex_1().min_w_0().h(px(24.)).child(
                            Input::new(&demo_input.expect("demo input"))
                                .appearance(false)
                                .bordered(false)
                                .cleanable(false)
                                .text_size(px(13.)),
                        ),
                    )
                    .when(!connected, |s| {
                        s.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .text_color(palette.muted)
                                .child("会话未连接"),
                        )
                    });

                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .bg(palette.background)
                    .text_color(palette.foreground)
                    .child(lines_view)
                    .child(prompt_row)
                    .into_any_element()
            }
        };

        // 底部提示条
        let footer = div()
            .h_flex()
            .items_center()
            .justify_between()
            .px(px(18.))
            .h(px(26.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .text_size(px(11.))
            .text_color(palette.muted)
            .child(format!("{}×{} · {} · xterm-256color", cols, rows, encoding))
            .child(if is_mock {
                "Lilac 演示终端 · 输入 help 查看命令"
            } else {
                "Lilac Terminal · 真彩色 · OSC 52 仅复制 · Kitty 键盘协议"
            });

        div()
            .v_flex()
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(palette.background)
            .child(header)
            .child(body)
            .child(footer)
            .into_any_element()
    }
}
