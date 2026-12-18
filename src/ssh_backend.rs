//! SSH 连接适配层：把 UI 数据模型（主机、凭据、保险库秘密）转换为
//! `lilac-ssh` 的 `Route` / `ConnectOptions` / `AuthMethod`，并在 Tokio 运行时中
//! 执行连接、认证、打开 shell、读写循环。
//!
//! 所有与界面交互的回调（主机密钥确认、缺失密码/口令、keyboard-interactive）
//! 都通过 `UiEvent` 通道送回 UI 线程，由对话框收集用户输入后用 oneshot 通道返回，
//! 因此后台任务完全 `Send`，且绝不阻塞 UI 线程。

use crate::backend::Store;
use crate::models::{
    ForwardKindUi, ForwardRuleUi, HostAuthUi, HostEntry, HostRouteUi, ProxyKindUi, VerifyState,
};
use crate::terminal_pane::{SessionCommand, TerminalStatus};
use crate::toast::ToastKind;
use async_trait::async_trait;
use lilac_sftp::{TransferId, TransferView};
use lilac_ssh::{
    AuthMethod, ConnectOptions, Connection, Endpoint, ForwardHandle, ForwardKind as SshForwardKind,
    ForwardSpec, HostKeyStatus, JumpHop, KeyboardInteractivePrompt, PasswordPrompt, Prompts,
    ProxyConfig, ProxyKind as SshProxyKind, Route, SshError, TotpConfig, start_forward,
};
use lilac_terminal_view::SharedEngine;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

/// 后台会话发往 UI 线程的事件。
pub enum UiEvent {
    Status {
        term_id: String,
        status: TerminalStatus,
    },
    /// 共享终端引擎已写入新输出，请刷新对应 `TerminalView`。
    Output { term_id: String },
    /// 最近一次 keepalive 往返测得的延迟（`None` = 尚未测得/本次失败/已断开）。
    Latency {
        term_id: String,
        latency_ms: Option<u32>,
    },
    PromptHostKey {
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
        expected: Option<String>,
        respond: oneshot::Sender<bool>,
    },
    PromptSecret {
        title: String,
        subtitle: String,
        context_label: String,
        target: String,
        field_label: String,
        respond: oneshot::Sender<Option<String>>,
    },
    Finished {
        term_id: String,
        status: TerminalStatus,
    },
    Toast {
        kind: ToastKind,
        title: String,
        message: String,
    },
    /// 端口转发规则在本会话中的启停结果（侧栏卡片状态徽标）。
    ForwardState {
        term_id: String,
        rule_id: String,
        running: bool,
        error: Option<String>,
    },
    /// 周期触发的用户态内存完整性扫描。
    SecuritySweep,
    /// SFTP 会话的单文件传输校验状态更新（全局传输中心镜像用）。
    TransferVerified {
        session_id: u64,
        batch: TransferId,
        file_key: u64,
        state: VerifyState,
    },
    /// SFTP 会话的传输快照（全局传输中心镜像；与 SftpView 队列面板同源同频）。
    TransfersUpdated {
        session_id: u64,
        label: String,
        verify_enabled: bool,
        snapshot: Vec<TransferView>,
    },
    /// SFTP 工作器已退出并完成会话清理（标签关闭且确认无在途传输，或断开清理后）。
    SftpSessionEnded { session_id: u64 },
}

/// 准备好的连接参数（全部可 `Send` 到 Tokio 任务）。
#[derive(Clone)]
pub struct PreparedConnection {
    pub route: Route,
    pub options: ConnectOptions,
    pub methods: Vec<AuthMethod>,
    pub username: String,
    pub login_commands: Vec<String>,
}

pub enum PrepError {
    /// 主机使用密码认证但保险库中没有保存密码 → 弹出密码询问框。
    NeedPassword,
    /// 私钥已加密且没有可用口令 → 弹出口令询问框。
    PassphraseRequired {
        credential_id: String,
    },
    Message(String),
}

fn prep_msg(msg: impl Into<String>) -> PrepError {
    PrepError::Message(msg.into())
}

