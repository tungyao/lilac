//! 小型对话框：主机密钥确认、SSH 密码询问、主密码设置/关闭、确认操作、导入预览。
//! 以及内置的 PuTTY / WinSCP / OpenSSH / known_hosts 解析回退实现（`lilac-import`
//! 就绪后可由其替换，解析结果结构保持一致）。

use crate::app::{LilacApp, SidebarTab, new_input};
use crate::dialogs::{DialogState, modal_frame};
use crate::models::*;
use crate::sftp_view::SftpSessionInfo;
use crate::ssh_backend::{PrepError, prepare_connection};
use crate::strings::unlock as U;
use crate::widgets::{field_box, hint_text, icon, input_shell, pill, segment_pill};
use base64::Engine as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use sha2::{Digest, Sha256};
use std::path::Path;
use zeroize::Zeroizing;

// ------------------------------------------------------------------ 主机密钥确认

pub struct HostKeyDialog {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint: String,
    /// 仅当主机密钥发生变化（与已保存记录不一致）时为 `Some(已保存指纹)`。
    pub expected: Option<String>,
    /// 供 `lilac-ssh::Prompts::confirm_host_key` 适配器回传用户选择。
    pub respond: Option<tokio::sync::oneshot::Sender<bool>>,
}

// ------------------------------------------------------------------ 密码询问

/// 密码询问框的用途。
pub enum PasswordPurpose {
    /// 连接已保存主机前补全密码；提交后保存（可选）并继续连接。
    HostConnect { host_id: String },
    /// 已保存凭据的私钥口令缺失；提交后保存（可选）并继续连接。
    ConnectPassphrase {
        host_id: String,
        credential_id: String,
        password: Option<String>,
    },
    /// 打开 SFTP 时补全主机密码；提交后保存（可选）并重新打开 SFTP 标签。
    OpenSftp { host_id: String },
    /// 打开 SFTP 时补全私钥口令；提交后保存（可选）并重新打开 SFTP 标签。
    OpenSftpPassphrase {
        host_id: String,
        credential_id: String,
    },
    /// 快速连接未保存主机时询问密码；提交后直接建立会话（不保存到保险库）。
    QuickConnect {
        title: String,
        username: String,
        host: String,
        port: u16,
    },
    /// 会话恢复的快速 SFTP 标签点「重新连接」时询问密码；提交后建立 SFTP 会话
    /// 并打开新标签（不保存到保险库）。
    OpenSftpQuick {
        title: String,
        username: String,
        address: String,
        port: u16,
    },
    /// 来自 `lilac-ssh::Prompts` 的异步询问（密码 / 私钥口令 / keyboard-interactive）。
    Prompt {
        respond: Option<tokio::sync::oneshot::Sender<Option<String>>>,
    },
}

pub struct PasswordPromptDialog {
    pub title: String,
    pub subtitle: String,
    pub context_label: String,
    pub target: String,
    pub field_label: String,
    pub input: Entity<InputState>,
    pub remember: bool,
    pub show_remember: bool,
    pub error: Option<String>,
    pub purpose: PasswordPurpose,
}

// ------------------------------------------------------------------ 主密码

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MasterMode {
    Enable,
    /// 用户主动锁定但尚未设置主密码：先设置主密码，成功后立即锁定。
    EnableAndLock,
    Disable,
}

impl MasterMode {
    pub(crate) fn enables(self) -> bool {
        matches!(self, MasterMode::Enable | MasterMode::EnableAndLock)
    }
}

pub struct MasterPasswordForm {
    pub mode: MasterMode,
    pub pw1: Entity<InputState>,
    pub pw2: Entity<InputState>,
    pub error: Option<String>,
}

// ------------------------------------------------------------------ 确认对话框

#[derive(Clone, Debug)]
pub enum ConfirmAction {
    DeleteHost(String),
    DeleteCredential(String),
    DeleteForward(String),
    RemoveKnownHost {
        host: String,
        port: u16,
        key_type: String,
    },
    ClearRecents,
}

pub struct ConfirmDialog {
    pub title: String,
    pub message: String,
    pub detail: Option<String>,
    pub confirm_label: String,
    pub danger: bool,
    pub action: ConfirmAction,
}

// ------------------------------------------------------------------ 导入

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImportSourceUi {
    Putty,
    WinScp,
    OpenSsh,
    KnownHosts,
}

