//! SSH connection establishment, host-key verification, channels and sessions.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use russh::client::Msg as ClientMsg;
use russh::{Channel, ChannelMsg, Disconnect};
use tokio::net::TcpStream;

use crate::auth::{AuthMethod, AuthOutcome, authenticate_handle};
use crate::error::{Result, SshError};
use crate::known_hosts::{KnownHosts, fingerprint_public_key};
use crate::log::{ConnectionInfo, HostKeyInfo, LogEvent, LogSink, NegotiatedAlgorithms};
use crate::options::ConnectOptions;
use crate::prompts::{HostKeyStatus, Prompts};
use crate::proxy::{BoxStream, proxy_handshake, spawn_proxy_command};
use crate::route::{Endpoint, Route};

#[derive(Clone)]
struct SharedState {
    known_hosts: Arc<Mutex<KnownHosts>>,
    known_hosts_path: PathBuf,
    prompts: Arc<dyn Prompts>,
    log: Arc<LogSink>,
    info: Arc<Mutex<ConnectionInfo>>,
}

struct ClientHandler {
    host: String,
    port: u16,
    shared: SharedState,
    record_info: bool,
}

impl ClientHandler {
    fn record_host_key(&self, key_type: &str, fingerprint: &str) {
        if self.record_info
            && let Ok(mut info) = self.shared.info.lock()
        {
            info.host_key = Some(HostKeyInfo {
                key_type: key_type.to_string(),
                fingerprint: fingerprint.to_string(),
            });
        }
    }
}

fn compression_label(compression: &russh::compression::Compression) -> String {
    match format!("{compression:?}").as_str() {
        "None" => "none".into(),
        "Zlib" => "zlib".into(),
        "ZlibOpenSSH" => "zlib@openssh.com".into(),
        other => other.to_string(),
    }
}

impl russh::client::Handler for ClientHandler {
    type Error = SshError;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let key = server_public_key.public_key();
        let key_type = key.algorithm().as_str().to_string();
        let fingerprint = fingerprint_public_key(&key);
        let status = {
            let known = self
                .shared
                .known_hosts
                .lock()
                .map_err(|_| SshError::KnownHosts("known_hosts lock poisoned".into()))?;
            known.verify(&self.host, self.port, &key)
        };
        let status_label = match &status {
            HostKeyStatus::Match { .. } => "match",
            HostKeyStatus::Mismatch { .. } => "mismatch",
            HostKeyStatus::Unknown { .. } => "unknown",
        };
        self.shared.log.push(LogEvent::HostKey {
            host: self.host.clone(),
            port: self.port,
            key_type: key_type.clone(),
            fingerprint: fingerprint.clone(),
            status: status_label.to_string(),
        });
        match &status {
            HostKeyStatus::Match { .. } => {
                self.record_host_key(&key_type, &fingerprint);
                Ok(true)
            }
            HostKeyStatus::Unknown { .. } | HostKeyStatus::Mismatch { .. } => {
                let accepted = self
                    .shared
                    .prompts
                    .confirm_host_key(&self.host, self.port, &status)
                    .await
                    .map_err(|e| SshError::Prompt(e.to_string()))?;
                if accepted {
                    {
                        let mut known = self.shared.known_hosts.lock().map_err(|_| {
                            SshError::KnownHosts("known_hosts lock poisoned".into())
                        })?;
                        known.learn(&self.host, self.port, &key)?;
                        if !self.shared.known_hosts_path.as_os_str().is_empty() {
                            known.save(&self.shared.known_hosts_path)?;
                        }
                    }
                    self.shared.log.push(LogEvent::HostKey {
                        host: self.host.clone(),
                        port: self.port,
                        key_type: key_type.clone(),
                        fingerprint: fingerprint.clone(),
                        status: "accepted".to_string(),
                    });
                    self.shared.log.push(LogEvent::Info {
                        message: format!(
                            "learned host key {key_type} {fingerprint} for {}:{}",
                            self.host, self.port
                        ),
                    });
                    self.record_host_key(&key_type, &fingerprint);
                    Ok(true)
                } else {
                    self.shared.log.push(LogEvent::HostKey {
                        host: self.host.clone(),
                        port: self.port,
                        key_type: key_type.clone(),
                        fingerprint: fingerprint.clone(),
                        status: "rejected".to_string(),
                    });
                    self.shared.log.push(LogEvent::HostKeyRejected {
                        host: self.host.clone(),
                        port: self.port,
                        key_type,
                        fingerprint: fingerprint.clone(),
                    });
                    let reason = match &status {
                        HostKeyStatus::Mismatch { expected, actual } => format!(
                            "host key changed (expected {expected}, got {actual}) and was not confirmed"
                        ),
                        _ => "unknown host key was not confirmed".to_string(),
                    };
                    Err(SshError::HostKeyRejected {
                        host: self.host.clone(),
                        port: self.port,
                        fingerprint,
                        reason,
                    })
                }
            }
        }
    }

    async fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        names: &russh::Names,
        session: &mut russh::client::Session,
    ) -> std::result::Result<(), Self::Error> {
        let version = String::from_utf8_lossy(session.remote_sshid())
            .trim()
            .to_string();
        let algorithms = NegotiatedAlgorithms {
            kex: names.kex.as_ref().to_string(),
            host_key: names.key.to_string(),
            cipher_client_to_server: names.client_cipher.as_ref().to_string(),
            cipher_server_to_client: names.server_cipher.as_ref().to_string(),
            mac_client_to_server: names.client_mac.as_ref().to_string(),
            mac_server_to_client: names.server_mac.as_ref().to_string(),
            compression_client_to_server: compression_label(&names.client_compression),
            compression_server_to_client: compression_label(&names.server_compression),
        };
        self.shared.log.push(LogEvent::ServerVersion {
            host: self.host.clone(),
            port: self.port,
            version: version.clone(),
        });
        self.shared.log.push(LogEvent::Algorithms {
            host: self.host.clone(),
            port: self.port,
            algorithms: algorithms.clone(),
        });
        if self.record_info
            && let Ok(mut info) = self.shared.info.lock()
        {
            info.server_version = Some(version);
            info.algorithms = Some(algorithms);
        }
        Ok(())
    }
}