fn build_totp(store: &Store, host: &HostEntry) -> Result<Option<TotpConfig>, PrepError> {
    if !host.options.totp {
        return Ok(None);
    }
    let secret = store
        .get_secret("host", &host.id, "totp_secret")
        .map_err(prep_msg)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| prep_msg("此主机已启用 TOTP，但保险库中没有 TOTP 密钥；请编辑主机填写。"))?;
    TotpConfig::sha1(secret.as_str().to_owned())
        .map(Some)
        .map_err(|e| prep_msg(format!("TOTP 密钥无效：{e}")))
}

fn parse_key_method(
    key_text: &str,
    passphrase: Option<&str>,
    credential_id: &str,
) -> Result<AuthMethod, PrepError> {
    match lilac_ssh::parse_private_key(key_text, passphrase) {
        Ok(key) => Ok(AuthMethod::PrivateKey {
            key,
            passphrase: passphrase.map(|p| Zeroizing::new(p.to_string())),
        }),
        Err(SshError::PassphraseRequired) | Err(SshError::InvalidPassphrase)
            if passphrase.is_none() =>
        {
            Err(PrepError::PassphraseRequired {
                credential_id: credential_id.to_string(),
            })
        }
        Err(SshError::PassphraseRequired) => Err(PrepError::PassphraseRequired {
            credential_id: credential_id.to_string(),
        }),
        Err(SshError::InvalidPassphrase) => Err(prep_msg("私钥口令不正确，请更新凭据中的口令。")),
        Err(e) => Err(prep_msg(format!("私钥无法解析：{e}"))),
    }
}

/// 构造目标主机的认证方法（非交互部分；缺失信息通过 `PrepError` 请求 UI 弹窗）。
fn build_target_methods(
    store: &Store,
    host: &HostEntry,
    credentials: &[crate::models::CredentialEntry],
    password_override: Option<&str>,
    passphrase_override: Option<&str>,
) -> Result<(Vec<AuthMethod>, String), PrepError> {
    let mut username = host.username.trim().to_string();
    let mut methods: Vec<AuthMethod> = Vec::new();
    match &host.auth {
        HostAuthUi::None => {
            methods.push(AuthMethod::None);
            methods.push(AuthMethod::Agent);
        }
        HostAuthUi::Password => {
            let password = match password_override {
                Some(pw) => Some(Zeroizing::new(pw.to_string())),
                None => store
                    .get_secret("host", &host.id, "password")
                    .map_err(prep_msg)?,
            };
            let Some(password) = password else {
                return Err(PrepError::NeedPassword);
            };
            methods.push(AuthMethod::Password(password.clone()));
            if let Some(totp) = build_totp(store, host)? {
                methods.push(AuthMethod::KeyboardInteractive {
                    password: Some(password),
                    totp: Some(totp),
                });
            }
        }
        HostAuthUi::Credential { credential_id } => {
            let cred = credentials
                .iter()
                .find(|c| &c.id == credential_id)
                .ok_or_else(|| prep_msg("所选凭据不存在，请编辑主机重新选择凭据。"))?;
            if username.is_empty() && !cred.username.trim().is_empty() {
                username = cred.username.trim().to_string();
            }
            match cred.kind {
                crate::models::CredentialKindUi::Password => {
                    let password = store
                        .get_secret("credential", credential_id, "password")
                        .map_err(prep_msg)?
                        .ok_or_else(|| {
                            prep_msg(format!("凭据「{}」中没有保存密码。", cred.name))
                        })?;
                    methods.push(AuthMethod::Password(password.clone()));
                    if let Some(totp) = build_totp(store, host)? {
                        methods.push(AuthMethod::KeyboardInteractive {
                            password: Some(password),
                            totp: Some(totp),
                        });
                    }
                }
                crate::models::CredentialKindUi::Key => {
                    let key_text = store
                        .get_secret("credential", credential_id, "private_key")
                        .map_err(prep_msg)?
                        .filter(|k| !k.trim().is_empty())
                        .ok_or_else(|| {
                            prep_msg(format!("凭据「{}」中没有保存私钥。", cred.name))
                        })?;
                    let stored_pass = store
                        .get_secret("credential", credential_id, "passphrase")
                        .map_err(prep_msg)?
                        .filter(|p| !p.is_empty());
                    let effective_pass = match passphrase_override {
                        Some(pass) => Some(Zeroizing::new(pass.to_string())),
                        None => stored_pass,
                    };
                    methods.push(parse_key_method(
                        key_text.as_str(),
                        effective_pass.as_deref().map(String::as_str),
                        credential_id,
                    )?);
                }
                crate::models::CredentialKindUi::Agent => {
                    methods.push(AuthMethod::Agent);
                }
            }
        }
    }
    if username.is_empty() {
        return Err(prep_msg(
            "未填写用户名，且所选凭据也没有默认用户名；请编辑主机补充用户名。",
        ));
    }
    Ok((methods, username))
}