impl ImportSourceUi {
    pub fn label(self) -> &'static str {
        match self {
            ImportSourceUi::Putty => "PuTTY",
            ImportSourceUi::WinScp => "WinSCP",
            ImportSourceUi::OpenSsh => "OpenSSH config",
            ImportSourceUi::KnownHosts => "known_hosts",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            ImportSourceUi::Putty => {
                "填写 ~/.putty/sessions 目录、单个会话文件，或 PuTTY 导出的 .reg 文件。不会读取或恢复 PuTTY 保存的密码。"
            }
            ImportSourceUi::WinScp => {
                "填写 WinSCP.ini 文件路径（Windows 通常为 %APPDATA%\\WinSCP.ini）。不会读取或导入保存的密码。"
            }
            ImportSourceUi::OpenSsh => {
                "填写 OpenSSH 配置文件路径（通常为 ~/.ssh/config）。支持 Host / HostName / User / Port / IdentityFile。"
            }
            ImportSourceUi::KnownHosts => {
                "填写 known_hosts 文件路径（通常为 ~/.ssh/known_hosts）；导入后这些主机的指纹将被信任。哈希主机名会跳过并提示。"
            }
        }
    }

    pub fn default_path(self) -> String {
        let home = dirs::home_dir().unwrap_or_default();
        match self {
            ImportSourceUi::Putty => home
                .join(".putty")
                .join("sessions")
                .to_string_lossy()
                .to_string(),
            ImportSourceUi::WinScp => dirs::config_dir()
                .map(|d| d.join("WinSCP.ini"))
                .unwrap_or_else(|| home.join("WinSCP.ini"))
                .to_string_lossy()
                .to_string(),
            ImportSourceUi::OpenSsh => home
                .join(".ssh")
                .join("config")
                .to_string_lossy()
                .to_string(),
            ImportSourceUi::KnownHosts => home
                .join(".ssh")
                .join("known_hosts")
                .to_string_lossy()
                .to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImportedHostRow {
    pub name: String,
    pub address: String,
    pub port: u16,
    pub username: String,
    pub group: String,
    pub protocol: String,
    pub key_path: Option<String>,
    pub proxy_kind: Option<ProxyKindUi>,
    pub proxy_host: Option<String>,
    pub proxy_port: Option<u16>,
    pub proxy_username: Option<String>,
    pub warnings: Vec<String>,
    pub host_key: Option<KnownHostUi>,
    pub selected: bool,
}

pub struct ImportDialog {
    pub source: ImportSourceUi,
    pub path: Entity<InputState>,
    pub rows: Vec<ImportedHostRow>,
    pub known_hosts: Vec<KnownHostUi>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub parsed: bool,
}

impl ImportDialog {
    pub fn new(window: &mut Window, cx: &mut Context<LilacApp>, source: ImportSourceUi) -> Self {
        let default_path = source.default_path();
        Self {
            source,
            path: new_input(window, cx, "文件或目录路径", &default_path),
            rows: Vec::new(),
            known_hosts: Vec::new(),
            warnings: Vec::new(),
            error: None,
            parsed: false,
        }
    }

    pub fn selected_count(&self) -> usize {
        if self.source == ImportSourceUi::KnownHosts {
            self.known_hosts.len()
        } else {
            self.rows.iter().filter(|r| r.selected).count()
        }
    }
}

// ------------------------------------------------------------------ 渲染：主机密钥

impl LilacApp {
    pub fn render_host_key_dialog(
        &mut self,
        d: &mut HostKeyDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let mismatch = d.expected.is_some();
        let accent = if mismatch {
            theme.danger
        } else {
            theme.warning
        };
        let host = d.host.clone();
        let port = d.port;
        let key_type = d.key_type.clone();
        let fingerprint = d.fingerprint.clone();
        let expected = d.expected.clone();
        let title = if mismatch {
            "警告：主机密钥已更改！"
        } else {
            "确认主机密钥"
        };
        let subtitle = if mismatch {
            "服务器提供的密钥与本地保存的记录不一致，可能存在中间人攻击。"
        } else {
            "首次连接此主机。请核对 SHA256 指纹后再决定是否信任。"
        };

        let detail_row = |label: &'static str, value: String, mono: bool, color: Hsla| {
            div()
                .h_flex()
                .items_start()
                .gap_3()
                .py(px(6.))
                .child(
                    div()
                        .w(px(96.))
                        .flex_shrink_0()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(color)
                        .when(mono, |s| s.font_family(theme.mono_font_family.clone()))
                        .child(value),
                )
        };

        let body = div()
            .v_flex()
            .gap_3()
            .px(px(22.))
            .py(px(18.))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_3()
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(accent.opacity(0.1))
                    .border_1()
                    .border_color(accent.opacity(0.3))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .rounded(px(9.))
                            .bg(accent.opacity(0.18))
                            .child(icon(
                                if mismatch {
                                    IconName::ShieldAlert
                                } else {
                                    IconName::ShieldQuestionMark
                                },
                                18.,
                                accent,
                            )),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(accent)
                                    .child(if mismatch {
                                        "已保存的密钥与当前服务器不匹配"
                                    } else {
                                        "未知主机密钥（首次连接）"
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted_foreground)
                                    .child(if mismatch {
                                        "除非你确认服务器重装或更换了密钥，否则请拒绝连接。"
                                    } else {
                                        "接受后会把该指纹写入 Lilac 自己的 known_hosts 记录。"
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .v_flex()
                    .px(px(4.))
                    .child(detail_row("主机", format!("{host}:{port}"), false, theme.foreground))
                    .child(detail_row("密钥类型", key_type, true, theme.foreground))
                    .child(detail_row("SHA256 指纹", fingerprint, true, theme.foreground))
                    .when_some(expected, |s, exp| {
                        s.child(detail_row("已保存指纹", exp, true, theme.danger))
                    }),
            )
            .child(hint_text(
                "提示：连接日志不会记录任何密码；接受后会将此主机密钥保存到 Lilac 自己的 known_hosts 记录。",
                cx,
            ))
            .into_any_element();

        let footer = div()
            .h_flex()
            .items_center()
            .justify_end()
            .gap_2()
            .w_full()
            .child(
                Button::new("hostkey-reject")
                    .small()
                    .outline()
                    .label("拒绝")
                    .on_click(cx.listener(|this, _, _, cx| this.resolve_host_key(false, cx))),
            )
            .child(
                Button::new("hostkey-accept")
                    .small()
                    .primary()
                    .label(if mismatch {
                        "仍然接受（不推荐）"
                    } else {
                        "接受并保存"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.resolve_host_key(true, cx))),
            )
            .into_any_element();

        modal_frame(
            cx,
            520.,
            title.to_string(),
            Some(subtitle.to_string()),
            cx.listener(|this, _, _, cx| this.resolve_host_key(false, cx)),
            body,
            footer,
        )
    }

    pub fn resolve_host_key(&mut self, accept: bool, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        if let DialogState::HostKey(mut d) = dialog {
            if let Some(tx) = d.respond.take() {
                let _ = tx.send(accept);
            }
            self.add_toast(
                if accept {
                    crate::toast::ToastKind::Success
                } else {
                    crate::toast::ToastKind::Info
                },
                if accept {
                    "已接受主机密钥"
                } else {
                    "已拒绝主机密钥"
                },
                format!("{}:{}", d.host, d.port),
                cx,
            );
        }
        cx.notify();
    }

    // ------------------------------------------------------------------ 渲染：密码询问

    pub fn render_password_prompt(
        &mut self,
        d: &mut PasswordPromptDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let target = d.target.clone();
        let context_label = d.context_label.clone();
        let subtitle = d.subtitle.clone();
        let title = d.title.clone();
        let field_label = d.field_label.clone();
        let remember = d.remember;
        let show_remember = d.show_remember;

        let body = div()
            .v_flex()
            .gap_4()
            .px(px(22.))
            .py(px(18.))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(38.))
                            .flex_shrink_0()
                            .rounded(px(11.))
                            .bg(theme.accent)
                            .child(icon(IconName::KeyRound, 18., theme.accent_foreground)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap(px(2.))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(context_label),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted_foreground)
                                    .font_family(theme.mono_font_family.clone())
                                    .child(target),
                            ),
                    ),
            )
            .when(!subtitle.trim().is_empty(), |s| {
                s.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(subtitle),
                )
            })
            .child(field_box(
                field_label,
                true,
                cx,
                div()
                    .w_full()
                    .h(px(34.))
                    .child(Input::new(&d.input).mask_toggle().cleanable(false)),
            ))
            .when(show_remember, |s| {
                s.child(
                    div()
                        .id("pw-remember")
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(DialogState::PasswordPrompt(d)) = &mut this.dialog {
                                d.remember = !d.remember;
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(16.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(if remember { theme.primary } else { theme.input })
                                .bg(if remember {
                                    theme.primary
                                } else {
                                    theme.popover
                                })
                                .when(remember, |s| {
                                    s.child(icon(IconName::Check, 11., theme.primary_foreground))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(theme.foreground)
                                .child("加密保存到保险库，下次自动使用"),
                        ),
                )
            })
            .when_some(d.error.clone(), |s, err| {
                s.child(div().text_size(px(12.)).text_color(theme.danger).child(err))
            })
            .into_any_element();

        let footer = div()
            .h_flex()
            .items_center()
            .justify_end()
            .gap_2()
            .w_full()
            .child(
                Button::new("pw-cancel")
                    .small()
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_password_prompt(window, cx);
                    })),
            )
            .child(
                Button::new("pw-connect")
                    .small()
                    .primary()
                    .icon(IconName::LogIn)
                    .label("继续")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.submit_password_prompt(window, cx);
                    })),
            )
            .into_any_element();

        modal_frame(
            cx,
            470.,
            title,
            Some("内容不会显示在终端回显中，也不会写入日志。".into()),
            cx.listener(|this, _, window, cx| {
                this.cancel_password_prompt(window, cx);
            }),
            body,
            footer,
        )
    }

    /// 取消密码询问框（向等待中的异步提示回传 `None`）。
    pub fn cancel_password_prompt(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        match dialog {
            DialogState::PasswordPrompt(mut d) => {
                if let PasswordPurpose::Prompt { respond } = &mut d.purpose
                    && let Some(tx) = respond.take()
                {
                    let _ = tx.send(None);
                }
            }
            other => self.dialog = Some(other),
        }
        cx.notify();
    }

    pub fn submit_password_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::PasswordPrompt(d)) = self.dialog.as_ref() else {
            return;
        };
        let password = d.input.read(cx).value().to_string();
        if password.is_empty() {
            if let Some(DialogState::PasswordPrompt(d)) = self.dialog.as_mut() {
                d.error = Some("请输入内容。".into());
            }
            cx.notify();
            return;
        }
        let Some(DialogState::PasswordPrompt(mut d)) = self.dialog.take() else {
            return;
        };
        d.error = None;
        let purpose = std::mem::replace(&mut d.purpose, PasswordPurpose::Prompt { respond: None });
        match purpose {
            PasswordPurpose::HostConnect { host_id } => {
                if d.remember {
                    if let Err(err) = self
                        .store
                        .set_secret("host", &host_id, "password", &password)
                    {
                        d.error = Some(format!("保存密码失败：{err}"));
                        self.dialog = Some(DialogState::PasswordPrompt(d));
                        cx.notify();
                        return;
                    }
                    let name = self
                        .hosts
                        .iter()
                        .find(|h| h.id == host_id)
                        .map(|h| h.display_name())
                        .unwrap_or_default();
                    self.reload_data(cx);
                    self.add_toast(
                        crate::toast::ToastKind::Success,
                        "密码已保存到保险库",
                        format!("{name} 的密码已加密保存"),
                        cx,
                    );
                }
                let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
                    self.add_toast(
                        crate::toast::ToastKind::Error,
                        "无法连接",
                        "主机已不存在。",
                        cx,
                    );
                    cx.notify();
                    return;
                };
                self.connect_host_now(&host, Some(password), window, cx);
            }
            PasswordPurpose::ConnectPassphrase {
                host_id,
                credential_id,
                password: original_password,
            } => {
                if d.remember {
                    if let Err(err) =
                        self.store
                            .set_secret("credential", &credential_id, "passphrase", &password)
                    {
                        d.error = Some(format!("保存口令失败：{err}"));
                        self.dialog = Some(DialogState::PasswordPrompt(d));
                        cx.notify();
                        return;
                    }
                    self.reload_data(cx);
                    self.add_toast(
                        crate::toast::ToastKind::Success,
                        "私钥口令已保存",
                        "口令已加密保存到保险库。",
                        cx,
                    );
                }
                let Some(host) = self.hosts.iter().find(|h| h.id == host_id).cloned() else {
                    self.add_toast(
                        crate::toast::ToastKind::Error,
                        "无法连接",
                        "主机已不存在。",
                        cx,
                    );
                    cx.notify();
                    return;
                };
                self.connect_host_with_passphrase(
                    &host,
                    original_password,
                    Some(password),
                    window,
                    cx,
                );
            }
            PasswordPurpose::OpenSftp { host_id } => {
                if d.remember {
                    if let Err(err) = self
                        .store
                        .set_secret("host", &host_id, "password", &password)
                    {
                        d.error = Some(format!("保存密码失败：{err}"));
                        self.dialog = Some(DialogState::PasswordPrompt(d));
                        cx.notify();
                        return;
                    }
                    self.reload_data(cx);
                    self.add_toast(
                        crate::toast::ToastKind::Success,
                        "密码已保存到保险库",
                        "下次打开 SFTP 将自动登录。",
                        cx,
                    );
                }
                self.open_sftp_tab(Some(host_id), None, window, cx);
            }
            PasswordPurpose::OpenSftpPassphrase {
                host_id,
                credential_id,
            } => {
                if d.remember {
                    if let Err(err) =
                        self.store
                            .set_secret("credential", &credential_id, "passphrase", &password)
                    {
                        d.error = Some(format!("保存口令失败：{err}"));
                        self.dialog = Some(DialogState::PasswordPrompt(d));
                        cx.notify();
                        return;
                    }
                    self.reload_data(cx);
                    self.add_toast(
                        crate::toast::ToastKind::Success,
                        "私钥口令已保存",
                        "口令已加密保存到保险库。",
                        cx,
                    );
                }
                self.open_sftp_tab(Some(host_id), None, window, cx);
            }
            PasswordPurpose::QuickConnect {
                title,
                username,
                host,
                port,
            } => {
                self.connect_quick_with_password(
                    &title, &username, &host, port, password, window, cx,
                );
            }
            PasswordPurpose::OpenSftpQuick {
                title,
                username,
                address,
                port,
            } => {
                let temp =
                    Self::make_quick_host(&title, &username, &address, port, HostAuthUi::Password);
                match prepare_connection(
                    &self.data_dir,
                    &self.hosts,
                    &self.credentials,
                    &self.store,
                    &temp,
                    Some(password.as_str()),
                    None,
                ) {
                    Ok(prepared) => {
                        let info = SftpSessionInfo {
                            host_id: None,
                            title,
                            address,
                            port,
                            username,
                            demo: false,
                        };
                        self.attach_sftp_view(info, Some(prepared), window, cx);
                    }
                    Err(PrepError::Message(message)) => {
                        self.add_toast(
                            crate::toast::ToastKind::Error,
                            "无法打开 SFTP",
                            message,
                            cx,
                        );
                    }
                    Err(_) => {
                        self.add_toast(
                            crate::toast::ToastKind::Error,
                            "无法打开 SFTP",
                            "快速连接缺少必要凭据，请重新输入密码。",
                            cx,
                        );
                    }
                }
            }
            PasswordPurpose::Prompt { respond } => {
                if let Some(tx) = respond {
                    let _ = tx.send(Some(password));
                }
                self.focus_root(window, cx);
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------------ 渲染：主密码

    pub fn render_master_password_dialog(
        &mut self,
        d: &mut MasterPasswordForm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let enable = d.mode.enables();
        let lock_after = d.mode == MasterMode::EnableAndLock;
        let body = div()
            .v_flex()
            .gap_3()
            .px(px(22.))
            .py(px(18.))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(36.))
                            .rounded(px(10.))
                            .bg(theme.accent)
                            .child(icon(IconName::ShieldCheck, 18., theme.accent_foreground)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(px(12.5))
                            .text_color(theme.muted_foreground)
                            .child(if lock_after {
                                "尚未设置主密码。锁定保险库前需先设置主密码，设置后将立即锁定并关闭会话。"
                            } else if enable {
                                U::SETUP_SUBTITLE
                            } else {
                                U::DISABLE_SUBTITLE
                            }),
                    ),
            )
            .child(field_box(
                if enable {
                    U::SETUP_PASSWORD
                } else {
                    U::DISABLE_TITLE
                },
                true,
                cx,
                div()
                    .w_full()
                    .h(px(34.))
                    .child(Input::new(&d.pw1).mask_toggle().cleanable(false)),
            ))
            .when(enable, |s| {
                s.child(field_box(
                    U::SETUP_CONFIRM,
                    true,
                    cx,
                    div()
                        .w_full()
                        .h(px(34.))
                        .child(Input::new(&d.pw2).mask_toggle().cleanable(false)),
                ))
            })
            .when(enable, |s| {
                s.child(hint_text(
                    "主密码仅用于本机加密解锁；忘记主密码将无法恢复保险库中的秘密。",
                    cx,
                ))
            })
            .when_some(d.error.clone(), |s, err| {
                s.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px(px(12.))
                        .py(px(9.))
                        .rounded(px(9.))
                        .bg(theme.danger.opacity(0.1))
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(icon(IconName::CircleAlert, 14., theme.danger))
                        .child(err),
                )
            })
            .into_any_element();

        let footer = div()
            .h_flex()
            .items_center()
            .justify_end()
            .gap_2()
            .w_full()
            .child(
                Button::new("master-cancel")
                    .small()
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            )
            .child(
                Button::new("master-submit")
                    .small()
                    .primary()
                    .label(if lock_after {
                        "启用并锁定"
                    } else if enable {
                        U::SETUP_SAVE
                    } else {
                        U::DISABLE_CONFIRM
                    })
                    .on_click(
                        cx.listener(|this, _, window, cx| this.submit_master_password(window, cx)),
                    ),
            )
            .into_any_element();

        modal_frame(
            cx,
            440.,
            if lock_after {
                "设置主密码并锁定"
            } else if enable {
                U::SETUP_TITLE
            } else {
                U::DISABLE_TITLE
            }
            .to_string(),
            Some(
                if lock_after {
                    "设置主密码后将立即锁定保险库并清除内存中的秘密。"
                } else if enable {
                    "设置后，启动或锁定后需要输入主密码（或使用系统钥匙串）解锁。"
                } else {
                    "关闭后，启动时将自动解锁保险库。"
                }
                .to_string(),
            ),
            cx.listener(|this, _, _, cx| this.close_dialog(cx)),
            body,
            footer,
        )
    }

    pub fn submit_master_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::MasterPassword(d)) = self.dialog.as_ref() else {
            return;
        };
        let mode = d.mode;
        let pw1 = Zeroizing::new(d.pw1.read(cx).value().to_string());
        let pw2 = Zeroizing::new(d.pw2.read(cx).value().to_string());

        let result: Result<(), String> = match mode {
            MasterMode::Enable | MasterMode::EnableAndLock => {
                if pw1.chars().count() < 8 {
                    Err(U::ERR_SHORT.into())
                } else if pw1 != pw2 {
                    Err(U::ERR_MISMATCH.into())
                } else {
                    match self.store.enable_master_password(&pw1) {
                        Ok(()) => {
                            if mode == MasterMode::Enable {
                                self.add_toast(
                                    crate::toast::ToastKind::Success,
                                    "主密码已启用",
                                    "下次启动或锁定后需要使用主密码（或系统钥匙串）解锁。",
                                    cx,
                                );
                            }
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            MasterMode::Disable => {
                if pw1.is_empty() {
                    Err("请输入当前主密码。".into())
                } else {
                    match self.store.disable_master_password(&pw1) {
                        Ok(()) => {
                            self.add_toast(
                                crate::toast::ToastKind::Success,
                                "主密码已关闭",
                                "启动时将继续自动解锁保险库。",
                                cx,
                            );
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
            }
        };
        match result {
            Ok(()) => {
                self.dialog = None;
                if mode == MasterMode::EnableAndLock {
                    self.refresh_vault_info(cx);
                    // 主密码已设置成功；立即执行真正的锁定（关闭会话并清除秘密）。
                    self.lock_vault(window, cx);
                } else {
                    self.refresh_vault_info(cx);
                    cx.notify();
                }
            }
            Err(err) => {
                if let Some(DialogState::MasterPassword(d)) = self.dialog.as_mut() {
                    d.error = Some(err);
                }
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------------ 渲染：确认

    pub fn render_confirm_dialog(
        &mut self,
        d: &mut ConfirmDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let danger = d.danger;
        let accent = if danger { theme.danger } else { theme.primary };
        let message = d.message.clone();
        let detail = d.detail.clone();
        let body = div()
            .v_flex()
            .gap_3()
            .px(px(22.))
            .py(px(18.))
            .child(
                div()
                    .h_flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .flex_shrink_0()
                            .rounded(px(9.))
                            .bg(accent.opacity(0.12))
                            .child(icon(
                                if danger {
                                    IconName::TriangleAlert
                                } else {
                                    IconName::Info
                                },
                                17.,
                                accent,
                            )),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .flex_1()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(theme.foreground)
                                    .child(message),
                            )
                            .when_some(detail, |s, detail| {
                                s.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(theme.muted_foreground)
                                        .child(detail),
                                )
                            }),
                    ),
            )
            .into_any_element();

        let confirm_label = d.confirm_label.clone();
        let confirm_btn = if danger {
            Button::new("confirm-ok").small().danger()
        } else {
            Button::new("confirm-ok").small().primary()
        };
        let footer = div()
            .h_flex()
            .items_center()
            .justify_end()
            .gap_2()
            .w_full()
            .child(
                Button::new("confirm-cancel")
                    .small()
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            )
            .child(
                confirm_btn
                    .label(confirm_label)
                    .on_click(cx.listener(|this, _, _, cx| this.confirm_action(cx))),
            )
            .into_any_element();

        modal_frame(
            cx,
            440.,
            d.title.clone(),
            None,
            cx.listener(|this, _, _, cx| this.close_dialog(cx)),
            body,
            footer,
        )
    }

    pub fn confirm_action(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let DialogState::Confirm(confirm) = dialog else {
            self.dialog = Some(dialog);
            return;
        };
        match confirm.action {
            ConfirmAction::DeleteHost(id) => {
                let name = self
                    .hosts
                    .iter()
                    .find(|h| h.id == id)
                    .map(|h| h.display_name())
                    .unwrap_or_else(|| id.clone());
                match self.store.delete_host(&id) {
                    Ok(()) => {
                        if self.selected_host.as_deref() == Some(id.as_str()) {
                            self.selected_host = None;
                        }
                        self.reload_data(cx);
                        self.add_toast(
                            crate::toast::ToastKind::Success,
                            "主机已删除",
                            format!("「{name}」及其保存的秘密已删除"),
                            cx,
                        );
                    }
                    Err(e) => self.add_toast(crate::toast::ToastKind::Error, "删除失败", e, cx),
                }
            }
            ConfirmAction::DeleteCredential(id) => {
                let name = self
                    .credentials
                    .iter()
                    .find(|c| c.id == id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| id.clone());
                match self.store.delete_credential(&id) {
                    Ok(()) => {
                        if self.selected_credential.as_deref() == Some(id.as_str()) {
                            self.selected_credential = None;
                        }
                        self.reload_data(cx);
                        self.add_toast(
                            crate::toast::ToastKind::Success,
                            "凭据已删除",
                            format!("「{name}」已删除；引用它的主机已改为「无密码」"),
                            cx,
                        );
                    }
                    Err(e) => self.add_toast(crate::toast::ToastKind::Error, "删除失败", e, cx),
                }
            }
            ConfirmAction::DeleteForward(id) => {
                let name = self
                    .forwards
                    .iter()
                    .find(|f| f.id == id)
                    .map(|f| f.name.clone())
                    .unwrap_or_else(|| id.clone());
                let host_id = self
                    .forwards
                    .iter()
                    .find(|f| f.id == id)
                    .and_then(|f| f.host_id.clone());
                match self.store.delete_forward(&id) {
                    Ok(()) => {
                        if self.selected_forward.as_deref() == Some(id.as_str()) {
                            self.selected_forward = None;
                        }
                        self.reload_data(cx);
                        self.push_forwards_to_terminals(host_id.as_deref(), cx);
                        self.add_toast(
                            crate::toast::ToastKind::Success,
                            "转发规则已删除",
                            format!("「{name}」已删除"),
                            cx,
                        );
                    }
                    Err(e) => self.add_toast(crate::toast::ToastKind::Error, "删除失败", e, cx),
                }
            }
            ConfirmAction::RemoveKnownHost {
                host,
                port,
                key_type,
            } => match self.store.remove_known_host(&host, port, &key_type) {
                Ok(()) => {
                    self.add_toast(
                        crate::toast::ToastKind::Success,
                        "已删除已知主机记录",
                        format!("{host}:{port} ({key_type})"),
                        cx,
                    );
                }
                Err(e) => self.add_toast(crate::toast::ToastKind::Error, "删除失败", e, cx),
            },
            ConfirmAction::ClearRecents => match self.store.clear_recents() {
                Ok(()) => {
                    self.reload_data(cx);
                    self.add_toast(
                        crate::toast::ToastKind::Info,
                        "已清空最近连接",
                        "记录已清除",
                        cx,
                    );
                }
                Err(e) => self.add_toast(crate::toast::ToastKind::Error, "操作失败", e, cx),
            },
        }
        cx.notify();
    }

    // ------------------------------------------------------------------ 渲染：导入

    pub fn render_import_dialog(
        &mut self,
        d: &mut ImportDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let source = d.source;
        let parsed = d.parsed;
        let rows = d.rows.clone();
        let known_hosts = d.known_hosts.clone();
        let warnings = d.warnings.clone();
        let error = d.error.clone();
        let selected_count = d.selected_count();

        let source_bar = div()
            .h_flex()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(10.))
            .bg(theme.muted)
            .w_full()
            .child(
                segment_pill(
                    "imp-src-putty",
                    "PuTTY",
                    source == ImportSourceUi::Putty,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_import_source(ImportSourceUi::Putty, window, cx);
                })),
            )
            .child(
                segment_pill(
                    "imp-src-winscp",
                    "WinSCP",
                    source == ImportSourceUi::WinScp,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_import_source(ImportSourceUi::WinScp, window, cx);
                })),
            )
            .child(
                segment_pill(
                    "imp-src-openssh",
                    "OpenSSH",
                    source == ImportSourceUi::OpenSsh,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_import_source(ImportSourceUi::OpenSsh, window, cx);
                })),
            )
            .child(
                segment_pill(
                    "imp-src-known",
                    "known_hosts",
                    source == ImportSourceUi::KnownHosts,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_import_source(ImportSourceUi::KnownHosts, window, cx);
                })),
            );

        let path_row = div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_end()
                    .child(div().flex_1().min_w_0().child(field_box(
                        "来源文件 / 目录",
                        true,
                        cx,
                        input_shell(Input::new(&d.path), cx),
                    )))
                    .child(
                        Button::new("import-parse")
                            .small()
                            .outline()
                            .icon(IconName::Search)
                            .label("解析预览")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.parse_import_dialog(window, cx);
                            })),
                    ),
            )
            .child(hint_text(source.hint(), cx));

        let preview: AnyElement = if let Some(err) = error {
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .px(px(12.))
                .py(px(9.))
                .rounded(px(9.))
                .bg(theme.danger.opacity(0.1))
                .text_size(px(12.))
                .text_color(theme.danger)
                .child(icon(IconName::CircleAlert, 14., theme.danger))
                .child(err)
                .into_any_element()
        } else if !parsed {
            div()
                .v_flex()
                .items_center()
                .justify_center()
                .gap_2()
                .py(px(22.))
                .rounded(px(10.))
                .border_1()
                .border_dashed()
                .border_color(theme.border)
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child(icon(
                    IconName::Import,
                    20.,
                    theme.muted_foreground.opacity(0.7),
                ))
                .child("点击「解析预览」查看可导入的条目，再选择要保存的内容。")
                .into_any_element()
        } else if source == ImportSourceUi::KnownHosts {
            if known_hosts.is_empty() {
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child("没有解析到可导入的 known_hosts 明文记录。")
                    .into_any_element()
            } else {
                let items: Vec<AnyElement> = known_hosts
                    .iter()
                    .map(|k| {
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .h(px(30.))
                            .px(px(10.))
                            .border_b_1()
                            .border_color(theme.border.opacity(0.6))
                            .child(icon(IconName::ShieldCheck, 13., theme.success))
                            .child(
                                div()
                                    .w(px(190.))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(format!("{}:{}", k.host, k.port)),
                            )
                            .child(
                                div()
                                    .w(px(120.))
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(k.key_type.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.))
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(k.fingerprint.clone()),
                            )
                            .into_any_element()
                    })
                    .collect();
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(format!("将导入 {} 条已知主机记录", known_hosts.len())),
                            )
                            .child(
                                Button::new("import-toggle-all")
                                    .xsmall()
                                    .ghost()
                                    .label("清空")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(DialogState::Import(d)) = &mut this.dialog {
                                            d.known_hosts.clear();
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("import-known-list")
                            .v_flex()
                            .max_h(px(230.))
                            .overflow_y_scroll()
                            .rounded(px(9.))
                            .border_1()
                            .border_color(theme.border)
                            .children(items),
                    )
                    .into_any_element()
            }
        } else if rows.is_empty() {
            div()
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child("没有解析到可导入的 SSH 主机。")
                .into_any_element()
        } else {
            let selected_total = rows.iter().filter(|r| r.selected).count();
            let items: Vec<AnyElement> = rows
                .iter()
                .enumerate()
                .map(|(idx, row)| {
                    let checked = row.selected;
                    let target = if row.username.is_empty() {
                        format!("{}:{}", row.address, row.port)
                    } else {
                        format!("{}@{}:{}", row.username, row.address, row.port)
                    };
                    div()
                        .id(("import-row", idx))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px(px(10.))
                        .py(px(6.))
                        .border_b_1()
                        .border_color(theme.border.opacity(0.6))
                        .cursor_pointer()
                        .hover({
                            let hover_bg = theme.muted;
                            move |s| s.bg(hover_bg)
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(16.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(if checked { theme.primary } else { theme.input })
                                .bg(if checked {
                                    theme.primary
                                } else {
                                    theme.popover
                                })
                                .when(checked, |s| {
                                    s.child(icon(IconName::Check, 11., theme.primary_foreground))
                                }),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap(px(1.))
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .child(row.name.clone()),
                                        )
                                        .when(!row.group.is_empty(), |s| {
                                            s.child(pill(
                                                row.group.clone(),
                                                theme.accent,
                                                theme.accent_foreground,
                                            ))
                                        })
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(theme.muted_foreground)
                                                .child(target.clone()),
                                        ),
                                )
                                .when(!row.warnings.is_empty(), |s| {
                                    s.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(theme.warning)
                                            .child(row.warnings.join(" · ")),
                                    )
                                }),
                        )
                        .child(pill(
                            row.protocol.clone(),
                            theme.muted,
                            theme.muted_foreground,
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(DialogState::Import(d)) = &mut this.dialog {
                                if let Some(r) = d.rows.get_mut(idx) {
                                    r.selected = !r.selected;
                                }
                                cx.notify();
                            }
                        }))
                        .into_any_element()
                })
                .collect();
            div()
                .v_flex()
                .gap_2()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(format!(
                                    "解析到 {} 个主机，已选择 {} 个",
                                    rows.len(),
                                    selected_total
                                )),
                        )
                        .child(
                            Button::new("import-toggle-all")
                                .xsmall()
                                .ghost()
                                .label(if selected_total == rows.len() {
                                    "取消全选"
                                } else {
                                    "全选"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(DialogState::Import(d)) = &mut this.dialog {
                                        let all = d.rows.iter().all(|r| r.selected);
                                        for r in d.rows.iter_mut() {
                                            r.selected = !all;
                                        }
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .child(
                    div()
                        .id("import-row-list")
                        .v_flex()
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .rounded(px(9.))
                        .border_1()
                        .border_color(theme.border)
                        .children(items),
                )
                .into_any_element()
        };

        let warnings_view: AnyElement = if warnings.is_empty() {
            div().into_any_element()
        } else {
            div()
                .v_flex()
                .gap_1()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(9.))
                .bg(theme.warning.opacity(0.09))
                .text_size(px(11.5))
                .text_color(theme.warning)
                .children(
                    warnings
                        .iter()
                        .take(4)
                        .map(|w| div().child(format!("· {w}"))),
                )
                .into_any_element()
        };

        let body = div()
            .id("import-body")
            .v_flex()
            .gap_4()
            .px(px(22.))
            .py(px(18.))
            .max_h(px(560.))
            .overflow_y_scroll()
            .child(source_bar)
            .child(path_row)
            .child(preview)
            .child(warnings_view)
            .into_any_element();
        let _ = window;

        let import_label = if selected_count > 0 {
            format!("导入选中（{selected_count}）")
        } else {
            "导入选中".to_string()
        };
        let footer = div()
            .h_flex()
            .items_center()
            .gap_2()
            .w_full()
            .child(hint_text(
                "导入不会移除源配置；已保存的 PuTTY / WinSCP 密码不会被读取。",
                cx,
            ))
            .child(div().flex_1())
            .child(
                Button::new("import-cancel")
                    .small()
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            )
            .child(
                Button::new("import-apply")
                    .small()
                    .primary()
                    .icon(IconName::Import)
                    .label(import_label)
                    .on_click(cx.listener(|this, _, window, cx| this.apply_import(window, cx))),
            )
            .into_any_element();

        modal_frame(
            cx,
            640.,
            "导入会话".into(),
            Some("从 PuTTY / WinSCP / OpenSSH 迁移主机与已知主机记录".into()),
            cx.listener(|this, _, _, cx| this.close_dialog(cx)),
            body,
            footer,
        )
    }

    pub fn switch_import_source(
        &mut self,
        source: ImportSourceUi,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_path = source.default_path();
        if let Some(DialogState::Import(d)) = self.dialog.as_mut() {
            if d.source == source {
                return;
            }
            d.source = source;
            d.rows.clear();
            d.known_hosts.clear();
            d.warnings.clear();
            d.error = None;
            d.parsed = false;
            let path_input = d.path.clone();
            path_input.update(cx, |state, cx| state.set_value(default_path, window, cx));
        }
        cx.notify();
    }

    pub fn parse_import_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::Import(d)) = self.dialog.as_ref() else {
            return;
        };
        let source = d.source;
        let raw_path = d.path.read(cx).value().trim().to_string();
        let result = parse_import_source(source, &raw_path);
        if let Some(DialogState::Import(d)) = self.dialog.as_mut() {
            match result {
                Ok(parsed) => {
                    d.rows = parsed.rows;
                    d.known_hosts = parsed.known_hosts;
                    d.warnings = parsed.warnings;
                    d.error = None;
                    d.parsed = true;
                }
                Err(err) => {
                    d.rows.clear();
                    d.known_hosts.clear();
                    d.warnings.clear();
                    d.error = Some(err);
                    d.parsed = false;
                }
            }
        }
        cx.notify();
    }

    pub fn apply_import(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::Import(d)) = self.dialog.as_ref() else {
            return;
        };
        let source = d.source;
        let rows: Vec<ImportedHostRow> = d.rows.iter().filter(|r| r.selected).cloned().collect();
        let known_hosts = d.known_hosts.clone();
        if source == ImportSourceUi::KnownHosts {
            if known_hosts.is_empty() {
                if let Some(DialogState::Import(d)) = self.dialog.as_mut() {
                    d.error = Some("没有可导入的记录。".into());
                }
                cx.notify();
                return;
            }
            let mut count = 0usize;
            let mut ssh_known =
                lilac_ssh::KnownHosts::load(&self.store.known_hosts_path()).unwrap_or_default();
            let mut ssh_synced = 0usize;
            for k in &known_hosts {
                if self.store.learn_known_host(k.clone()).is_ok() {
                    count += 1;
                }
                if let Ok(public_key) = russh::keys::PublicKey::from_openssh(&k.public_key)
                    && ssh_known.learn(&k.host, k.port, &public_key).is_ok()
                {
                    ssh_synced += 1;
                }
            }
            if ssh_synced > 0 {
                let _ = ssh_known.save(&self.store.known_hosts_path());
            }
            self.dialog = None;
            self.reload_data(cx);
            let message = if ssh_synced > 0 {
                format!("已导入 {count} 条已知主机记录，并同步到 SSH 信任列表")
            } else {
                format!("已导入 {count} 条已知主机记录")
            };
            self.add_toast(crate::toast::ToastKind::Success, "导入完成", message, cx);
            cx.notify();
            return;
        }
        if rows.is_empty() {
            if let Some(DialogState::Import(d)) = self.dialog.as_mut() {
                d.error = Some("请至少选择一个要导入的主机。".into());
            }
            cx.notify();
            return;
        }
        let mut imported = 0usize;
        let mut warnings: Vec<String> = Vec::new();
        let now = crate::runtime::now_ms();
        for row in rows {
            if row.address.trim().is_empty() {
                continue;
            }
            let mut auth = HostAuthUi::None;
            // 如果导出了 IdentityFile / PublicKeyFile，读取并规范化私钥，创建共享凭据。
            if let Some(key_path) = row.key_path.as_ref() {
                let expanded = crate::runtime::expand_tilde(key_path);
                match std::fs::read_to_string(&expanded) {
                    Ok(raw) if !raw.trim().is_empty() => {
                        let cred_id = crate::backend::Store::new_id("cred");
                        match lilac_import::import_private_key(&raw, None) {
                            Ok(imported) => {
                                let cred = CredentialEntry {
                                    id: cred_id.clone(),
                                    name: format!("{}（导入密钥）", row.name),
                                    kind: CredentialKindUi::Key,
                                    username: row.username.clone(),
                                    key_algorithm: Some(imported.algorithm.clone()),
                                    public_key: imported.public_key.clone(),
                                    has_passphrase: imported.was_passphrase_protected,
                                    created_at: now,
                                    updated_at: now,
                                };
                                let _ = self.store.upsert_credential(cred);
                                let _ = self.store.set_secret(
                                    "credential",
                                    &cred_id,
                                    "private_key",
                                    imported.openssh_private_key.as_str(),
                                );
                                auth = HostAuthUi::Credential {
                                    credential_id: cred_id,
                                };
                            }
                            Err(lilac_import::ImportError::PassphraseRequired) => {
                                let cred = CredentialEntry {
                                    id: cred_id.clone(),
                                    name: format!("{}（导入密钥）", row.name),
                                    kind: CredentialKindUi::Key,
                                    username: row.username.clone(),
                                    key_algorithm: detect_key_algorithm(&raw),
                                    public_key: std::fs::read_to_string(
                                        expanded.with_extension("pub"),
                                    )
                                    .ok(),
                                    has_passphrase: true,
                                    created_at: now,
                                    updated_at: now,
                                };
                                let _ = self.store.upsert_credential(cred);
                                let _ = self.store.set_secret(
                                    "credential",
                                    &cred_id,
                                    "private_key",
                                    &raw,
                                );
                                auth = HostAuthUi::Credential {
                                    credential_id: cred_id,
                                };
                                warnings.push(format!(
                                    "{} 的私钥已加密，连接时将询问口令（或在凭据中补充口令）。",
                                    row.name
                                ));
                            }
                            Err(err) => {
                                warnings.push(format!("{} 的私钥无法导入：{err}", row.name));
                            }
                        }
                    }
                    _ => warnings.push(format!("{} 的密钥文件无法读取：{key_path}", row.name)),
                }
            }
            let route = match (&row.proxy_host, row.proxy_port) {
                (Some(host), Some(port)) if !host.is_empty() && port > 0 => HostRouteUi::Proxy {
                    kind: row.proxy_kind.unwrap_or(ProxyKindUi::Socks5),
                    host: host.clone(),
                    port,
                    username: row.proxy_username.clone(),
                    has_password: false,
                },
                _ => HostRouteUi::Direct,
            };
            let host = HostEntry {
                id: crate::backend::Store::new_id("host"),
                name: row.name.clone(),
                group: row.group.clone(),
                address: row.address.clone(),
                port: row.port.max(1),
                username: row.username.clone(),
                auth,
                route,
                options: HostOptionsUi::default(),
                created_at: now,
                updated_at: now,
            };
            if self.store.upsert_host(host).is_ok() {
                imported += 1;
                if let Some(k) = row.host_key.clone() {
                    let _ = self.store.learn_known_host(k);
                }
            }
        }
        self.dialog = None;
        self.reload_data(cx);
        self.sidebar_tab = SidebarTab::Hosts;
        let message = if warnings.is_empty() {
            format!("成功导入 {imported} 个主机")
        } else {
            format!("成功导入 {imported} 个主机；{} 条警告", warnings.len())
        };
        self.add_toast(crate::toast::ToastKind::Success, "导入完成", message, cx);
        cx.notify();
    }
}