async fn tcp_connect(host: &str, port: u16, timeout: std::time::Duration) -> Result<TcpStream> {
    let bare = host.trim().trim_matches(|c| c == '[' || c == ']');
    if bare.is_empty() {
        return Err(SshError::InvalidRoute("empty host".into()));
    }
    match tokio::time::timeout(timeout, TcpStream::connect((bare, port))).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(source)) => Err(SshError::Tcp {
            host: host.to_string(),
            port,
            source,
        }),
        Err(_) => Err(SshError::ConnectTimeout {
            host: host.to_string(),
            port,
            timeout,
        }),
    }
}

async fn establish_first_stream(
    first_hop: &Endpoint,
    route: &Route,
    opts: &ConnectOptions,
    log: &LogSink,
) -> Result<BoxStream> {
    if let Some(proxy) = &route.proxy {
        log.push(LogEvent::RouteStep {
            step: "proxy".into(),
            detail: format!(
                "{} {}:{} -> {}",
                proxy.kind.as_str(),
                proxy.host,
                proxy.port,
                first_hop
            ),
        });
        log.push(LogEvent::TcpConnecting {
            host: proxy.host.clone(),
            port: proxy.port,
        });
        let tcp = tcp_connect(&proxy.host, proxy.port, opts.connect_timeout).await?;
        if opts.nodelay {
            let _ = tcp.set_nodelay(true);
        }
        log.push(LogEvent::TcpConnected {
            host: proxy.host.clone(),
            port: proxy.port,
        });
        log.push(LogEvent::ProxyConnecting {
            kind: proxy.kind.as_str().to_string(),
            host: proxy.host.clone(),
            port: proxy.port,
            target_host: first_hop.host.clone(),
            target_port: first_hop.port,
        });
        let mut stream = BoxStream::new(tcp);
        proxy_handshake(&mut stream, proxy, first_hop, opts.connect_timeout).await?;
        log.push(LogEvent::ProxyConnected {
            kind: proxy.kind.as_str().to_string(),
            host: proxy.host.clone(),
            port: proxy.port,
        });
        return Ok(stream);
    }
    if let Some(command) = &route.proxy_command {
        if command.trim().is_empty() {
            return Err(SshError::InvalidRoute("ProxyCommand is empty".to_string()));
        }
        log.push(LogEvent::RouteStep {
            step: "proxy_command".into(),
            detail: format!("ProxyCommand -> {first_hop}"),
        });
        log.push(LogEvent::ProxyCommandStarted {
            command: command.clone(),
        });
        return spawn_proxy_command(command).await;
    }
    log.push(LogEvent::RouteStep {
        step: "direct".into(),
        detail: format!("TCP -> {first_hop}"),
    });
    log.push(LogEvent::TcpConnecting {
        host: first_hop.host.clone(),
        port: first_hop.port,
    });
    let tcp = tcp_connect(&first_hop.host, first_hop.port, opts.connect_timeout).await?;
    if opts.nodelay {
        let _ = tcp.set_nodelay(true);
    }
    log.push(LogEvent::TcpConnected {
        host: first_hop.host.clone(),
        port: first_hop.port,
    });
    Ok(BoxStream::new(tcp))
}