/// 跳板机认证（不弹窗：只使用保险库中已保存的秘密，失败则回退 none/agent）。
fn build_jump_auth(
    store: &Store,
    hosts: &[HostEntry],
    credentials: &[crate::models::CredentialEntry],
    jump: &HostEntry,
) -> (String, Vec<AuthMethod>) {
    let mut username = jump.username.trim().to_string();
    let mut methods: Vec<AuthMethod> = Vec::new();
    match &jump.auth {
        HostAuthUi::None => {
            methods.push(AuthMethod::None);
            methods.push(AuthMethod::Agent);
        }
        HostAuthUi::Password => {
            if let Ok(Some(pw)) = store.get_secret("host", &jump.id, "password") {
                methods.push(AuthMethod::Password(pw));
            } else {
                methods.push(AuthMethod::None);
                methods.push(AuthMethod::Agent);
            }
        }
        HostAuthUi::Credential { credential_id } => {
            if let Some(cred) = credentials.iter().find(|c| &c.id == credential_id) {
                if username.is_empty() && !cred.username.trim().is_empty() {
                    username = cred.username.trim().to_string();
                }
                match cred.kind {
                    crate::models::CredentialKindUi::Password => {
                        if let Ok(Some(pw)) =
                            store.get_secret("credential", credential_id, "password")
                        {
                            methods.push(AuthMethod::Password(pw));
                        } else {
                            methods.push(AuthMethod::None);
                            methods.push(AuthMethod::Agent);
                        }
                    }
                    crate::models::CredentialKindUi::Key => {
                        let key_text = store
                            .get_secret("credential", credential_id, "private_key")
                            .ok()
                            .flatten();
                        let pass = store
                            .get_secret("credential", credential_id, "passphrase")
                            .ok()
                            .flatten();
                        match key_text {
                            Some(text) => {
                                if let Ok(method) = parse_key_method(
                                    text.as_str(),
                                    pass.as_deref().map(String::as_str),
                                    credential_id,
                                ) {
                                    methods.push(method);
                                } else {
                                    methods.push(AuthMethod::Agent);
                                }
                            }
                            None => methods.push(AuthMethod::Agent),
                        }
                    }
                    crate::models::CredentialKindUi::Agent => methods.push(AuthMethod::Agent),
                }
            } else {
                methods.push(AuthMethod::None);
                methods.push(AuthMethod::Agent);
            }
        }
    }
    if username.is_empty() {
        username = "root".to_string();
    }
    let _ = hosts;
    (username, methods)
}

/// 把 UI 主机模型转换为 `lilac-ssh` 的连接参数。
pub fn prepare_connection(
    data_dir: &Path,
    hosts: &[HostEntry],
    credentials: &[crate::models::CredentialEntry],
    store: &Store,
    host: &HostEntry,
    password_override: Option<&str>,
    passphrase_override: Option<&str>,
) -> Result<PreparedConnection, PrepError> {
    store.check_integrity(false).map_err(prep_msg)?;
    let (methods, username) = build_target_methods(
        store,
        host,
        credentials,
        password_override,
        passphrase_override,
    )?;

    let target = Endpoint::new(host.address.clone(), host.port);
    let mut route = Route::direct(target);
    match &host.route {
        HostRouteUi::Direct => {}
        HostRouteUi::Jump { host_ids } => {
            let mut jumps = Vec::new();
            for id in host_ids {
                let Some(jump) = hosts.iter().find(|h| &h.id == id) else {
                    return Err(prep_msg(
                        "跳板主机不存在（可能已被删除），请编辑主机更新跳板设置。",
                    ));
                };
                let (jump_user, jump_auth) = build_jump_auth(store, hosts, credentials, jump);
                jumps.push(JumpHop {
                    endpoint: Endpoint::new(jump.address.clone(), jump.port),
                    username: jump_user,
                    auth: jump_auth,
                });
            }
            route.jumps = jumps;
        }
        HostRouteUi::Proxy {
            kind,
            host: proxy_host,
            port,
            username,
            has_password,
        } => {
            let password = if *has_password {
                store
                    .get_secret("host", &host.id, "proxy_password")
                    .map_err(prep_msg)?
            } else {
                None
            };
            route.proxy = Some(ProxyConfig {
                kind: match kind {
                    ProxyKindUi::Socks5 => SshProxyKind::Socks5,
                    ProxyKindUi::Http => SshProxyKind::HttpConnect,
                },
                host: proxy_host.clone(),
                port: *port,
                username: username.clone().filter(|u| !u.trim().is_empty()),
                password,
            });
        }
        HostRouteUi::ProxyCommand(cmd) => {
            let cmd = cmd.trim();
            if cmd.is_empty() {
                return Err(prep_msg("ProxyCommand 为空，请编辑主机填写命令。"));
            }
            route.proxy_command = Some(cmd.to_string());
        }
    }

    let mut options = ConnectOptions::default();
    options.keepalive_interval = if host.options.keepalive_secs == 0 {
        None
    } else {
        Some(Duration::from_secs(host.options.keepalive_secs as u64))
    };
    options.legacy_algorithms = host.options.legacy_algorithms;
    options.known_hosts_path = data_dir.join("known_hosts");

    Ok(PreparedConnection {
        route,
        options,
        methods,
        username,
        login_commands: host.options.login_commands.clone(),
    })
}