// ------------------------------------------------------------------ 导入解析（lilac-import）

#[derive(Default)]
pub struct ParsedImport {
    pub rows: Vec<ImportedHostRow>,
    pub known_hosts: Vec<KnownHostUi>,
    pub warnings: Vec<String>,
}

fn parse_import_source(source: ImportSourceUi, raw_path: &str) -> Result<ParsedImport, String> {
    if raw_path.is_empty() {
        return Err("请填写来源文件或目录路径。".into());
    }
    let path = crate::runtime::expand_tilde(raw_path);
    if !path.exists() {
        return Err(format!("路径不存在：{}", path.display()));
    }
    match source {
        ImportSourceUi::OpenSsh => {
            let text = read_text_lossy(&path)?;
            let hosts = lilac_import::parse_openssh_config(&text);
            Ok(parsed_from_hosts(hosts, "OpenSSH"))
        }
        ImportSourceUi::KnownHosts => {
            let text = read_text_lossy(&path)?;
            let result = lilac_import::parse_known_hosts_with_warnings(&text);
            let mut parsed = ParsedImport {
                warnings: result.warnings,
                ..Default::default()
            };
            for k in result.hosts {
                parsed.known_hosts.push(imported_known_host_to_ui(k));
            }
            Ok(parsed)
        }
        ImportSourceUi::WinScp => {
            let text = read_text_lossy(&path)?;
            let hosts = lilac_import::parse_winscp_ini(&text).map_err(import_err)?;
            Ok(parsed_from_hosts(hosts, "WinSCP"))
        }
        ImportSourceUi::Putty => {
            if path.is_dir() {
                let hosts = lilac_import::import_putty_from_dir(&path).map_err(import_err)?;
                Ok(parsed_from_hosts(hosts, "PuTTY"))
            } else {
                let is_reg = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("reg"))
                    .unwrap_or(false);
                if is_reg {
                    let hosts = lilac_import::parse_putty_reg_file(&path).map_err(import_err)?;
                    Ok(parsed_from_hosts(hosts, "PuTTY"))
                } else {
                    let text = read_text_lossy(&path)?;
                    if text.contains("Windows Registry Editor") || text.contains("[HKEY_") {
                        let hosts = lilac_import::parse_putty_reg(&text).map_err(import_err)?;
                        Ok(parsed_from_hosts(hosts, "PuTTY"))
                    } else {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "PuTTY 会话".into());
                        match lilac_import::parse_putty_session_file(&text, &name)
                            .map_err(import_err)?
                        {
                            Some(host) => Ok(parsed_from_hosts(vec![host], "PuTTY")),
                            None => Err("未在文件中找到 PuTTY SSH 会话字段（HostName）。".into()),
                        }
                    }
                }
            }
        }
    }
}