/// An authenticated SSH connection to a route target.
pub struct Connection {
    handle: russh::client::Handle<ClientHandler>,
    jump_handles: Vec<russh::client::Handle<ClientHandler>>,
    route: Route,
    log: Arc<LogSink>,
    info: Arc<Mutex<ConnectionInfo>>,
    terminal_type: String,
    known_hosts: Arc<Mutex<KnownHosts>>,
    known_hosts_path: PathBuf,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("route", &self.route)
            .field("closed", &self.handle.is_closed())
            .field("jumps", &self.jump_handles.len())
            .finish()
    }
}

impl Connection {
    /// Establish the transport, verify host keys (jumps and target), and
    /// authenticate all jump hosts. The target itself is not authenticated yet;
    /// call [`Connection::authenticate`] next.
    pub async fn connect(
        route: Route,
        opts: ConnectOptions,
        prompts: Arc<dyn Prompts>,
    ) -> Result<Self> {
        if route.proxy.is_some() && route.proxy_command.is_some() {
            return Err(SshError::InvalidRoute(
                "proxy and proxy_command are mutually exclusive".into(),
            ));
        }
        if route.target.normalized_host().is_empty() {
            return Err(SshError::InvalidRoute("target host is empty".into()));
        }
        for (index, hop) in route.jumps.iter().enumerate() {
            if hop.endpoint.normalized_host().is_empty() {
                return Err(SshError::InvalidRoute(format!(
                    "jump host {index} host is empty"
                )));
            }
        }
        let known = KnownHosts::load(&opts.known_hosts_path)?;
        let known_hosts = Arc::new(Mutex::new(known));
        let log = Arc::new(LogSink::new());
        let info = Arc::new(Mutex::new(ConnectionInfo::default()));
        let shared = SharedState {
            known_hosts: known_hosts.clone(),
            known_hosts_path: opts.known_hosts_path.clone(),
            prompts: prompts.clone(),
            log: log.clone(),
            info: info.clone(),
        };
        let config = Arc::new(opts.client_config());
        let first_hop = route.first_hop().clone();
        let mut stream = establish_first_stream(&first_hop, &route, &opts, &log).await?;
        let mut jump_handles = Vec::with_capacity(route.jumps.len());

        for (index, hop) in route.jumps.iter().enumerate() {
            log.push(LogEvent::JumpConnecting {
                index,
                host: hop.endpoint.host.clone(),
                port: hop.endpoint.port,
                username: hop.username.clone(),
            });
            let handler = ClientHandler {
                host: hop.endpoint.host.clone(),
                port: hop.endpoint.port,
                shared: shared.clone(),
                record_info: false,
            };
            let mut handle = russh::client::connect_stream(config.clone(), stream, handler).await?;
            let outcome = authenticate_handle(
                &mut handle,
                &hop.endpoint.host,
                hop.endpoint.port,
                &hop.username,
                &hop.auth,
                &prompts,
                &log,
            )
            .await?;
            if !outcome.success {
                let _ = handle
                    .disconnect(Disconnect::ByApplication, "authentication failed", "en")
                    .await;
                return Err(SshError::AuthenticationFailed {
                    host: hop.endpoint.host.clone(),
                    port: hop.endpoint.port,
                    username: hop.username.clone(),
                    attempts: outcome.attempts,
                    remaining_methods: outcome.remaining_methods,
                });
            }
            log.push(LogEvent::JumpConnected {
                index,
                host: hop.endpoint.host.clone(),
                port: hop.endpoint.port,
                username: hop.username.clone(),
            });
            let next_endpoint = route
                .jumps
                .get(index + 1)
                .map(|next| &next.endpoint)
                .unwrap_or(&route.target);
            log.push(LogEvent::RouteStep {
                step: "direct_tcpip".into(),
                detail: format!("jump {} -> {}", hop.endpoint, next_endpoint),
            });
            let channel = handle
                .channel_open_direct_tcpip(
                    next_endpoint.normalized_host().to_string(),
                    u32::from(next_endpoint.port),
                    "127.0.0.1",
                    0,
                )
                .await
                .map_err(|e| {
                    SshError::RequestDenied(format!(
                        "jump {} could not open direct-tcpip channel to {}: {e}",
                        hop.endpoint, next_endpoint
                    ))
                })?;
            jump_handles.push(handle);
            stream = BoxStream::new(channel.into_stream());
        }

        let target_handler = ClientHandler {
            host: route.target.host.clone(),
            port: route.target.port,
            shared,
            record_info: true,
        };
        let handle = russh::client::connect_stream(config, stream, target_handler).await?;
        log.push(LogEvent::RouteStep {
            step: "connected".into(),
            detail: format!("connected to {}", route.target),
        });

        Ok(Self {
            handle,
            jump_handles,
            route,
            log,
            info,
            terminal_type: opts.terminal_type.clone(),
            known_hosts,
            known_hosts_path: opts.known_hosts_path,
        })
    }

