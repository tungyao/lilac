//! 对话框：状态结构、表单校验与渲染。
//!
//! 包含：
//! - 新建 / 编辑主机（`HostForm`）
//! - 新建 / 编辑凭据（`CredentialForm`）
//! - 新建 / 编辑端口转发（`ForwardForm`）
//! - 其余小对话框（主机密钥确认、密码询问、主密码、确认、导入）见 `dialogs_extra.rs`
//!
//! 所有表单错误均以简体中文内联显示；主按钮统一使用紫色 primary 样式。

use crate::app::{LilacApp, new_input, new_textarea};
use crate::dialogs_extra::*;
use crate::models::*;
use crate::strings::{credential_dialog as C, host_dialog as H};
use crate::theme::soft_shadow;
use crate::widgets::{
    field_box, hint_text, icon, icon_button, input_shell, pill, segment_pill, switch_track,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::InputState;
use gpui_kit::component::input::{Input, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// ------------------------------------------------------------------ 状态定义

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthModeUi {
    Password,
    Credential,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteTabUi {
    Direct,
    Jump,
    Proxy,
    ProxyCommand,
}

/// 主机编辑表单。
pub struct HostForm {
    pub editing_id: Option<String>,
    pub created_at: i64,
    pub name: Entity<InputState>,
    pub group: Entity<InputState>,
    pub address: Entity<InputState>,
    pub port: Entity<InputState>,
    pub username: Entity<InputState>,
    pub auth_mode: AuthModeUi,
    pub credential_id: Option<String>,
    pub password: Entity<InputState>,
    pub has_saved_password: bool,
    pub route_tab: RouteTabUi,
    pub jump_ids: Vec<String>,
    pub proxy_kind: ProxyKindUi,
    pub proxy_host: Entity<InputState>,
    pub proxy_port: Entity<InputState>,
    pub proxy_username: Entity<InputState>,
    pub proxy_password: Entity<InputState>,
    pub proxy_has_saved_password: bool,
    pub proxy_command: Entity<InputState>,
    pub advanced_open: bool,
    pub keepalive: Entity<InputState>,
    pub legacy_algorithms: bool,
    pub charset: String,
    pub backspace: String,
    pub totp: bool,
    pub totp_secret: Entity<InputState>,
    pub totp_secret_saved: bool,
    pub login_commands: Entity<InputState>,
    pub error: Option<String>,
    pub test_result: Option<(bool, String)>,
}

pub struct HostDraft {
    pub host: HostEntry,
    pub password_secret: Option<String>,
    pub totp_secret: Option<String>,
    pub proxy_password_secret: Option<String>,
}

impl HostForm {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<LilacApp>,
        host: Option<&HostEntry>,
        saved_password: bool,
        saved_totp_secret: bool,
        saved_proxy_password: bool,
    ) -> Self {
        let now = crate::runtime::now_ms();
        let (name, group, address, port, username) = match host {
            Some(h) => (
                h.name.clone(),
                h.group.clone(),
                h.address.clone(),
                h.port.to_string(),
                h.username.clone(),
            ),
            None => (
                String::new(),
                String::new(),
                String::new(),
                "22".into(),
                String::new(),
            ),
        };
        let mut auth_mode = AuthModeUi::Password;
        let mut credential_id = None;
        let mut has_saved = saved_password;
        if let Some(h) = host {
            match &h.auth {
                HostAuthUi::Password => auth_mode = AuthModeUi::Password,
                HostAuthUi::Credential { credential_id: id } => {
                    auth_mode = AuthModeUi::Credential;
                    credential_id = Some(id.clone());
                    has_saved = false;
                }
                HostAuthUi::None => {
                    auth_mode = AuthModeUi::None;
                    has_saved = false;
                }
            }
        }
        let mut route_tab = RouteTabUi::Direct;
        let mut jump_ids = Vec::new();
        let mut proxy_kind = ProxyKindUi::Socks5;
        let mut proxy_host = String::new();
        let mut proxy_port = "1080".to_string();
        let mut proxy_username = String::new();
        let mut proxy_has_password = saved_proxy_password;
        let mut proxy_command = String::new();
        if let Some(h) = host {
            match &h.route {
                HostRouteUi::Direct => {}
                HostRouteUi::Jump { host_ids } => {
                    route_tab = RouteTabUi::Jump;
                    jump_ids = host_ids.clone();
                }
                HostRouteUi::Proxy {
                    kind,
                    host: ph,
                    port: pp,
                    username: pu,
                    has_password,
                } => {
                    route_tab = RouteTabUi::Proxy;
                    proxy_kind = *kind;
                    proxy_host = ph.clone();
                    proxy_port = pp.to_string();
                    proxy_username = pu.clone().unwrap_or_default();
                    proxy_has_password = *has_password || saved_proxy_password;
                }
                HostRouteUi::ProxyCommand(cmd) => {
                    route_tab = RouteTabUi::ProxyCommand;
                    proxy_command = cmd.clone();
                }
            }
        }
        let options = host.map(|h| h.options.clone()).unwrap_or_default();
        let keepalive = options.keepalive_secs.to_string();
        let login_commands = options.login_commands.join("; ");

        Self {
            editing_id: host.map(|h| h.id.clone()),
            created_at: host.map(|h| h.created_at).unwrap_or(now),
            name: new_input(window, cx, H::NAME_PLACEHOLDER, &name),
            group: new_input(window, cx, H::GROUP_PLACEHOLDER, &group),
            address: new_input(window, cx, H::ADDRESS_PLACEHOLDER, &address),
            port: new_input(window, cx, "22", &port),
            username: new_input(window, cx, H::USERNAME_PLACEHOLDER, &username),
            auth_mode,
            credential_id,
            password: new_masked_input(
                window,
                cx,
                if has_saved {
                    "已保存（留空保持不变）"
                } else {
                    H::PASSWORD_PLACEHOLDER
                },
                "",
            ),
            has_saved_password: has_saved,
            route_tab,
            jump_ids,
            proxy_kind,
            proxy_host: new_input(window, cx, "例如 127.0.0.1", &proxy_host),
            proxy_port: new_input(window, cx, "1080", &proxy_port),
            proxy_username: new_input(window, cx, H::PROXY_USERNAME, &proxy_username),
            proxy_password: new_masked_input(
                window,
                cx,
                if proxy_has_password {
                    "已保存（留空保持不变）"
                } else {
                    H::PROXY_PASSWORD
                },
                "",
            ),
            proxy_has_saved_password: proxy_has_password,
            proxy_command: new_input(window, cx, H::PROXY_COMMAND_PLACEHOLDER, &proxy_command),
            advanced_open: false,
            keepalive: new_input(window, cx, "30", &keepalive),
            legacy_algorithms: options.legacy_algorithms,
            charset: if options.charset == "GBK" {
                "GBK".into()
            } else {
                "UTF-8".into()
            },
            backspace: if options.backspace == "Ctrl+H" {
                "Ctrl+H".into()
            } else {
                "DEL".into()
            },
            totp: options.totp,
            totp_secret: new_masked_input(window, cx, H::TOTP_SECRET_PLACEHOLDER, ""),
            totp_secret_saved: saved_totp_secret,
            login_commands: new_input(window, cx, H::LOGIN_COMMANDS_PLACEHOLDER, &login_commands),
            error: None,
            test_result: None,
        }
    }

    /// 校验并生成主机草稿（不写存储）。
    pub fn draft(&self, cx: &App) -> Result<HostDraft, String> {
        let address = self.address.read(cx).value().trim().to_string();
        if address.is_empty() {
            return Err(H::ERR_ADDRESS.into());
        }
        if address.contains(char::is_whitespace) {
            return Err("地址不能包含空格。".into());
        }
        let port_raw = self.port.read(cx).value().trim().to_string();
        let port_num: u32 = port_raw.parse().map_err(|_| H::ERR_PORT.to_string())?;
        if port_num == 0 || port_num > 65535 {
            return Err(H::ERR_PORT.into());
        }
        let port = port_num as u16;
        let raw_name = self.name.read(cx).value().trim().to_string();
        let name = if raw_name.is_empty() {
            address.clone()
        } else {
            raw_name
        };
        let group = self.group.read(cx).value().trim().to_string();
        let username = self.username.read(cx).value().trim().to_string();

        let auth = match self.auth_mode {
            AuthModeUi::Password => HostAuthUi::Password,
            AuthModeUi::None => HostAuthUi::None,
            AuthModeUi::Credential => match &self.credential_id {
                Some(id) => HostAuthUi::Credential {
                    credential_id: id.clone(),
                },
                None => return Err(H::ERR_CREDENTIAL.into()),
            },
        };

        let new_proxy_password = self.proxy_password.read(cx).value().to_string();
        let route = match self.route_tab {
            RouteTabUi::Direct => HostRouteUi::Direct,
            RouteTabUi::Jump => {
                if self.jump_ids.is_empty() {
                    return Err("请至少选择一个跳板主机，或改用直连。".into());
                }
                HostRouteUi::Jump {
                    host_ids: self.jump_ids.clone(),
                }
            }
            RouteTabUi::Proxy => {
                let host = self.proxy_host.read(cx).value().trim().to_string();
                let port_raw = self.proxy_port.read(cx).value().trim().to_string();
                let proxy_port: u32 = port_raw
                    .parse()
                    .map_err(|_| "代理端口必须是 1–65535 之间的数字。".to_string())?;
                if host.is_empty() || proxy_port == 0 || proxy_port > 65535 {
                    return Err(H::ERR_PROXY_HOST.into());
                }
                let pu = self.proxy_username.read(cx).value().trim().to_string();
                HostRouteUi::Proxy {
                    kind: self.proxy_kind,
                    host,
                    port: proxy_port as u16,
                    username: if pu.is_empty() { None } else { Some(pu) },
                    has_password: self.proxy_has_saved_password || !new_proxy_password.is_empty(),
                }
            }
            RouteTabUi::ProxyCommand => {
                let cmd = self.proxy_command.read(cx).value().trim().to_string();
                if cmd.is_empty() {
                    return Err(H::ERR_PROXY_CMD.into());
                }
                HostRouteUi::ProxyCommand(cmd)
            }
        };

        let keepalive_raw = self.keepalive.read(cx).value().trim().to_string();
        let keepalive_secs: u32 = if keepalive_raw.is_empty() {
            30
        } else {
            keepalive_raw
                .parse()
                .map_err(|_| "保活间隔必须是非负整数（秒）。".to_string())?
        };
        if keepalive_secs > 86_400 {
            return Err("保活间隔过大（最大 86400 秒）。".into());
        }
        let commands_raw = self.login_commands.read(cx).value().to_string();
        let login_commands: Vec<String> = commands_raw
            .split([';', '\n'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let now = crate::runtime::now_ms();
        let (id, created_at) = match &self.editing_id {
            Some(id) => (id.clone(), self.created_at),
            None => (crate::backend::Store::new_id("host"), now),
        };

        let password_value = self.password.read(cx).value().to_string();
        let password_secret = if password_value.is_empty() {
            None
        } else {
            Some(password_value)
        };
        let totp_value = self.totp_secret.read(cx).value().trim().to_string();
        let totp_secret = if totp_value.is_empty() {
            None
        } else {
            Some(totp_value)
        };
        let proxy_password_secret = if new_proxy_password.is_empty() {
            None
        } else {
            Some(new_proxy_password)
        };

        Ok(HostDraft {
            host: HostEntry {
                id,
                name,
                group,
                address,
                port,
                username,
                auth,
                route,
                options: HostOptionsUi {
                    keepalive_secs,
                    legacy_algorithms: self.legacy_algorithms,
                    charset: self.charset.clone(),
                    backspace: self.backspace.clone(),
                    totp: self.totp,
                    login_commands,
                },
                created_at,
                updated_at: now,
            },
            password_secret,
            totp_secret,
            proxy_password_secret,
        })
    }
}

/// 凭据编辑表单。
pub struct CredentialForm {
    pub editing_id: Option<String>,
    pub created_at: i64,
    pub name: Entity<InputState>,
    pub username: Entity<InputState>,
    pub kind: CredentialKindUi,
    pub password: Entity<InputState>,
    pub private_key: Entity<TextareaState>,
    pub passphrase: Entity<InputState>,
    pub import_path: Entity<InputState>,
    pub public_key: Option<String>,
    pub existing_kind: Option<CredentialKindUi>,
    pub existing_key_algorithm: Option<String>,
    pub has_saved_secret: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
}

pub struct CredentialDraft {
    pub entry: CredentialEntry,
    pub password_secret: Option<String>,
    pub private_key_secret: Option<String>,
    pub passphrase_secret: Option<String>,
}

impl CredentialForm {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<LilacApp>,
        cred: Option<&CredentialEntry>,
        saved_password: bool,
        saved_key: bool,
        saved_passphrase: bool,
    ) -> Self {
        let now = crate::runtime::now_ms();
        let kind = cred.map(|c| c.kind).unwrap_or(CredentialKindUi::Password);
        let has_saved_secret = match kind {
            CredentialKindUi::Password => saved_password,
            CredentialKindUi::Key => saved_key,
            CredentialKindUi::Agent => false,
        };
        Self {
            editing_id: cred.map(|c| c.id.clone()),
            created_at: cred.map(|c| c.created_at).unwrap_or(now),
            name: new_input(
                window,
                cx,
                C::NAME_PLACEHOLDER,
                cred.map(|c| c.name.as_str()).unwrap_or(""),
            ),
            username: new_input(
                window,
                cx,
                C::USERNAME_PLACEHOLDER,
                cred.map(|c| c.username.as_str()).unwrap_or(""),
            ),
            kind,
            password: new_masked_input(
                window,
                cx,
                if kind == CredentialKindUi::Password && has_saved_secret {
                    "已保存（留空保持不变）"
                } else {
                    C::PASSWORD_PLACEHOLDER
                },
                "",
            ),
            private_key: new_textarea(window, cx, C::PRIVATE_KEY_PLACEHOLDER, ""),
            passphrase: new_masked_input(
                window,
                cx,
                if kind == CredentialKindUi::Key && saved_passphrase {
                    "已保存（留空保持不变）"
                } else {
                    C::KEY_PASSPHRASE_PLACEHOLDER
                },
                "",
            ),
            import_path: new_input(window, cx, C::IMPORT_FILE_PLACEHOLDER, ""),
            public_key: cred.and_then(|c| c.public_key.clone()),
            existing_kind: cred.map(|c| c.kind),
            existing_key_algorithm: cred.and_then(|c| c.key_algorithm.clone()),
            has_saved_secret,
            error: None,
            notice: None,
        }
    }

    pub fn draft(&self, cx: &App) -> Result<CredentialDraft, String> {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err(C::ERR_NAME.into());
        }
        let username = self.username.read(cx).value().trim().to_string();
        let password_value = self.password.read(cx).value().to_string();
        let key_value = self.private_key.read(cx).value().to_string();
        let passphrase_value = self.passphrase.read(cx).value().to_string();

        let mut normalized_key: Option<String> = None;
        let mut key_algorithm: Option<String> = None;
        let mut public_key: Option<String> = None;
        let mut has_passphrase = false;

        match self.kind {
            CredentialKindUi::Password => {
                if password_value.is_empty()
                    && !(self.has_saved_secret && self.editing_id.is_some())
                {
                    return Err(C::ERR_PASSWORD.into());
                }
            }
            CredentialKindUi::Key => {
                let key_missing = key_value.trim().is_empty();
                let keep_existing = key_missing
                    && self.existing_kind == Some(CredentialKindUi::Key)
                    && self.editing_id.is_some();
                if key_missing && !keep_existing {
                    return Err(C::ERR_KEY.into());
                }
                if !key_missing {
                    let pass_opt = if passphrase_value.is_empty() {
                        None
                    } else {
                        Some(passphrase_value.as_str())
                    };
                    match lilac_import::import_private_key(&key_value, pass_opt) {
                        Ok(imported) => {
                            normalized_key = Some(imported.openssh_private_key.to_string());
                            key_algorithm = Some(imported.algorithm);
                            public_key = imported.public_key;
                            has_passphrase =
                                imported.was_passphrase_protected && pass_opt.is_some();
                        }
                        Err(lilac_import::ImportError::PassphraseRequired) => {
                            return Err("私钥已加密，请填写私钥口令。".into());
                        }
                        Err(lilac_import::ImportError::InvalidPassphrase) => {
                            return Err("私钥口令不正确，请重试。".into());
                        }
                        Err(err) => return Err(format!("私钥无法解析：{err}")),
                    }
                } else {
                    key_algorithm = self.existing_key_algorithm.clone();
                    public_key = self.public_key.clone();
                    has_passphrase = !passphrase_value.is_empty() || self.has_saved_secret;
                }
            }
            CredentialKindUi::Agent => {}
        }

        let now = crate::runtime::now_ms();
        let (id, created_at) = match &self.editing_id {
            Some(id) => (id.clone(), self.created_at),
            None => (crate::backend::Store::new_id("cred"), now),
        };
        let key_algorithm = if self.kind == CredentialKindUi::Key {
            key_algorithm.or_else(|| Some("SSH 私钥".into()))
        } else {
            None
        };
        let public_key = if self.kind == CredentialKindUi::Key {
            public_key
        } else {
            None
        };
        let has_passphrase = self.kind == CredentialKindUi::Key && has_passphrase;

        Ok(CredentialDraft {
            entry: CredentialEntry {
                id,
                name,
                kind: self.kind,
                username,
                key_algorithm,
                public_key,
                has_passphrase,
                created_at,
                updated_at: now,
            },
            password_secret: if password_value.is_empty() {
                None
            } else {
                Some(password_value)
            },
            private_key_secret: normalized_key,
            passphrase_secret: if passphrase_value.is_empty() {
                None
            } else {
                Some(passphrase_value)
            },
        })
    }
}

/// 端口转发规则编辑表单。
pub struct ForwardForm {
    pub editing_id: Option<String>,
    pub name: Entity<InputState>,
    pub kind: ForwardKindUi,
    pub host_id: Option<String>,
    pub bind_host: Entity<InputState>,
    pub bind_port: Entity<InputState>,
    pub target_host: Entity<InputState>,
    pub target_port: Entity<InputState>,
    pub error: Option<String>,
}

impl ForwardForm {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<LilacApp>,
        rule: Option<&ForwardRuleUi>,
    ) -> Self {
        let (name, kind, host_id, bind_host, bind_port, target_host, target_port) = match rule {
            Some(r) => (
                r.name.clone(),
                r.kind,
                r.host_id.clone(),
                r.bind_host.clone(),
                r.bind_port.to_string(),
                r.target_host.clone(),
                r.target_port.to_string(),
            ),
            None => (
                String::new(),
                ForwardKindUi::Local,
                None,
                "127.0.0.1".into(),
                "8080".into(),
                "127.0.0.1".into(),
                "80".into(),
            ),
        };
        Self {
            editing_id: rule.map(|r| r.id.clone()),
            name: new_input(window, cx, "例如：内网 Web 调试", &name),
            kind,
            host_id,
            bind_host: new_input(window, cx, "127.0.0.1", &bind_host),
            bind_port: new_input(window, cx, "8080", &bind_port),
            target_host: new_input(window, cx, "127.0.0.1", &target_host),
            target_port: new_input(window, cx, "80", &target_port),
            error: None,
        }
    }

    pub fn draft(&self, cx: &App, enabled: bool) -> Result<ForwardRuleUi, String> {
        let bind_host = self.bind_host.read(cx).value().trim().to_string();
        let bind_port: u32 = self
            .bind_port
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "监听端口必须是 1–65535 之间的数字。".to_string())?;
        if bind_host.is_empty() || bind_port == 0 || bind_port > 65535 {
            return Err("请填写有效的监听地址与端口（1–65535）。".into());
        }
        let target_host = self.target_host.read(cx).value().trim().to_string();
        let target_port_raw = self.target_port.read(cx).value().trim().to_string();
        let target_port: u16 = if self.kind == ForwardKindUi::Dynamic {
            0
        } else {
            let p: u32 = target_port_raw
                .parse()
                .map_err(|_| "目标端口必须是 1–65535 之间的数字。".to_string())?;
            if p == 0 || p > 65535 {
                return Err("目标端口必须在 1–65535 之间。".into());
            }
            if target_host.is_empty() {
                return Err("请填写目标地址。".into());
            }
            p as u16
        };
        let name_raw = self.name.read(cx).value().trim().to_string();
        let name = if name_raw.is_empty() {
            format!("{} :{}", self.kind.label(), bind_port)
        } else {
            name_raw
        };
        let id = self
            .editing_id
            .clone()
            .unwrap_or_else(|| crate::backend::Store::new_id("fwd"));
        Ok(ForwardRuleUi {
            id,
            name,
            kind: self.kind,
            host_id: self.host_id.clone(),
            bind_host,
            bind_port: bind_port as u16,
            target_host,
            target_port,
            enabled,
        })
    }
}