/// 基于通道的 `Prompts` 实现：把交互请求送到 UI 线程并等待 oneshot 结果。
pub struct ChannelPrompts {
    pub term_id: String,
    pub event_tx: UnboundedSender<UiEvent>,
}

#[async_trait]
impl Prompts for ChannelPrompts {
    async fn confirm_host_key(
        &self,
        host: &str,
        port: u16,
        status: &HostKeyStatus,
    ) -> anyhow::Result<bool> {
        let (key_type, fingerprint, expected) = match status {
            HostKeyStatus::Match { .. } => return Ok(true),
            HostKeyStatus::Unknown {
                fingerprint,
                key_type,
            } => (key_type.clone(), fingerprint.clone(), None),
            HostKeyStatus::Mismatch { expected, actual } => (
                "SSH 主机密钥".to_string(),
                actual.clone(),
                Some(expected.clone()),
            ),
        };
        let (tx, rx) = oneshot::channel();
        self.event_tx
            .send(UiEvent::PromptHostKey {
                host: host.to_string(),
                port,
                key_type,
                fingerprint,
                expected,
                respond: tx,
            })
            .map_err(|_| anyhow::anyhow!("UI 已关闭"))?;
        Ok(rx.await.unwrap_or(false))
    }

    async fn password(&self, prompt: &PasswordPrompt) -> anyhow::Result<Option<Zeroizing<String>>> {
        let (title, field_label) = match prompt.kind {
            lilac_ssh::PasswordPromptKind::Password => ("输入 SSH 密码", "SSH 密码"),
            lilac_ssh::PasswordPromptKind::KeyPassphrase => ("输入私钥口令", "私钥口令"),
        };
        let (tx, rx) = oneshot::channel();
        let subtitle = if prompt.message.trim().is_empty() {
            "服务器要求验证身份；密码不会写入终端回显或日志。".to_string()
        } else {
            prompt.message.clone()
        };
        self.event_tx
            .send(UiEvent::PromptSecret {
                title: title.to_string(),
                subtitle,
                context_label: format!("{}@{}", prompt.username, prompt.host),
                target: format!("{}:{}", prompt.host, prompt.port),
                field_label: field_label.to_string(),
                respond: tx,
            })
            .map_err(|_| anyhow::anyhow!("UI 已关闭"))?;
        let answer = rx.await.unwrap_or(None);
        Ok(answer.filter(|s| !s.is_empty()).map(Zeroizing::new))
    }

    async fn keyboard_interactive(
        &self,
        prompt: &KeyboardInteractivePrompt,
    ) -> anyhow::Result<Vec<String>> {
        let mut answers = Vec::with_capacity(prompt.questions.len());
        for question in &prompt.questions {
            let (tx, rx) = oneshot::channel();
            let subtitle = if prompt.instructions.trim().is_empty() {
                prompt.name.clone()
            } else {
                format!("{} · {}", prompt.name, prompt.instructions)
            };
            self.event_tx
                .send(UiEvent::PromptSecret {
                    title: "身份验证".to_string(),
                    subtitle,
                    context_label: format!("{}@{}", prompt.username, prompt.host),
                    target: question.prompt.clone(),
                    field_label: "应答".to_string(),
                    respond: tx,
                })
                .map_err(|_| anyhow::anyhow!("UI 已关闭"))?;
            match rx.await.unwrap_or(None) {
                Some(answer) => answers.push(answer),
                None => return Ok(Vec::new()),
            }
        }
        Ok(answers)
    }
}

