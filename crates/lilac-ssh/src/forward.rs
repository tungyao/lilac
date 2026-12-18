//! Port forwarding engine on top of [`Connection`]: local (`-L`), remote
//! (`-R`) and dynamic SOCKS5 (`-D`) forwards.
//!
//! - `-L`: a local `TcpListener`; each accepted stream is bridged to a
//!   `direct-tcpip` channel to the rule target (resolved on the server).
//! - `-R`: [`Connection::request_remote_forward`] registers the bridge
//!   target in the connection handler; incoming `forwarded-tcpip` channels
//!   are bridged to the local target by the handler itself.
//! - `-D`: a local SOCKS5 server (no-auth, CONNECT only); each request opens
//!   a `direct-tcpip` channel to the requested address (resolved on the
//!   server, like `ssh -D`).
//!
//! [`start_forward`] returns a [`ForwardHandle`]; dropping/aborting the
//! accept task stops `-L`/`-D` listening, [`ForwardHandle::stop`] also
//! cancels `-R` on the server. In-flight bridged connections are detached
//! tasks and end when either side closes.

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::connection::Connection;
use crate::error::{Result, SshError};

/// 转发种类，与 SSH 命令行 `-L` / `-R` / `-D` 一一对应。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardKind {
    /// 本地转发：本机监听 → 服务器侧目标。
    Local,
    /// 远程转发：服务器监听 → 本机侧目标。
    Remote,
    /// 动态转发：本机 SOCKS5 监听 → 服务器侧任意目标。
    Dynamic,
}

/// 一条转发规则（UI 无关）。`bind_port == 0` 时由本机监听（-L/-D）或
/// 服务器（-R）分配实际端口，见 [`ForwardHandle::bind_port`]。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    /// 规则 id（调用方用于关联与去重）。
    pub id: String,
    /// 显示名（用于日志/错误消息）。
    pub name: String,
    pub kind: ForwardKind,
    pub bind_host: String,
    pub bind_port: u16,
    /// `-D` 时忽略。
    pub target_host: String,
    pub target_port: u16,
}

/// 已启动转发的操作句柄。
pub struct ForwardHandle {
    pub id: String,
    pub kind: ForwardKind,
    /// 实际绑定地址/端口（`-R` 分配端口时为服务器返回值）。
    pub bind_host: String,
    pub bind_port: u16,
    task: Option<tokio::task::JoinHandle<()>>,
    remote: Option<(String, u16)>,
}

impl ForwardHandle {
    /// Abort the local accept task (`-L`/`-D`); `-R` registrations remain
    /// until [`ForwardHandle::stop`] or disconnect.
    pub fn abort_local(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    /// Stop everything: abort the local listener and cancel `-R` on the server.
    pub async fn stop(mut self, conn: &Connection) {
        self.abort_local();
        if let Some((host, port)) = self.remote.take() {
            let _ = conn.cancel_remote_forward(&host, port).await;
        }
    }
}

/// Start one forward on `conn` per `spec`.
///
/// `-L`/`-D` bind the local listener synchronously here so bind errors
/// (e.g. port in use) surface immediately; `-R` waits for the server's
/// `tcpip-forward` reply.
pub async fn start_forward(conn: Arc<Connection>, spec: ForwardSpec) -> Result<ForwardHandle> {
    match spec.kind {
        ForwardKind::Remote => {
            let actual = conn
                .request_remote_forward(
                    &spec.bind_host,
                    spec.bind_port,
                    &spec.target_host,
                    spec.target_port,
                )
                .await?;
            let actual_port = u16::try_from(actual).unwrap_or(spec.bind_port);
            Ok(ForwardHandle {
                id: spec.id,
                kind: spec.kind,
                bind_host: spec.bind_host.clone(),
                bind_port: actual_port,
                task: None,
                remote: Some((spec.bind_host.clone(), actual_port)),
            })
        }
        ForwardKind::Local | ForwardKind::Dynamic => {
            let listener = bind_listener(&spec.bind_host, spec.bind_port).await?;
            let actual_port = listener
                .local_addr()
                .map(|a| a.port())
                .unwrap_or(spec.bind_port);
            let (id, kind, bind_host) = (spec.id.clone(), spec.kind, spec.bind_host.clone());
            let task = tokio::spawn(async move {
                accept_loop(conn, listener, spec).await;
            });
            Ok(ForwardHandle {
                id,
                kind,
                bind_host,
                bind_port: actual_port,
                task: Some(task),
                remote: None,
            })
        }
    }
}

async fn bind_listener(host: &str, port: u16) -> Result<TcpListener> {
    let trimmed = host.trim();
    let bind_host = match trimmed {
        // ssh 默认监听 localhost；"*" 表示所有接口。
        "" => "127.0.0.1",
        "*" => "0.0.0.0",
        other => other,
    };
    let listener = TcpListener::bind((bind_host, port)).await?;
    Ok(listener)
}

async fn accept_loop(conn: Arc<Connection>, listener: TcpListener, spec: ForwardSpec) {
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                let conn = conn.clone();
                let spec = spec.clone();
                tokio::spawn(async move {
                    let _ = handle_local_conn(conn, &spec, stream, peer).await;
                });
            }
            Err(_) => break,
        }
    }
}