    /// Authenticate the target connection using `methods` in order.
    ///
    /// Returns `Ok(AuthOutcome { success: false, .. })` when every method was
    /// rejected by the server; protocol/prompt failures return `Err`.
    pub async fn authenticate(
        &mut self,
        username: &str,
        methods: &[AuthMethod],
        prompts: Arc<dyn Prompts>,
    ) -> Result<AuthOutcome> {
        authenticate_handle(
            &mut self.handle,
            &self.route.target.host,
            self.route.target.port,
            username,
            methods,
            &prompts,
            &self.log,
        )
        .await
    }

    /// Open a session channel, request a PTY and start a shell.
    pub async fn open_shell(
        &self,
        cols: u16,
        rows: u16,
        pixel: Option<(u16, u16)>,
    ) -> Result<ShellSession> {
        let mut channel = self.handle.channel_open_session().await?;
        let (pix_width, pix_height) = pixel.unwrap_or((0, 0));
        channel
            .request_pty(
                true,
                &self.terminal_type,
                u32::from(cols),
                u32::from(rows),
                u32::from(pix_width),
                u32::from(pix_height),
                &[],
            )
            .await?;
        let mut pending = VecDeque::new();
        wait_for_success(&mut channel, &mut pending, "PTY request rejected").await?;
        channel.request_shell(true).await?;
        wait_for_success(&mut channel, &mut pending, "shell request rejected").await?;
        Ok(ShellSession {
            channel,
            pending,
            closed: false,
            exit_status: None,
            exit_signal: None,
        })
    }