/// 把 `lilac-ssh` 错误转换为面向用户的中文提示。
pub fn describe_ssh_error(err: &SshError) -> String {
    match err {
        SshError::HostKeyRejected { host, port, .. } => {
            format!("已拒绝 {host}:{port} 的主机密钥，连接中止。")
        }
        SshError::AuthenticationFailed { username, host, .. } => {
            format!("认证失败：{username}@{host} 的用户名、密码或凭据不正确。")
        }
        SshError::Tcp { host, port, source } => {
            format!("无法连接到 {host}:{port}：{source}")
        }
        SshError::ConnectTimeout { host, port, .. } => {
            format!("连接 {host}:{port} 超时，请检查网络或代理设置。")
        }
        SshError::Proxy(e) => format!("代理握手失败：{e}"),
        SshError::ProxyCommand(msg) => format!("ProxyCommand 执行失败：{msg}"),
        SshError::PassphraseRequired => "私钥已加密，需要提供口令。".into(),
        SshError::InvalidPassphrase => "私钥口令不正确。".into(),
        SshError::Key(msg) => format!("私钥错误：{msg}"),
        SshError::KnownHosts(msg) => format!("known_hosts 错误：{msg}"),
        SshError::Totp(msg) => format!("TOTP 错误：{msg}"),
        SshError::Agent(msg) => format!("SSH Agent 错误：{msg}"),
        SshError::Prompt(msg) => format!("认证交互失败：{msg}"),
        SshError::InvalidRoute(msg) => format!("连接路线无效：{msg}"),
        other => format!("SSH 错误：{other}"),
    }
}

/// 延迟探测间隔：每 3 秒发一次 keepalive ping（首次在连接建立后立即测）。
pub const LATENCY_PING_INTERVAL: Duration = Duration::from_secs(3);
/// 单次 ping 的应答超时。
pub const LATENCY_PING_TIMEOUT: Duration = Duration::from_secs(3);

/// `Duration` 转毫秒显示值：封顶 u32，且至少 1（本机/局域网亚毫秒往返显示为 1ms）。
pub fn duration_to_ms(d: Duration) -> u32 {
    (d.as_millis() as u64).clamp(1, u64::from(u32::MAX)) as u32
}

/// 周期性测量 SSH 连接 RTT 并通过回调上报（终端与 SFTP 共用）。
///
/// 立即测一次，之后每 [`LATENCY_PING_INTERVAL`] 测一次；失败上报 `None`。
/// 回调返回 `false` 表示接收端已关闭（如 SFTP 标签页已销毁），立即停止；
/// 连接关闭后上报一次 `None` 并退出。返回的 `JoinHandle` 可 abort。
pub fn spawn_latency_reporter<C>(
    conn: Arc<Connection>,
    mut on_result: C,
) -> tokio::task::JoinHandle<()>
where
    C: FnMut(Option<u32>) -> bool + Send + 'static,
{
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(LATENCY_PING_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if conn.is_closed() {
                let _ = on_result(None);
                break;
            }
            match conn.ping_rtt(LATENCY_PING_TIMEOUT).await {
                Ok(rtt) => {
                    if !on_result(Some(duration_to_ms(rtt))) {
                        break;
                    }
                }
                Err(_) => {
                    if !on_result(None) {
                        break;
                    }
                    if conn.is_closed() {
                        break;
                    }
                }
            }
        }
    })
}

fn forward_spec(rule: &ForwardRuleUi) -> ForwardSpec {
    ForwardSpec {
        id: rule.id.clone(),
        name: rule.name.clone(),
        kind: match rule.kind {
            ForwardKindUi::Local => SshForwardKind::Local,
            ForwardKindUi::Remote => SshForwardKind::Remote,
            ForwardKindUi::Dynamic => SshForwardKind::Dynamic,
        },
        bind_host: rule.bind_host.clone(),
        bind_port: rule.bind_port,
        target_host: rule.target_host.clone(),
        target_port: rule.target_port,
    }
}