/// 所有模态对话框的统一状态。
pub enum DialogState {
    HostEditor(HostForm),
    CredentialEditor(CredentialForm),
    ForwardEditor(ForwardForm),
    HostKey(HostKeyDialog),
    PasswordPrompt(PasswordPromptDialog),
    MasterPassword(MasterPasswordForm),
    Confirm(ConfirmDialog),
    Import(ImportDialog),
}

// ------------------------------------------------------------------ 表单辅助

pub fn new_masked_input(
    window: &mut Window,
    cx: &mut Context<LilacApp>,
    placeholder: &str,
    default: &str,
) -> Entity<InputState> {
    cx.new(|cx| {
        let state = InputState::new(window, cx)
            .placeholder(placeholder.to_string())
            .masked(true)
            .submit_on_enter(true);
        if default.is_empty() {
            state
        } else {
            state.default_value(default.to_string())
        }
    })
}

fn segmented_bar(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .h_flex()
        .items_center()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(10.))
        .bg(theme.muted)
        .w_full()
}

fn section_title(title: &'static str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(title)
}

fn error_banner(message: String, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .px(px(12.))
        .py(px(9.))
        .rounded(px(9.))
        .bg(theme.danger.opacity(0.1))
        .border_1()
        .border_color(theme.danger.opacity(0.3))
        .text_size(px(12.))
        .text_color(theme.danger)
        .child(icon(IconName::CircleAlert, 14., theme.danger))
        .child(message)
}