fn import_err(err: lilac_import::ImportError) -> String {
    format!("解析失败：{err}")
}

fn read_text_lossy(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("无法读取文件：{e}"))?;
    Ok(decode_text(&bytes))
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        let start = if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF
        {
            3
        } else {
            0
        };
        String::from_utf8_lossy(&bytes[start..]).to_string()
    }
}

/// 根据公钥 base64 blob 计算 OpenSSH `SHA256:...` 指纹。
pub fn fingerprint_from_key_base64(key_base64: &str) -> String {
    match base64::engine::general_purpose::STANDARD.decode(key_base64.trim()) {
        Ok(bytes) => {
            let digest = Sha256::digest(&bytes);
            format!(
                "SHA256:{}",
                base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
            )
        }
        Err(_) => "SHA256:（无法解析）".into(),
    }
}

fn imported_known_host_to_ui(k: lilac_import::ImportedKnownHost) -> KnownHostUi {
    let fingerprint = fingerprint_from_key_base64(&k.public_key);
    let public_key = if k.public_key.contains(' ') {
        k.public_key.clone()
    } else {
        format!("{} {}", k.key_type, k.public_key)
    };
    KnownHostUi {
        host: k.host,
        port: k.port,
        key_type: k.key_type,
        public_key,
        fingerprint,
        added_at: crate::runtime::now_ms(),
    }
}