/// 本会话内的端口转发对账器：按期望规则集启停转发，状态经
/// `UiEvent::ForwardState` 回报给侧栏卡片。规则变化（字段不同）按停旧起新处理。
#[derive(Default)]
struct ForwardManager {
    active: HashMap<String, (ForwardSpec, ForwardHandle)>,
}

impl ForwardManager {
    fn report(
        event_tx: &UnboundedSender<UiEvent>,
        term_id: &str,
        rule_id: &str,
        running: bool,
        error: Option<String>,
    ) {
        let _ = event_tx.send(UiEvent::ForwardState {
            term_id: term_id.to_string(),
            rule_id: rule_id.to_string(),
            running,
            error,
        });
    }

    async fn reconcile(
        &mut self,
        conn: &Arc<Connection>,
        event_tx: &UnboundedSender<UiEvent>,
        term_id: &str,
        rules: &[ForwardRuleUi],
    ) {
        let desired: HashMap<String, ForwardSpec> = rules
            .iter()
            .filter(|r| r.enabled)
            .map(|r| (r.id.clone(), forward_spec(r)))
            .collect();

        // 停止已移除或已变更的规则。
        let stale: Vec<String> = self
            .active
            .iter()
            .filter(|(id, (spec, _))| desired.get(*id) != Some(spec))
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            if let Some((_, handle)) = self.active.remove(&id) {
                handle.stop(conn).await;
                Self::report(event_tx, term_id, &id, false, None);
            }
        }

        // 启动新增规则；单条失败只回报该规则的错误状态，不影响其余规则与会话。
        for (id, spec) in &desired {
            if self.active.contains_key(id) {
                continue;
            }
            match start_forward(conn.clone(), spec.clone()).await {
                Ok(handle) => {
                    Self::report(event_tx, term_id, id, true, None);
                    self.active.insert(id.clone(), (spec.clone(), handle));
                }
                Err(err) => {
                    Self::report(
                        event_tx,
                        term_id,
                        id,
                        false,
                        Some(format!(
                            "「{}」启动失败：{}",
                            spec.name,
                            describe_ssh_error(&err)
                        )),
                    );
                }
            }
        }
    }

    async fn stop_all(
        &mut self,
        conn: &Connection,
        event_tx: &UnboundedSender<UiEvent>,
        term_id: &str,
    ) {
        for (id, (_, handle)) in std::mem::take(&mut self.active) {
            handle.stop(conn).await;
            Self::report(event_tx, term_id, &id, false, None);
        }
    }
}