fn info_banner(message: String, ok: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let (fg, icon_name) = if ok {
        (theme.success, IconName::CircleCheck)
    } else {
        (theme.warning, IconName::TriangleAlert)
    };
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .px(px(12.))
        .py(px(9.))
        .rounded(px(9.))
        .bg(fg.opacity(0.1))
        .border_1()
        .border_color(fg.opacity(0.3))
        .text_size(px(12.))
        .text_color(fg)
        .child(icon(icon_name, 14., fg))
        .child(message)
}

fn form_input(input: &Entity<InputState>, cx: &App) -> Div {
    input_shell(Input::new(input), cx)
}

// ------------------------------------------------------------------ 主机对话框渲染

impl LilacApp {
    pub fn render_host_dialog(
        &mut self,
        form: &mut HostForm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let credentials = self.credentials.clone();
        let all_hosts = self.hosts.clone();
        let editing_id = form.editing_id.clone();
        let auth_mode = form.auth_mode;
        let route_tab = form.route_tab;
        let advanced_open = form.advanced_open;
        let selected_cred = form.credential_id.clone();
        let jump_ids = form.jump_ids.clone();
        let proxy_kind = form.proxy_kind;
        let charset = form.charset.clone();
        let backspace = form.backspace.clone();
        let legacy = form.legacy_algorithms;
        let totp = form.totp;
        let has_saved_password = form.has_saved_password;
        let proxy_has_saved_password = form.proxy_has_saved_password;
        let totp_secret_saved = form.totp_secret_saved;

        // ---------------- 基本信息
        let basic = div()
            .v_flex()
            .gap_3()
            .child(section_title(H::SECTION_BASIC, cx))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w_0().child(field_box(
                        H::NAME,
                        false,
                        cx,
                        form_input(&form.name, cx),
                    )))
                    .child(div().flex_1().min_w_0().child(field_box(
                        H::GROUP,
                        false,
                        cx,
                        form_input(&form.group, cx),
                    ))),
            )
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w_0().child(field_box(
                        H::ADDRESS,
                        true,
                        cx,
                        form_input(&form.address, cx),
                    )))
                    .child(div().w(px(92.)).child(field_box(
                        H::PORT,
                        true,
                        cx,
                        form_input(&form.port, cx),
                    )))
                    .child(div().w(px(190.)).child(field_box(
                        H::USERNAME,
                        false,
                        cx,
                        form_input(&form.username, cx),
                    ))),
            );

        // ---------------- 认证
        let auth_password_active = auth_mode == AuthModeUi::Password;
        let auth_cred_active = auth_mode == AuthModeUi::Credential;
        let auth_none_active = auth_mode == AuthModeUi::None;
        let auth_bar = segmented_bar(cx)
            .child(
                segment_pill(
                    "auth-mode-password",
                    H::AUTH_PASSWORD,
                    auth_password_active,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                        f.auth_mode = AuthModeUi::Password;
                        f.error = None;
                        cx.notify();
                    }
                })),
            )
            .child(
                segment_pill(
                    "auth-mode-credential",
                    H::AUTH_CREDENTIAL,
                    auth_cred_active,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                        f.auth_mode = AuthModeUi::Credential;
                        f.error = None;
                        cx.notify();
                    }
                })),
            )
            .child(
                segment_pill("auth-mode-none", H::AUTH_NONE, auth_none_active, cx)
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                            f.auth_mode = AuthModeUi::None;
                            f.error = None;
                            cx.notify();
                        }
                    })),
            );

        let auth_body: AnyElement = if auth_password_active {
            div()
                .v_flex()
                .gap_2()
                .child(field_box(
                    H::PASSWORD,
                    false,
                    cx,
                    div()
                        .w_full()
                        .h(px(34.))
                        .child(Input::new(&form.password).mask_toggle().cleanable(false)),
                ))
                .child(hint_text(
                    if has_saved_password {
                        "已保存密码；留空则保持不变，输入新值将覆盖。"
                    } else {
                        H::PASSWORD_HINT
                    },
                    cx,
                ))
                .into_any_element()
        } else if auth_cred_active {
            if credentials.is_empty() {
                div()
                    .child(hint_text(H::NO_CREDENTIALS, cx))
                    .into_any_element()
            } else {
                let rows: Vec<AnyElement> = credentials
                    .iter()
                    .map(|cred| {
                        let selected = selected_cred.as_deref() == Some(cred.id.as_str());
                        let cred_id = cred.id.clone();
                        let (kind_icon, kind_color) = match cred.kind {
                            CredentialKindUi::Password => (IconName::KeyRound, theme.primary),
                            CredentialKindUi::Key => (IconName::FileKey, theme.primary),
                            CredentialKindUi::Agent => {
                                (IconName::FingerprintPattern, theme.success)
                            }
                        };
                        let hover_bg = if selected { theme.accent } else { theme.muted };
                        div()
                            .id(format!("host-cred-{}", cred.id))
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .h(px(36.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(if selected {
                                theme.primary
                            } else {
                                theme.border
                            })
                            .bg(if selected {
                                theme.accent
                            } else {
                                theme.popover
                            })
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .child(icon(kind_icon, 14., kind_color))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if selected {
                                        theme.accent_foreground
                                    } else {
                                        theme.foreground
                                    })
                                    .child(cred.name.clone()),
                            )
                            .child(pill(cred.kind.label(), theme.muted, theme.muted_foreground))
                            .child(div().flex_1())
                            .when(!cred.username.is_empty(), |s| {
                                s.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.muted_foreground)
                                        .child(format!("@{}", cred.username)),
                                )
                            })
                            .when(selected, |s| {
                                s.child(icon(IconName::Check, 14., theme.primary))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                                    f.credential_id = Some(cred_id.clone());
                                    f.error = None;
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
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(H::CREDENTIAL),
                    )
                    .child(
                        div()
                            .id("host-cred-list")
                            .v_flex()
                            .gap(px(6.))
                            .max_h(px(132.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .into_any_element()
            }
        } else {
            div().child(hint_text(H::NONE_HINT, cx)).into_any_element()
        };

        let auth = div()
            .v_flex()
            .gap_3()
            .child(section_title(H::SECTION_AUTH, cx))
            .child(auth_bar)
            .child(auth_body);

        // ---------------- 连接方式
        let route_direct = route_tab == RouteTabUi::Direct;
        let route_jump = route_tab == RouteTabUi::Jump;
        let route_proxy = route_tab == RouteTabUi::Proxy;
        let route_cmd = route_tab == RouteTabUi::ProxyCommand;
        let route_bar = segmented_bar(cx)
            .child(
                segment_pill("route-direct", H::ROUTE_DIRECT, route_direct, cx)
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                            f.route_tab = RouteTabUi::Direct;
                            f.error = None;
                            cx.notify();
                        }
                    })),
            )
            .child(
                segment_pill("route-jump", H::ROUTE_JUMP, route_jump, cx)
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                            f.route_tab = RouteTabUi::Jump;
                            f.error = None;
                            cx.notify();
                        }
                    })),
            )
            .child(
                segment_pill("route-proxy", H::ROUTE_PROXY, route_proxy, cx)
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                            f.route_tab = RouteTabUi::Proxy;
                            f.error = None;
                            cx.notify();
                        }
                    })),
            )
            .child(
                segment_pill("route-cmd", H::ROUTE_PROXY_COMMAND, route_cmd, cx)
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                            f.route_tab = RouteTabUi::ProxyCommand;
                            f.error = None;
                            cx.notify();
                        }
                    })),
            );

        let route_body: AnyElement = if route_direct {
            div()
                .child(hint_text(
                    "直接连接目标主机；代理、跳板等可选设置可稍后在编辑主机时调整。",
                    cx,
                ))
                .into_any_element()
        } else if route_jump {
            let candidates: Vec<HostEntry> = all_hosts
                .iter()
                .filter(|h| Some(&h.id) != editing_id.as_ref())
                .cloned()
                .collect();
            if candidates.is_empty() {
                div().child(hint_text(H::JUMP_EMPTY, cx)).into_any_element()
            } else {
                let rows: Vec<AnyElement> = candidates
                    .iter()
                    .map(|h| {
                        let checked = jump_ids.contains(&h.id);
                        let host_id = h.id.clone();
                        div()
                            .id(format!("jump-host-{}", h.id))
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .h(px(34.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(if checked { theme.primary } else { theme.border })
                            .bg(if checked { theme.accent } else { theme.popover })
                            .cursor_pointer()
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
                                        s.child(icon(
                                            IconName::Check,
                                            11.,
                                            theme.primary_foreground,
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(h.display_name()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme.muted_foreground)
                                    .child(h.user_at_address()),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                                    if let Some(pos) = f.jump_ids.iter().position(|x| x == &host_id)
                                    {
                                        f.jump_ids.remove(pos);
                                    } else {
                                        f.jump_ids.push(host_id.clone());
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
                    .child(hint_text(H::JUMP_HINT, cx))
                    .child(
                        div()
                            .id("jump-host-list")
                            .v_flex()
                            .gap(px(6.))
                            .max_h(px(150.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .when(!jump_ids.is_empty(), |s| {
                        s.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.accent_foreground)
                                .child(format!("已选择 {} 个跳板主机", jump_ids.len())),
                        )
                    })
                    .into_any_element()
            }
        } else if route_proxy {
            let socks_active = proxy_kind == ProxyKindUi::Socks5;
            let http_active = proxy_kind == ProxyKindUi::Http;
            div()
                .v_flex()
                .gap_3()
                .child(
                    segmented_bar(cx)
                        .child(
                            segment_pill("proxy-socks5", H::PROXY_KIND_SOCKS5, socks_active, cx)
                                .flex_1()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                                        f.proxy_kind = ProxyKindUi::Socks5;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            segment_pill("proxy-http", H::PROXY_KIND_HTTP, http_active, cx)
                                .flex_1()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                                        f.proxy_kind = ProxyKindUi::Http;
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_3()
                        .items_start()
                        .child(div().flex_1().min_w_0().child(field_box(
                            H::PROXY_HOST,
                            true,
                            cx,
                            form_input(&form.proxy_host, cx),
                        )))
                        .child(div().w(px(92.)).child(field_box(
                            "端口",
                            true,
                            cx,
                            form_input(&form.proxy_port, cx),
                        ))),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_3()
                        .items_start()
                        .child(div().flex_1().min_w_0().child(field_box(
                            H::PROXY_USERNAME,
                            false,
                            cx,
                            form_input(&form.proxy_username, cx),
                        )))
                        .child(
                            div().flex_1().min_w_0().child(field_box(
                                H::PROXY_PASSWORD,
                                false,
                                cx,
                                div().w_full().h(px(34.)).child(
                                    Input::new(&form.proxy_password)
                                        .mask_toggle()
                                        .cleanable(false),
                                ),
                            )),
                        ),
                )
                .when(proxy_has_saved_password, |s| {
                    s.child(hint_text("已保存代理密码；留空保持不变。", cx))
                })
                .into_any_element()
        } else {
            div()
                .v_flex()
                .gap_2()
                .child(field_box(
                    H::ROUTE_PROXY_COMMAND,
                    true,
                    cx,
                    form_input(&form.proxy_command, cx),
                ))
                .child(hint_text(
                    "支持 %h（主机）与 %p（端口）占位符；仅作用于第一跳。",
                    cx,
                ))
                .into_any_element()
        };

        let route = div()
            .v_flex()
            .gap_3()
            .child(section_title(H::SECTION_ROUTE, cx))
            .child(route_bar)
            .child(route_body);

        // ---------------- 高级选项（折叠）
        let advanced_hover_bg = theme.accent;
        let advanced_toggle = div()
            .id("host-advanced-toggle")
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(36.))
            .px(px(10.))
            .rounded(px(9.))
            .bg(theme.muted.opacity(0.6))
            .cursor_pointer()
            .hover(move |s| s.bg(advanced_hover_bg))
            .child(icon(
                if advanced_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                15.,
                theme.accent_foreground,
            ))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(H::SECTION_ADVANCED),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "保活 {}s · {} · {} · {}",
                        form.keepalive.read(cx).value(),
                        charset,
                        backspace,
                        if totp { "TOTP 开" } else { "TOTP 关" }
                    )),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                    f.advanced_open = !f.advanced_open;
                    cx.notify();
                }
            }));

        let advanced_body: AnyElement = if advanced_open {
            let charset_utf8 = charset == "UTF-8";
            let charset_gbk = charset == "GBK";
            let bs_del = backspace == "DEL";
            let bs_ctrlh = backspace == "Ctrl+H";
            div()
                .v_flex()
                .gap_3()
                .pt(px(2.))
                .child(
                    div()
                        .h_flex()
                        .gap_3()
                        .items_start()
                        .child(div().w(px(160.)).child(field_box(
                            H::KEEPALIVE,
                            false,
                            cx,
                            form_input(&form.keepalive, cx),
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap_2()
                                .child(div().pt(px(20.)).child(hint_text(H::KEEPALIVE_HINT, cx))),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_4()
                        .items_start()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(H::CHARSET),
                                )
                                .child(
                                    segmented_bar(cx)
                                        .child(
                                            segment_pill("charset-utf8", "UTF-8", charset_utf8, cx)
                                                .flex_1()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(DialogState::HostEditor(f)) =
                                                        &mut this.dialog
                                                    {
                                                        f.charset = "UTF-8".into();
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                        .child(
                                            segment_pill("charset-gbk", "GBK", charset_gbk, cx)
                                                .flex_1()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(DialogState::HostEditor(f)) =
                                                        &mut this.dialog
                                                    {
                                                        f.charset = "GBK".into();
                                                        cx.notify();
                                                    }
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(H::BACKSPACE),
                                )
                                .child(
                                    segmented_bar(cx)
                                        .child(
                                            segment_pill("bs-del", "DEL (0x7F)", bs_del, cx)
                                                .flex_1()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(DialogState::HostEditor(f)) =
                                                        &mut this.dialog
                                                    {
                                                        f.backspace = "DEL".into();
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                        .child(
                                            segment_pill("bs-ctrlh", "Ctrl+H", bs_ctrlh, cx)
                                                .flex_1()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(DialogState::HostEditor(f)) =
                                                        &mut this.dialog
                                                    {
                                                        f.backspace = "Ctrl+H".into();
                                                        cx.notify();
                                                    }
                                                })),
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .flex_1()
                                .child(switch_track("toggle-legacy", legacy, cx).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                                            f.legacy_algorithms = !f.legacy_algorithms;
                                            cx.notify();
                                        }
                                    }),
                                ))
                                .child(
                                    div()
                                        .v_flex()
                                        .gap(px(1.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(theme.foreground)
                                                .child(H::LEGACY_ALGORITHMS),
                                        )
                                        .child(hint_text(H::LEGACY_HINT, cx)),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .child(switch_track("toggle-totp", totp, cx).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if let Some(DialogState::HostEditor(f)) = &mut this.dialog {
                                            f.totp = !f.totp;
                                            cx.notify();
                                        }
                                    },
                                )))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(theme.foreground)
                                        .child(H::TOTP),
                                ),
                        ),
                )
                .when(totp, |s| {
                    s.child(
                        div()
                            .v_flex()
                            .gap_2()
                            .child(field_box(
                                H::TOTP_SECRET,
                                false,
                                cx,
                                div().w_full().h(px(34.)).child(
                                    Input::new(&form.totp_secret).mask_toggle().cleanable(false),
                                ),
                            ))
                            .when(totp_secret_saved, |s| {
                                s.child(hint_text("已保存 TOTP 密钥；留空保持不变。", cx))
                            }),
                    )
                })
                .child(field_box(
                    H::LOGIN_COMMANDS,
                    false,
                    cx,
                    form_input(&form.login_commands, cx),
                ))
                .into_any_element()
        } else {
            div().into_any_element()
        };

        let error_block: Option<AnyElement> = form
            .error
            .clone()
            .map(|e| error_banner(e, cx).into_any_element())
            .or_else(|| {
                form.test_result
                    .clone()
                    .map(|(ok, msg)| info_banner(msg, ok, cx).into_any_element())
            });

        let body = div()
            .id("host-form-body")
            .v_flex()
            .gap_5()
            .px(px(22.))
            .py(px(18.))
            .max_h(px(520.))
            .overflow_y_scroll()
            .child(basic)
            .child(auth)
            .child(route)
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(advanced_toggle)
                    .child(advanced_body),
            )
            .when_some(error_block, |s, e| s.child(e))
            .into_any_element();

        let title = if form.editing_id.is_some() {
            H::EDIT_TITLE
        } else {
            H::NEW_TITLE
        };
        let subtitle = if form.editing_id.is_some() {
            "修改连接参数；留空的密码字段会保留保险库中已保存的值。"
        } else {
            "配置 SSH 连接；保存后双击即可连接，密码将加密存入保险库。"
        };

        let footer = div()
            .h_flex()
            .items_center()
            .gap_2()
            .w_full()
            .child(
                Button::new("host-test")
                    .small()
                    .outline()
                    .icon(IconName::Zap)
                    .label(H::TEST)
                    .on_click(cx.listener(|this, _, _, cx| this.test_host_dialog(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("host-cancel")
                    .small()
                    .ghost()
                    .label(H::CANCEL)
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            )
            .child(
                Button::new("host-save")
                    .small()
                    .primary()
                    .icon(IconName::Check)
                    .label(H::SAVE)
                    .on_click(cx.listener(|this, _, window, cx| this.save_host_dialog(window, cx))),
            )
            .into_any_element();

        modal_frame(
            cx,
            660.,
            title.to_string(),
            Some(subtitle.to_string()),
            cx.listener(|this, _, _, cx| this.close_dialog(cx)),
            body,
            footer,
        )
    }

    pub fn test_host_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(DialogState::HostEditor(form)) = self.dialog.as_ref() else {
            return;
        };
        let result = form.draft(cx);
        if let Some(DialogState::HostEditor(form)) = self.dialog.as_mut() {
            match result {
                Ok(draft) => {
                    form.error = None;
                    form.test_result = Some((
                        true,
                        format!(
                            "基础校验通过：{}:{}（{}）。保存后连接时将进行真实握手与认证。",
                            draft.host.address,
                            draft.host.port,
                            draft.host.display_name()
                        ),
                    ));
                }
                Err(err) => {
                    form.error = Some(err);
                    form.test_result = None;
                }
            }
        }
        cx.notify();
    }

    pub fn save_host_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::HostEditor(form)) = self.dialog.as_ref() else {
            return;
        };
        let draft = match form.draft(cx) {
            Ok(draft) => draft,
            Err(err) => {
                if let Some(DialogState::HostEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(err);
                }
                cx.notify();
                return;
            }
        };
        let id = draft.host.id.clone();
        let name = draft.host.display_name();
        let is_new = self
            .dialog
            .as_ref()
            .map(|d| matches!(d, DialogState::HostEditor(f) if f.editing_id.is_none()))
            .unwrap_or(false);
        let save_result = (|| -> Result<(), String> {
            self.store.upsert_host(draft.host.clone())?;
            if let Some(pw) = &draft.password_secret {
                self.store.set_secret("host", &id, "password", pw)?;
            }
            if let Some(secret) = &draft.totp_secret {
                self.store.set_secret("host", &id, "totp_secret", secret)?;
            }
            if let Some(pw) = &draft.proxy_password_secret {
                self.store.set_secret("host", &id, "proxy_password", pw)?;
            }
            Ok(())
        })();
        match save_result {
            Ok(()) => {
                self.dialog = None;
                self.reload_data(cx);
                self.selected_host = Some(id);
                if is_new {
                    self.sidebar_tab = crate::app::SidebarTab::Hosts;
                }
                self.add_toast(
                    crate::toast::ToastKind::Success,
                    "主机已保存",
                    format!("「{name}」已写入保险库"),
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                if let Some(DialogState::HostEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(format!("保存失败：{err}"));
                }
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------------ 凭据对话框渲染

    pub fn render_credential_dialog(
        &mut self,
        form: &mut CredentialForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let kind = form.kind;
        let editing = form.editing_id.is_some();

        let kind_bar = segmented_bar(cx)
            .child(
                segment_pill(
                    "cred-kind-password",
                    C::KIND_PASSWORD,
                    kind == CredentialKindUi::Password,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::CredentialEditor(f)) = &mut this.dialog {
                        f.kind = CredentialKindUi::Password;
                        f.error = None;
                        cx.notify();
                    }
                })),
            )
            .child(
                segment_pill(
                    "cred-kind-key",
                    C::KIND_KEY,
                    kind == CredentialKindUi::Key,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::CredentialEditor(f)) = &mut this.dialog {
                        f.kind = CredentialKindUi::Key;
                        f.error = None;
                        cx.notify();
                    }
                })),
            )
            .child(
                segment_pill(
                    "cred-kind-agent",
                    C::KIND_AGENT,
                    kind == CredentialKindUi::Agent,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::CredentialEditor(f)) = &mut this.dialog {
                        f.kind = CredentialKindUi::Agent;
                        f.error = None;
                        cx.notify();
                    }
                })),
            );

        let secret_section: AnyElement = match kind {
            CredentialKindUi::Password => {
                let saved_hint =
                    form.has_saved_secret && form.existing_kind == Some(CredentialKindUi::Password);
                div()
                    .v_flex()
                    .gap_2()
                    .child(field_box(
                        C::PASSWORD,
                        true,
                        cx,
                        div()
                            .w_full()
                            .h(px(34.))
                            .child(Input::new(&form.password).mask_toggle().cleanable(false)),
                    ))
                    .when(saved_hint, |s| {
                        s.child(hint_text("已保存密码；留空则保持不变。", cx))
                    })
                    .into_any_element()
            }
            CredentialKindUi::Key => {
                let key_saved =
                    form.has_saved_secret && form.existing_kind == Some(CredentialKindUi::Key);
                div()
                    .v_flex()
                    .gap_3()
                    .child(field_box(
                        C::PRIVATE_KEY,
                        true,
                        cx,
                        div().w_full().h(px(118.)).child(
                            Textarea::new(&form.private_key).h(px(118.)),
                        ),
                    ))
                    .when(key_saved, |s| {
                        s.child(hint_text("已保存私钥；粘贴新私钥将覆盖原有内容。", cx))
                    })
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_end()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(field_box(
                                        C::IMPORT_FILE,
                                        false,
                                        cx,
                                        form_input(&form.import_path, cx),
                                    )),
                            )
                            .child(
                                Button::new("cred-import-file")
                                    .small()
                                    .outline()
                                    .icon(IconName::Upload)
                                    .label("读取")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.load_private_key_from_file(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap(px(6.))
                            .items_start()
                            .child(
                                Button::new("cred-generate-key")
                                    .small()
                                    .outline()
                                    .icon(IconName::Sparkles)
                                    .label(C::GENERATE_KEY)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.generate_ed25519_key(window, cx);
                                    })),
                            )
                            .child(hint_text(
                                "支持 OpenSSH / PEM / PuTTY PPK（v2/v3）；保存时会校验并转换为 OpenSSH 格式。",
                                cx,
                            )),
                    )
                    .child(field_box(
                        C::KEY_PASSPHRASE,
                        false,
                        cx,
                        div().w_full().h(px(34.)).child(
                            Input::new(&form.passphrase).mask_toggle().cleanable(false),
                        ),
                    ))
                    .when_some(form.public_key.clone(), |s, pk| {
                        let copy_text_value = pk.clone();
                        s.child(
                            div()
                                .v_flex()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(C::PUBLIC_KEY),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .px(px(10.))
                                        .py(px(8.))
                                        .rounded(px(8.))
                                        .bg(theme.muted)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .whitespace_normal()
                                                .text_size(px(11.))
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(theme.muted_foreground)
                                                .child(pk),
                                        )
                                        .child(
                                            Button::new("cred-copy-pubkey")
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Copy)
                                                .label(C::COPY_PUBLIC_KEY)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.copy_text(copy_text_value.clone(), cx);
                                                })),
                                        ),
                                ),
                        )
                    })
                    .into_any_element()
            }
            CredentialKindUi::Agent => div()
                .h_flex()
                .items_center()
                .gap_2()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(9.))
                .bg(theme.accent)
                .text_size(px(12.))
                .text_color(theme.accent_foreground)
                .child(icon(
                    IconName::FingerprintPattern,
                    15.,
                    theme.accent_foreground,
                ))
                .child(C::AGENT_HINT)
                .into_any_element(),
        };

        let body = div()
            .id("cred-form-body")
            .v_flex()
            .gap_4()
            .px(px(22.))
            .py(px(18.))
            .max_h(px(540.))
            .overflow_y_scroll()
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w_0().child(field_box(
                        C::NAME,
                        true,
                        cx,
                        form_input(&form.name, cx),
                    )))
                    .child(div().w(px(210.)).child(field_box(
                        C::USERNAME,
                        false,
                        cx,
                        form_input(&form.username, cx),
                    ))),
            )
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(section_title(C::KIND, cx))
                    .child(kind_bar),
            )
            .child(secret_section)
            .when_some(form.notice.clone(), |s, msg| {
                s.child(info_banner(msg, true, cx))
            })
            .when_some(form.error.clone(), |s, msg| s.child(error_banner(msg, cx)))
            .into_any_element();

        let title = if editing { C::EDIT_TITLE } else { C::NEW_TITLE };
        let subtitle = "共享凭据可在多个主机间复用；秘密字段加密保存在本地保险库。";
        let _ = window;

        let footer = div()
            .h_flex()
            .items_center()
            .gap_2()
            .w_full()
            .child(hint_text(
                "支持密码、OpenSSH / PEM / PPK 私钥与 SSH Agent。",
                cx,
            ))
            .child(div().flex_1())
            .child(
                Button::new("cred-cancel")
                    .small()
                    .ghost()
                    .label(C::CANCEL)
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            )
            .child(
                Button::new("cred-save")
                    .small()
                    .primary()
                    .icon(IconName::Check)
                    .label(C::SAVE)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.save_credential_dialog(window, cx)),
                    ),
            )
            .into_any_element();

        modal_frame(
            cx,
            600.,
            title.to_string(),
            Some(subtitle.to_string()),
            cx.listener(|this, _, _, cx| this.close_dialog(cx)),
            body,
            footer,
        )
    }

    pub fn generate_ed25519_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generated = (|| -> Result<(String, Option<String>), String> {
            let key =
                russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
                    .map_err(|e| format!("生成密钥失败：{e}"))?;
            let public_key = key.public_key().to_openssh().ok();
            let pem = key
                .to_openssh(russh::keys::ssh_key::LineEnding::LF)
                .map_err(|e| format!("编码密钥失败：{e}"))?
                .to_string();
            Ok((pem, public_key))
        })();
        match generated {
            Ok((pem, public_key)) => {
                if let Some(DialogState::CredentialEditor(form)) = self.dialog.as_mut() {
                    let state = form.private_key.clone();
                    state.update(cx, |state, cx| state.set_value(pem, window, cx));
                    form.public_key = public_key;
                    form.error = None;
                    form.notice = Some(C::GENERATED_NOTE.into());
                }
            }
            Err(err) => {
                if let Some(DialogState::CredentialEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(err);
                    form.notice = None;
                }
            }
        }
        cx.notify();
    }

    pub fn load_private_key_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::CredentialEditor(form)) = self.dialog.as_ref() else {
            return;
        };
        let raw = form.import_path.read(cx).value().trim().to_string();
        if raw.is_empty() {
            if let Some(DialogState::CredentialEditor(form)) = self.dialog.as_mut() {
                form.error = Some("请填写私钥文件路径。".into());
            }
            cx.notify();
            return;
        }
        let path = crate::runtime::expand_tilde(&raw);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                if let Some(DialogState::CredentialEditor(form)) = self.dialog.as_mut() {
                    let state = form.private_key.clone();
                    let text_for_state = text.clone();
                    state.update(cx, |state, cx| {
                        state.set_value(text_for_state, window, cx);
                    });
                    form.error = None;
                    form.notice = Some(format!(
                        "已读取私钥文件：{}（{} 字节）",
                        path.display(),
                        text.len()
                    ));
                }
            }
            Err(err) => {
                if let Some(DialogState::CredentialEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(format!("{}{err}", C::ERR_FILE));
                    form.notice = None;
                }
            }
        }
        cx.notify();
    }

    pub fn save_credential_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::CredentialEditor(form)) = self.dialog.as_ref() else {
            return;
        };
        let draft = match form.draft(cx) {
            Ok(d) => d,
            Err(err) => {
                if let Some(DialogState::CredentialEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(err);
                }
                cx.notify();
                return;
            }
        };
        let id = draft.entry.id.clone();
        let name = draft.entry.name.clone();
        let kind = draft.entry.kind;
        let result = (|| -> Result<(), String> {
            self.store.upsert_credential(draft.entry.clone())?;
            match kind {
                CredentialKindUi::Password => {
                    if let Some(pw) = &draft.password_secret {
                        self.store.set_secret("credential", &id, "password", pw)?;
                    }
                    self.store
                        .delete_secret("credential", &id, "private_key")
                        .ok();
                    self.store
                        .delete_secret("credential", &id, "passphrase")
                        .ok();
                }
                CredentialKindUi::Key => {
                    if let Some(key) = &draft.private_key_secret {
                        self.store
                            .set_secret("credential", &id, "private_key", key)?;
                    }
                    if let Some(pass) = &draft.passphrase_secret {
                        self.store
                            .set_secret("credential", &id, "passphrase", pass)?;
                    }
                    self.store.delete_secret("credential", &id, "password").ok();
                }
                CredentialKindUi::Agent => {
                    self.store.delete_secret("credential", &id, "password").ok();
                    self.store
                        .delete_secret("credential", &id, "private_key")
                        .ok();
                    self.store
                        .delete_secret("credential", &id, "passphrase")
                        .ok();
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.dialog = None;
                self.reload_data(cx);
                self.selected_credential = Some(id);
                self.sidebar_tab = crate::app::SidebarTab::Credentials;
                self.add_toast(
                    crate::toast::ToastKind::Success,
                    "凭据已保存",
                    format!("「{name}」已写入保险库"),
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                if let Some(DialogState::CredentialEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(format!("保存失败：{err}"));
                }
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------------ 端口转发对话框渲染

    pub fn render_forward_dialog(
        &mut self,
        form: &mut ForwardForm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let hosts = self.hosts.clone();
        let kind = form.kind;
        let selected_host = form.host_id.clone();

        let kind_bar = segmented_bar(cx)
            .child(
                segment_pill(
                    "fwd-kind-local",
                    ForwardKindUi::Local.label(),
                    kind == ForwardKindUi::Local,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::ForwardEditor(f)) = &mut this.dialog {
                        f.kind = ForwardKindUi::Local;
                        f.error = None;
                        cx.notify();
                    }
                })),
            )
            .child(
                segment_pill(
                    "fwd-kind-remote",
                    ForwardKindUi::Remote.label(),
                    kind == ForwardKindUi::Remote,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::ForwardEditor(f)) = &mut this.dialog {
                        f.kind = ForwardKindUi::Remote;
                        f.error = None;
                        cx.notify();
                    }
                })),
            )
            .child(
                segment_pill(
                    "fwd-kind-dynamic",
                    ForwardKindUi::Dynamic.label(),
                    kind == ForwardKindUi::Dynamic,
                    cx,
                )
                .flex_1()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(DialogState::ForwardEditor(f)) = &mut this.dialog {
                        f.kind = ForwardKindUi::Dynamic;
                        f.error = None;
                        cx.notify();
                    }
                })),
            );

        let host_picker: AnyElement = if hosts.is_empty() {
            hint_text("还没有主机；请先创建主机，再为转发规则选择关联主机。", cx).into_any_element()
        } else {
            let rows: Vec<AnyElement> = hosts
                .iter()
                .map(|h| {
                    let selected = selected_host.as_deref() == Some(h.id.as_str());
                    let host_id = h.id.clone();
                    div()
                        .id(format!("fwd-host-{}", h.id))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if selected {
                            theme.primary
                        } else {
                            theme.border
                        })
                        .bg(if selected {
                            theme.accent
                        } else {
                            theme.popover
                        })
                        .cursor_pointer()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if selected {
                                    theme.accent_foreground
                                } else {
                                    theme.foreground
                                })
                                .child(h.display_name()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.muted_foreground)
                                .child(h.user_at_address()),
                        )
                        .when(selected, |s| {
                            s.child(div().flex_1())
                                .child(icon(IconName::Check, 13., theme.primary))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(DialogState::ForwardEditor(f)) = &mut this.dialog {
                                f.host_id = Some(host_id.clone());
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
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child("关联主机（必选）"),
                )
                .child(
                    div()
                        .id("fwd-host-list")
                        .v_flex()
                        .gap(px(5.))
                        .max_h(px(112.))
                        .overflow_y_scroll()
                        .children(rows),
                )
                .into_any_element()
        };

        let body = div()
            .id("fwd-form-body")
            .v_flex()
            .gap_4()
            .px(px(22.))
            .py(px(18.))
            .max_h(px(520.))
            .overflow_y_scroll()
            .child(field_box("规则名称", false, cx, form_input(&form.name, cx)))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(section_title("转发类型", cx))
                    .child(kind_bar),
            )
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w_0().child(field_box(
                        "监听地址",
                        true,
                        cx,
                        form_input(&form.bind_host, cx),
                    )))
                    .child(div().w(px(110.)).child(field_box(
                        "监听端口",
                        true,
                        cx,
                        form_input(&form.bind_port, cx),
                    ))),
            )
            .when(kind != ForwardKindUi::Dynamic, |s| {
                s.child(
                    div()
                        .h_flex()
                        .gap_3()
                        .items_start()
                        .child(div().flex_1().min_w_0().child(field_box(
                            "目标地址",
                            true,
                            cx,
                            form_input(&form.target_host, cx),
                        )))
                        .child(div().w(px(110.)).child(field_box(
                            "目标端口",
                            true,
                            cx,
                            form_input(&form.target_port, cx),
                        ))),
                )
            })
            .when(kind == ForwardKindUi::Dynamic, |s| {
                s.child(hint_text(
                    "动态转发在本机监听 SOCKS5 服务，流量经关联主机的 SSH 连接发出。",
                    cx,
                ))
            })
            .child(div().v_flex().gap_2().child(host_picker))
            .when_some(form.error.clone(), |s, msg| s.child(error_banner(msg, cx)))
            .into_any_element();

        let title = if form.editing_id.is_some() {
            "编辑端口转发"
        } else {
            "新建端口转发"
        };
        let subtitle =
            "规则保存在保险库中；关联主机的终端会话连接期间生效（启停切换立即对已连接会话生效）。";

        let footer = div()
            .h_flex()
            .items_center()
            .justify_end()
            .gap_2()
            .w_full()
            .child(
                Button::new("fwd-cancel")
                    .small()
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            )
            .child(
                Button::new("fwd-save")
                    .small()
                    .primary()
                    .icon(IconName::Check)
                    .label("保存规则")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.save_forward_dialog(window, cx)),
                    ),
            )
            .into_any_element();

        modal_frame(
            cx,
            560.,
            title.to_string(),
            Some(subtitle.to_string()),
            cx.listener(|this, _, _, cx| this.close_dialog(cx)),
            body,
            footer,
        )
    }

    pub fn save_forward_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(DialogState::ForwardEditor(form)) = self.dialog.as_ref() else {
            return;
        };
        let existing_enabled = form
            .editing_id
            .as_ref()
            .and_then(|id| self.forwards.iter().find(|f| &f.id == id))
            .map(|f| f.enabled)
            .unwrap_or(false);
        let draft = match form.draft(cx, existing_enabled) {
            Ok(d) => d,
            Err(err) => {
                if let Some(DialogState::ForwardEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(err);
                }
                cx.notify();
                return;
            }
        };
        let name = draft.name.clone();
        let id = draft.id.clone();
        let host_id = draft.host_id.clone();
        match self.store.upsert_forward(draft) {
            Ok(()) => {
                self.dialog = None;
                self.reload_data(cx);
                self.push_forwards_to_terminals(host_id.as_deref(), cx);
                self.selected_forward = Some(id);
                self.add_toast(
                    crate::toast::ToastKind::Success,
                    "转发规则已保存",
                    format!("「{name}」已保存"),
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                if let Some(DialogState::ForwardEditor(form)) = self.dialog.as_mut() {
                    form.error = Some(format!("保存失败：{err}"));
                }
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------------ 浮层渲染

    /// 渲染当前模态对话框（返回全屏遮罩元素）。
    pub fn render_dialog_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.dialog.take()?;
        let mut dialog = dialog;
        let element = match &mut dialog {
            DialogState::HostEditor(form) => self.render_host_dialog(form, cx),
            DialogState::CredentialEditor(form) => self.render_credential_dialog(form, window, cx),
            DialogState::ForwardEditor(form) => self.render_forward_dialog(form, cx),
            DialogState::HostKey(d) => self.render_host_key_dialog(d, cx),
            DialogState::PasswordPrompt(d) => self.render_password_prompt(d, cx),
            DialogState::MasterPassword(d) => self.render_master_password_dialog(d, cx),
            DialogState::Confirm(d) => self.render_confirm_dialog(d, cx),
            DialogState::Import(d) => self.render_import_dialog(d, window, cx),
        };
        self.dialog = Some(dialog);
        Some(element)
    }
}

/// 通用模态卡片外框。
pub fn modal_frame(
    cx: &App,
    width: f32,
    title: String,
    subtitle: Option<String>,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    body: AnyElement,
    footer: AnyElement,
) -> AnyElement {
    let theme = cx.theme();
    let soft = soft_shadow(theme.is_dark());
    let on_close = std::rc::Rc::new(on_close);
    let close_for_backdrop = on_close.clone();
    div()
        .id("modal-backdrop")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.overlay)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            close_for_backdrop(&ClickEvent::default(), window, cx);
        })
        .child(
            div()
                .id("modal-card")
                .v_flex()
                .w(px(width))
                .max_h(px(760.))
                .bg(theme.popover)
                .rounded(px(16.))
                .border_1()
                .border_color(theme.border)
                .shadow(soft)
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px(px(22.))
                        .py(px(16.))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .v_flex()
                                .gap(px(2.))
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(title),
                                )
                                .when_some(subtitle, |s, sub| {
                                    s.child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(theme.muted_foreground)
                                            .child(sub),
                                    )
                                }),
                        )
                        .child(
                            icon_button("modal-close", IconName::X, 16., cx)
                                .on_click(move |ev, window, cx| on_close(ev, window, cx)),
                        ),
                )
                .child(div().flex_1().min_h_0().child(body))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .px(px(22.))
                        .py(px(14.))
                        .border_t_1()
                        .border_color(theme.border)
                        .bg(theme.background.opacity(0.6))
                        .child(footer),
                ),
        )
        .into_any_element()
}