fn parsed_from_hosts(hosts: Vec<lilac_import::ImportedHost>, default_group: &str) -> ParsedImport {
    let mut parsed = ParsedImport::default();
    for h in hosts {
        match h.protocol {
            lilac_import::ImportedProtocol::Ssh => {}
            _ => {
                parsed
                    .warnings
                    .push(format!("已跳过非 SSH 会话：{}", h.name));
                continue;
            }
        }
        let mut warnings = h.warnings.clone();
        let group = if h.group_path.is_empty() {
            default_group.to_string()
        } else {
            h.group_path.join(" / ")
        };
        if let Some(jump) = &h.jump_host {
            warnings.push(format!("跳板「{jump}」未自动导入，请手动配置"));
        }
        let (proxy_kind, proxy_host, proxy_port, proxy_username) = match &h.proxy {
            Some(p) => {
                let kind = match p.kind {
                    lilac_import::ProxyKind::Socks5 => Some(ProxyKindUi::Socks5),
                    lilac_import::ProxyKind::Http => Some(ProxyKindUi::Http),
                    lilac_import::ProxyKind::Other => {
                        warnings.push(format!("代理类型「{:?}」不受支持，已忽略", p.kind));
                        None
                    }
                };
                (kind, Some(p.host.clone()), Some(p.port), p.username.clone())
            }
            None => (None, None, None, None),
        };
        let key_path = h.key_path.as_ref().map(|p| p.to_string_lossy().to_string());
        let host_key = h.host_key.as_ref().map(|k| {
            let fingerprint = fingerprint_from_key_base64(&k.public_key);
            KnownHostUi {
                host: k.host.clone(),
                port: k.port,
                key_type: k.key_type.clone(),
                public_key: format!("{} {}", k.key_type, k.public_key),
                fingerprint,
                added_at: crate::runtime::now_ms(),
            }
        });
        parsed.rows.push(ImportedHostRow {
            name: h.name,
            address: h.address,
            port: h.port,
            username: h.username.unwrap_or_default(),
            group,
            protocol: "SSH".into(),
            key_path,
            proxy_kind,
            proxy_host,
            proxy_port,
            proxy_username,
            warnings,
            host_key,
            selected: true,
        });
    }
    parsed
}

fn detect_key_algorithm(text: &str) -> Option<String> {
    let upper = text.to_uppercase();
    if upper.contains("BEGIN OPENSSH PRIVATE KEY") {
        Some("OpenSSH".into())
    } else if upper.contains("BEGIN RSA PRIVATE KEY") {
        Some("RSA".into())
    } else if upper.contains("BEGIN EC PRIVATE KEY") {
        Some("ECDSA".into())
    } else if upper.contains("BEGIN") && upper.contains("PRIVATE KEY") {
        Some("PKCS#8".into())
    } else if upper.contains("PUTTY-USER-KEY-FILE") {
        Some("PPK".into())
    } else {
        None
    }
}