/// 在 Tokio 任务中执行完整会话：连接 → 认证 → 打开 shell → 读写循环。
#[allow(clippy::too_many_arguments)]
pub async fn run_ssh_session(
    term_id: String,
    prepared: PreparedConnection,
    event_tx: UnboundedSender<UiEvent>,
    engine: SharedEngine,
    mut command_rx: UnboundedReceiver<SessionCommand>,
    initial_cols: u16,
    initial_rows: u16,
    initial_forwards: Vec<ForwardRuleUi>,
) {
    let send_status = |status: TerminalStatus| {
        let _ = event_tx.send(UiEvent::Status {
            term_id: term_id.clone(),
            status,
        });
    };
    let finish = |status: TerminalStatus| {
        let _ = event_tx.send(UiEvent::Finished {
            term_id: term_id.clone(),
            status,
        });
    };

    send_status(TerminalStatus::Connecting);
    let prompts: Arc<dyn Prompts> = Arc::new(ChannelPrompts {
        term_id: term_id.clone(),
        event_tx: event_tx.clone(),
    });

    let mut conn =
        match Connection::connect(prepared.route, prepared.options, prompts.clone()).await {
            Ok(conn) => conn,
            Err(err) => {
                finish(TerminalStatus::Failed(describe_ssh_error(&err)));
                return;
            }
        };

    send_status(TerminalStatus::Authenticating);
    match conn
        .authenticate(&prepared.username, &prepared.methods, prompts.clone())
        .await
    {
        Ok(outcome) if outcome.is_success() => {}
        Ok(outcome) => {
            let methods = if outcome.remaining_methods.is_empty() {
                String::new()
            } else {
                format!("（服务器允许：{}）", outcome.remaining_methods.join(", "))
            };
            let _ = conn.disconnect().await;
            finish(TerminalStatus::Failed(format!(
                "认证失败：用户名、密码或凭据被服务器拒绝。{methods}"
            )));
            return;
        }
        Err(err) => {
            let _ = conn.disconnect().await;
            finish(TerminalStatus::Failed(describe_ssh_error(&err)));
            return;
        }
    }

    // 认证完成后连接放入 Arc：shell 读写 loop 与延迟探测任务共用同一连接。
    let conn = Arc::new(conn);

    send_status(TerminalStatus::Connecting);
    let mut shell = match conn.open_shell(initial_cols, initial_rows, None).await {
        Ok(shell) => shell,
        Err(err) => {
            let _ = conn.disconnect().await;
            finish(TerminalStatus::Failed(describe_ssh_error(&err)));
            return;
        }
    };

    send_status(TerminalStatus::Connected);

    // 状态栏/终端头部的延迟显示：周期 keepalive RTT 探测（回填 latency_ms）。
    let latency_handle = spawn_latency_reporter(conn.clone(), {
        let event_tx = event_tx.clone();
        let term_id = term_id.clone();
        move |latency_ms| {
            event_tx
                .send(UiEvent::Latency {
                    term_id: term_id.clone(),
                    latency_ms,
                })
                .is_ok()
        }
    });

    // 端口转发：连接建立后按初始规则集启动，后续由 SetForwards 命令对账。
    let mut forward_manager = ForwardManager::default();
    forward_manager
        .reconcile(&conn, &event_tx, &term_id, &initial_forwards)
        .await;

    for command in &prepared.login_commands {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut line = trimmed.to_string();
        if !line.ends_with('\n') {
            line.push('\n');
        }
        let _ = shell.write(line.as_bytes()).await;
    }

    let mut failure: Option<String> = None;
    loop {
        tokio::select! {
            command = command_rx.recv() => {
                match command {
                    Some(SessionCommand::Write(bytes)) => {
                        if let Err(err) = shell.write(&bytes).await {
                            failure = Some(describe_ssh_error(&err));
                            break;
                        }
                    }
                    Some(SessionCommand::Resize(cols, rows)) => {
                        let _ = shell.resize(cols.max(2), rows.max(1), None).await;
                    }
                    Some(SessionCommand::SetForwards(rules)) => {
                        forward_manager.reconcile(&conn, &event_tx, &term_id, &rules).await;
                    }
                    Some(SessionCommand::Close) | None => {
                        let _ = shell.close().await;
                        break;
                    }
                }
            }
            read = shell.read() => {
                match read {
                    Ok(Some(data)) => {
                        if !data.is_empty() {
                            {
                                let mut guard = engine.lock().unwrap_or_else(|p| p.into_inner());
                                guard.feed(&data);
                            }
                            let _ = event_tx.send(UiEvent::Output { term_id: term_id.clone() });
                        }
                    }
                    Ok(None) => {
                        break;
                    }
                    Err(err) => {
                        failure = Some(describe_ssh_error(&err));
                        break;
                    }
                }
            }
        }
    }

    latency_handle.abort();
    forward_manager.stop_all(&conn, &event_tx, &term_id).await;
    let _ = shell.close().await;
    let _ = conn.disconnect().await;
    match failure {
        Some(message) => finish(TerminalStatus::Failed(message)),
        None => finish(TerminalStatus::Closed),
    }
}

#[cfg(test)]
mod tests {
    use super::{LATENCY_PING_INTERVAL, LATENCY_PING_TIMEOUT, duration_to_ms};
    use std::time::Duration;

    #[test]
    fn duration_to_ms_clamps_and_floors() {
        assert_eq!(duration_to_ms(Duration::ZERO), 1);
        assert_eq!(duration_to_ms(Duration::from_micros(500)), 1);
        assert_eq!(duration_to_ms(Duration::from_millis(42)), 42);
        assert_eq!(duration_to_ms(Duration::from_secs(3600)), 3_600_000);
        assert_eq!(
            duration_to_ms(Duration::from_secs(u64::MAX / 1000)),
            u32::MAX
        );
        assert_eq!(LATENCY_PING_TIMEOUT, Duration::from_secs(3));
        assert!(LATENCY_PING_INTERVAL >= LATENCY_PING_TIMEOUT);
    }
}