    /// Execute a command on a new session channel and collect its output.
    pub async fn execute(&self, command: &str) -> Result<ExecOutput> {
        let mut channel = self.handle.channel_open_session().await?;
        channel.exec(true, command.as_bytes().to_vec()).await?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_status = None;
        let mut signal = None;
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => {}
                Some(ChannelMsg::Failure) => {
                    let _ = channel.close().await;
                    return Err(SshError::RequestDenied(
                        "exec request rejected by server".into(),
                    ));
                }
                Some(ChannelMsg::OpenFailure(reason)) => {
                    return Err(SshError::RequestDenied(format!(
                        "channel open failure: {reason:?}"
                    )));
                }
                Some(ChannelMsg::Data { data }) => {
                    stdout.extend_from_slice(&data);
                }
                Some(ChannelMsg::ExtendedData { data, ext }) => {
                    if ext == 1 {
                        stderr.extend_from_slice(&data);
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status: code }) => {
                    exit_status = Some(code);
                }
                Some(ChannelMsg::ExitSignal {
                    signal_name,
                    error_message,
                    ..
                }) => {
                    signal = Some(if error_message.is_empty() {
                        format!("{signal_name:?}")
                    } else {
                        format!("{signal_name:?}: {error_message}")
                    });
                }
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) => break,
                Some(_) => {}
                None => break,
            }
        }
        let _ = channel.close().await;
        Ok(ExecOutput {
            exit_status,
            stdout,
            stderr,
            signal,
        })
    }

    /// Open a session channel and request the `sftp` subsystem.
    ///
    /// The returned channel can be turned into a stream with
    /// `channel.into_stream()` and passed to `lilac-sftp`.
    pub async fn open_sftp(&self) -> Result<Channel<ClientMsg>> {
        let mut channel = self.handle.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        let mut pending = VecDeque::new();
        wait_for_success(
            &mut channel,
            &mut pending,
            "sftp subsystem request rejected",
        )
        .await?;
        Ok(channel)
    }

    /// Whether the underlying SSH session has closed.
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// Measure a keepalive round trip to the peer (`keepalive@openssh.com`
    /// global request with want-reply, via russh `send_ping`).
    ///
    /// Both a success and a failure reply count as a reply (OpenSSH answers
    /// keepalive requests with REQUEST_FAILURE, russh resolves the ping wait
    /// either way), so the returned duration is a true network RTT.
    /// `Err(PingTimeout)` means no reply arrived within `timeout`;
    /// a closed connection is reported immediately as `ChannelClosed`
    /// (russh's `send_ping` alone would resolve `Ok` when the reply channel
    /// is dropped on disconnect, so `is_closed` is checked on both sides).
    pub async fn ping_rtt(&self, timeout: std::time::Duration) -> Result<std::time::Duration> {
        if self.handle.is_closed() {
            return Err(SshError::ChannelClosed("connection is closed".to_string()));
        }
        let start = std::time::Instant::now();
        match tokio::time::timeout(timeout, self.handle.send_ping()).await {
            Ok(Ok(())) => {
                if self.handle.is_closed() {
                    Err(SshError::ChannelClosed(
                        "connection closed while waiting for ping reply".to_string(),
                    ))
                } else {
                    Ok(start.elapsed())
                }
            }
            Ok(Err(err)) => Err(SshError::Russh(err)),
            Err(_) => Err(SshError::PingTimeout(timeout)),
        }
    }

    /// Disconnect the target and any jump hosts.
    pub async fn disconnect(&self) -> Result<()> {
        let mut result = Ok(());
        if !self.handle.is_closed()
            && let Err(e) = self
                .handle
                .disconnect(Disconnect::ByApplication, "", "en")
                .await
        {
            result = Err(SshError::Russh(e));
        }
        for jump in &self.jump_handles {
            if !jump.is_closed() {
                let _ = jump.disconnect(Disconnect::ByApplication, "", "en").await;
            }
        }
        result
    }

    /// Connection route.
    pub fn route(&self) -> &Route {
        &self.route
    }

    /// Structured log events collected so far (no secrets).
    pub fn log(&self) -> Vec<LogEvent> {
        self.log.snapshot()
    }

    /// Negotiated connection info collected during the handshake.
    pub fn info(&self) -> ConnectionInfo {
        self.info
            .lock()
            .map(|info| info.clone())
            .unwrap_or_default()
    }

    /// Remote SSH server version string, if the handshake completed.
    pub fn server_version(&self) -> Option<String> {
        self.info().server_version
    }

    /// Negotiated SSH algorithms, if the handshake completed.
    pub fn algorithms(&self) -> Option<NegotiatedAlgorithms> {
        self.info().algorithms
    }

    /// Lilac's known-hosts store (shared with the connection handlers).
    pub fn known_hosts(&self) -> Arc<Mutex<KnownHosts>> {
        self.known_hosts.clone()
    }

    /// Path where learned host keys are persisted.
    pub fn known_hosts_path(&self) -> &std::path::Path {
        &self.known_hosts_path
    }
}

async fn wait_for_success(
    channel: &mut Channel<ClientMsg>,
    pending: &mut VecDeque<ChannelMsg>,
    denied_message: &str,
) -> Result<()> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => {
                return Err(SshError::RequestDenied(denied_message.to_string()));
            }
            Some(other) => pending.push_back(other),
            None => {
                return Err(SshError::ChannelClosed(
                    "connection closed before request reply".into(),
                ));
            }
        }
    }
}