async fn handle_local_conn(
    conn: Arc<Connection>,
    spec: &ForwardSpec,
    stream: TcpStream,
    peer: SocketAddr,
) -> Result<()> {
    match spec.kind {
        ForwardKind::Local => {
            let channel = conn
                .open_direct_tcpip(
                    &spec.target_host,
                    spec.target_port,
                    &peer.ip().to_string(),
                    peer.port(),
                )
                .await?;
            bridge(channel, stream).await
        }
        ForwardKind::Dynamic => socks5_bridge(conn, stream, peer).await,
        ForwardKind::Remote => Ok(()),
    }
}

/// Bridge a russh channel to a TCP stream both ways until either closes.
async fn bridge(channel: russh::Channel<russh::client::Msg>, mut stream: TcpStream) -> Result<()> {
    let mut chan_stream = channel.into_stream();
    let _ = tokio::io::copy_bidirectional(&mut chan_stream, &mut stream).await;
    Ok(())
}

const SOCKS_VERSION: u8 = 0x05;
const SOCKS_REPLY_SUCCESS: u8 = 0x00;
const SOCKS_REPLY_CONNECTION_REFUSED: u8 = 0x05;
const SOCKS_REPLY_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const SOCKS_REPLY_ADDRESS_TYPE_NOT_SUPPORTED: u8 = 0x08;

/// SOCKS5 服务端（无认证、仅 CONNECT），与 `ssh -D` 行为一致。
async fn socks5_bridge(
    conn: Arc<Connection>,
    mut stream: TcpStream,
    peer: SocketAddr,
) -> Result<()> {
    // 问候：VER NMETHODS METHODS…
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await?;
    if head[0] != SOCKS_VERSION {
        return Err(SshError::RequestDenied("invalid SOCKS version".into()));
    }
    let mut methods = vec![0u8; usize::from(head[1])];
    stream.read_exact(&mut methods).await?;
    if methods.contains(&0x00) {
        stream.write_all(&[SOCKS_VERSION, 0x00]).await?;
    } else {
        let _ = stream.write_all(&[SOCKS_VERSION, 0xFF]).await;
        return Err(SshError::RequestDenied(
            "no acceptable authentication methods".into(),
        ));
    }

    // 请求：VER CMD RSV ATYP …
    let mut req = [0u8; 4];
    stream.read_exact(&mut req).await?;
    if req[0] != SOCKS_VERSION {
        return Err(SshError::RequestDenied("invalid SOCKS version".into()));
    }
    if req[1] != 0x01 {
        reply(&mut stream, SOCKS_REPLY_COMMAND_NOT_SUPPORTED).await;
        return Err(SshError::RequestDenied("only CONNECT is supported".into()));
    }
    let (target_host, target_port) = match req[3] {
        0x01 => {
            let mut buf = [0u8; 6];
            stream.read_exact(&mut buf).await?;
            let ip = std::net::Ipv4Addr::new(buf[0], buf[1], buf[2], buf[3]);
            (ip.to_string(), u16::from_be_bytes([buf[4], buf[5]]))
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut domain = vec![0u8; usize::from(len[0])];
            stream.read_exact(&mut domain).await?;
            let mut port = [0u8; 2];
            stream.read_exact(&mut port).await?;
            (
                String::from_utf8_lossy(&domain).into_owned(),
                u16::from_be_bytes(port),
            )
        }
        0x04 => {
            let mut buf = [0u8; 18];
            stream.read_exact(&mut buf).await?;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&buf[..16]);
            let ip = std::net::Ipv6Addr::from(octets);
            (ip.to_string(), u16::from_be_bytes([buf[16], buf[17]]))
        }
        _ => {
            reply(&mut stream, SOCKS_REPLY_ADDRESS_TYPE_NOT_SUPPORTED).await;
            return Err(SshError::RequestDenied("unsupported address type".into()));
        }
    };

    match conn
        .open_direct_tcpip(
            &target_host,
            target_port,
            &peer.ip().to_string(),
            peer.port(),
        )
        .await
    {
        Ok(channel) => {
            reply(&mut stream, SOCKS_REPLY_SUCCESS).await;
            bridge(channel, stream).await
        }
        Err(_) => {
            reply(&mut stream, SOCKS_REPLY_CONNECTION_REFUSED).await;
            Err(SshError::RequestDenied("channel open failed".into()))
        }
    }
}

async fn reply(stream: &mut TcpStream, status: u8) {
    // 应答固定绑定 0.0.0.0:0（与 OpenSSH 的 SOCKS 实现一致）。
    let _ = stream
        .write_all(&[SOCKS_VERSION, status, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await;
    let _ = stream.flush().await;
}