/// Result of running a command via [`Connection::execute`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    /// Process exit status if the server reported one.
    pub exit_status: Option<u32>,
    /// Standard output bytes.
    pub stdout: Vec<u8>,
    /// Standard error bytes.
    pub stderr: Vec<u8>,
    /// Exit signal description if the process was killed by a signal.
    pub signal: Option<String>,
}

impl ExecOutput {
    /// Whether the command exited with status 0.
    pub fn success(&self) -> bool {
        self.exit_status == Some(0)
    }
}

/// Interactive PTY shell session.
pub struct ShellSession {
    channel: Channel<ClientMsg>,
    pending: VecDeque<ChannelMsg>,
    closed: bool,
    exit_status: Option<u32>,
    exit_signal: Option<String>,
}

impl std::fmt::Debug for ShellSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellSession")
            .field("closed", &self.closed)
            .field("exit_status", &self.exit_status)
            .finish()
    }
}

impl ShellSession {
    /// Write bytes to the shell's stdin.
    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        if self.closed {
            return Err(SshError::ChannelClosed("shell session is closed".into()));
        }
        if data.is_empty() {
            return Ok(());
        }
        if let Err(e) = self.channel.data_bytes(data.to_vec()).await {
            self.closed = true;
            return Err(SshError::Russh(e));
        }
        Ok(())
    }

    /// Read the next chunk of terminal output. Returns `Ok(None)` when the
    /// shell has closed (EOF/close/channel gone).
    pub async fn read(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(msg) = self.pending.pop_front() {
                match msg {
                    ChannelMsg::Data { data } => return Ok(Some(data.to_vec())),
                    ChannelMsg::ExtendedData { data, .. } => return Ok(Some(data.to_vec())),
                    ChannelMsg::ExitStatus { exit_status } => {
                        self.exit_status = Some(exit_status);
                    }
                    ChannelMsg::ExitSignal {
                        signal_name,
                        error_message,
                        ..
                    } => {
                        self.exit_signal = Some(if error_message.is_empty() {
                            format!("{signal_name:?}")
                        } else {
                            format!("{signal_name:?}: {error_message}")
                        });
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => {
                        self.closed = true;
                        return Ok(None);
                    }
                    _ => {}
                }
                continue;
            }
            if self.closed {
                return Ok(None);
            }
            match self.channel.wait().await {
                Some(ChannelMsg::Data { data }) => return Ok(Some(data.to_vec())),
                Some(ChannelMsg::ExtendedData { data, .. }) => return Ok(Some(data.to_vec())),
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    self.exit_status = Some(exit_status);
                }
                Some(ChannelMsg::ExitSignal {
                    signal_name,
                    error_message,
                    ..
                }) => {
                    self.exit_signal = Some(if error_message.is_empty() {
                        format!("{signal_name:?}")
                    } else {
                        format!("{signal_name:?}: {error_message}")
                    });
                }
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) => {
                    self.closed = true;
                    return Ok(None);
                }
                Some(_) => {}
                None => {
                    self.closed = true;
                    return Ok(None);
                }
            }
        }
    }

    /// Notify the server of a terminal window size change.
    pub async fn resize(&mut self, cols: u16, rows: u16, pixel: Option<(u16, u16)>) -> Result<()> {
        if self.closed {
            return Err(SshError::ChannelClosed("shell session is closed".into()));
        }
        let (pix_width, pix_height) = pixel.unwrap_or((0, 0));
        self.channel
            .window_change(
                u32::from(cols),
                u32::from(rows),
                u32::from(pix_width),
                u32::from(pix_height),
            )
            .await?;
        Ok(())
    }

    /// Close the shell channel. Idempotent.
    pub async fn close(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        let _ = self.channel.eof().await;
        let _ = self.channel.close().await;
        self.closed = true;
        Ok(())
    }

    /// Whether the session is closed.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Exit status if the server reported one.
    pub fn exit_status(&self) -> Option<u32> {
        self.exit_status
    }

    /// Exit signal description if the process was killed by a signal.
    pub fn exit_signal(&self) -> Option<&str> {
        self.exit_signal.as_deref()
    }

    /// Drain remaining output until the shell closes and return the exit
    /// status (if reported).
    pub async fn wait_exit(&mut self) -> Result<Option<u32>> {
        while self.read().await?.is_some() {}
        Ok(self.exit_status)
    }
}
