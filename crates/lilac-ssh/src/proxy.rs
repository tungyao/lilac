//! SOCKS5 / HTTP CONNECT proxy handshakes and ProxyCommand streams.
//!
//! The handshake functions operate on any `AsyncRead + AsyncWrite` stream and
//! leave the stream positioned exactly at the first tunnelled byte.

use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use zeroize::Zeroizing;

use crate::error::{ProxyError, Result, SshError};
use crate::route::{Endpoint, ProxyConfig, ProxyKind};

/// Object-safe `AsyncRead + AsyncWrite` used to type-erase route streams.
pub trait AsyncReadWrite: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncReadWrite for T {}

/// A boxed bidirectional stream (TCP, ProxyCommand process or SSH channel).
pub struct BoxStream(Box<dyn AsyncReadWrite>);

impl BoxStream {
    /// Wrap any async stream.
    pub fn new<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(stream: S) -> Self {
        Self(Box::new(stream))
    }
}

impl std::fmt::Debug for BoxStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoxStream").finish_non_exhaustive()
    }
}

impl AsyncRead for BoxStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let inner: &mut dyn AsyncReadWrite = &mut *self.as_mut().get_mut().0;
        Pin::new(inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for BoxStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let inner: &mut dyn AsyncReadWrite = &mut *self.as_mut().get_mut().0;
        Pin::new(inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner: &mut dyn AsyncReadWrite = &mut *self.as_mut().get_mut().0;
        Pin::new(inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner: &mut dyn AsyncReadWrite = &mut *self.as_mut().get_mut().0;
        Pin::new(inner).poll_shutdown(cx)
    }
}

/// Run the configured proxy handshake with a timeout.
pub async fn proxy_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    proxy: &ProxyConfig,
    target: &Endpoint,
    timeout: Duration,
) -> std::result::Result<(), ProxyError> {
    let handshake = async {
        match proxy.kind {
            ProxyKind::Socks5 => socks5_handshake(stream, proxy, target).await,
            ProxyKind::HttpConnect => http_connect_handshake(stream, proxy, target).await,
        }
    };
    match tokio::time::timeout(timeout, handshake).await {
        Ok(result) => result,
        Err(_) => Err(ProxyError::Timeout(timeout)),
    }
}

fn map_socks5_reply(code: u8) -> ProxyError {
    match code {
        0x01 => ProxyError::Socks5GeneralFailure,
        0x02 => ProxyError::Socks5NotAllowed,
        0x03 => ProxyError::Socks5NetworkUnreachable,
        0x04 => ProxyError::Socks5HostUnreachable,
        0x05 => ProxyError::Socks5ConnectionRefused,
        0x06 => ProxyError::Socks5TtlExpired,
        0x07 => ProxyError::Socks5CommandNotSupported,
        0x08 => ProxyError::Socks5AddressTypeNotSupported,
        other => ProxyError::Socks5UnknownReply(other),
    }
}

/// Perform a SOCKS5 handshake (RFC 1928 / RFC 1929) on `stream`.
///
/// Offers no-auth, plus username/password when `proxy.username` is set.
/// Domain names are sent using ATYP=0x03 so the proxy performs DNS resolution
/// (no local DNS leak); IP literals use ATYP 0x01 / 0x04.
pub async fn socks5_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    proxy: &ProxyConfig,
    target: &Endpoint,
) -> std::result::Result<(), ProxyError> {
    let offer_auth = proxy.username.is_some();
    let mut greeting = Vec::with_capacity(4);
    greeting.push(0x05);
    if offer_auth {
        greeting.push(0x02);
        greeting.push(0x00);
        greeting.push(0x02);
    } else {
        greeting.push(0x01);
        greeting.push(0x00);
    }
    stream.write_all(&greeting).await.map_err(ProxyError::Io)?;
    stream.flush().await.map_err(ProxyError::Io)?;

    let mut method_reply = [0u8; 2];
    stream
        .read_exact(&mut method_reply)
        .await
        .map_err(ProxyError::Io)?;
    if method_reply[0] != 0x05 {
        return Err(ProxyError::Socks5Protocol(format!(
            "unexpected SOCKS version 0x{:02x}",
            method_reply[0]
        )));
    }
    match method_reply[1] {
        0x00 => {}
        0x02 => {
            let Some(username) = proxy.username.as_deref() else {
                return Err(ProxyError::Socks5AuthRequired);
            };
            let password = proxy.password.as_deref().map(|p| p.as_str()).unwrap_or("");
            if username.len() > 255 || password.len() > 255 {
                return Err(ProxyError::Socks5Protocol(
                    "username or password exceeds 255 bytes".into(),
                ));
            }
            let mut auth_request =
                Zeroizing::new(Vec::with_capacity(3 + username.len() + password.len()));
            auth_request.push(0x01);
            auth_request.push(username.len() as u8);
            auth_request.extend_from_slice(username.as_bytes());
            auth_request.push(password.len() as u8);
            auth_request.extend_from_slice(password.as_bytes());
            stream
                .write_all(&auth_request)
                .await
                .map_err(ProxyError::Io)?;
            stream.flush().await.map_err(ProxyError::Io)?;
            let mut auth_reply = [0u8; 2];
            stream
                .read_exact(&mut auth_reply)
                .await
                .map_err(ProxyError::Io)?;
            if auth_reply[0] != 0x01 {
                return Err(ProxyError::Socks5Protocol(format!(
                    "unexpected SOCKS5 auth subnegotiation version 0x{:02x}",
                    auth_reply[0]
                )));
            }
            if auth_reply[1] != 0x00 {
                return Err(ProxyError::Socks5AuthFailed(auth_reply[1]));
            }
        }
        0xff => return Err(ProxyError::Socks5NoAcceptableMethod(0xff)),
        other => return Err(ProxyError::Socks5NoAcceptableMethod(other)),
    }

    // CONNECT request.
    let host = target.normalized_host();
    if host.is_empty() {
        return Err(ProxyError::Socks5Protocol("empty target host".into()));
    }
    let mut request = Vec::with_capacity(7 + host.len());
    request.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(ip) = host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                request.push(0x01);
                request.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                request.push(0x04);
                request.extend_from_slice(&v6.octets());
            }
        }
    } else {
        let bytes = host.as_bytes();
        if bytes.len() > 255 {
            return Err(ProxyError::Socks5Protocol(
                "target host name exceeds 255 bytes".into(),
            ));
        }
        request.push(0x03);
        request.push(bytes.len() as u8);
        request.extend_from_slice(bytes);
    }
    request.extend_from_slice(&target.port.to_be_bytes());
    stream.write_all(&request).await.map_err(ProxyError::Io)?;
    stream.flush().await.map_err(ProxyError::Io)?;

    let mut reply_head = [0u8; 4];
    stream
        .read_exact(&mut reply_head)
        .await
        .map_err(ProxyError::Io)?;
    if reply_head[0] != 0x05 {
        return Err(ProxyError::Socks5Protocol(format!(
            "unexpected SOCKS reply version 0x{:02x}",
            reply_head[0]
        )));
    }
    if reply_head[1] != 0x00 {
        return Err(map_socks5_reply(reply_head[1]));
    }
    // Consume BND.ADDR and BND.PORT exactly so no tunnel bytes are lost.
    match reply_head[3] {
        0x01 => {
            let mut addr = [0u8; 4 + 2];
            stream.read_exact(&mut addr).await.map_err(ProxyError::Io)?;
        }
        0x04 => {
            let mut addr = [0u8; 16 + 2];
            stream.read_exact(&mut addr).await.map_err(ProxyError::Io)?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.map_err(ProxyError::Io)?;
            let mut rest = vec![0u8; usize::from(len[0]) + 2];
            stream.read_exact(&mut rest).await.map_err(ProxyError::Io)?;
        }
        other => {
            return Err(ProxyError::Socks5Protocol(format!(
                "unsupported reply address type 0x{other:02x}"
            )));
        }
    }
    Ok(())
}

/// Perform an HTTP CONNECT handshake on `stream`, reading the response headers
/// one byte at a time so no bytes after `\r\n\r\n` are consumed.
pub async fn http_connect_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    proxy: &ProxyConfig,
    target: &Endpoint,
) -> std::result::Result<(), ProxyError> {
    let host = target.normalized_host();
    if host.is_empty() || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ProxyError::HttpProtocol(
            "invalid target host for CONNECT".into(),
        ));
    }
    let authority = if host.contains(':') {
        format!("[{host}]:{}", target.port)
    } else {
        format!("{host}:{}", target.port)
    };
    let mut request = Zeroizing::new(String::with_capacity(128));
    request.push_str(&format!("CONNECT {authority} HTTP/1.1\r\n"));
    request.push_str(&format!("Host: {authority}\r\n"));
    if let Some(username) = proxy.username.as_deref() {
        if username.contains('\r') || username.contains('\n') {
            return Err(ProxyError::HttpProtocol(
                "proxy username contains a line break".into(),
            ));
        }
        let password = proxy.password.as_deref().map(|p| p.as_str()).unwrap_or("");
        let credentials = Zeroizing::new(format!("{username}:{password}"));
        let encoded = base64::engine::general_purpose::STANDARD.encode(credentials.as_bytes());
        request.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(ProxyError::Io)?;
    stream.flush().await.map_err(ProxyError::Io)?;

    const MAX_HEADER_BYTES: usize = 16 * 1024;
    let mut header = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await.map_err(ProxyError::Io)?;
        if n == 0 {
            return Err(ProxyError::HttpProtocol(
                "proxy closed connection before sending response headers".into(),
            ));
        }
        header.push(byte[0]);
        if header.len() > MAX_HEADER_BYTES {
            return Err(ProxyError::HttpProtocol(
                "proxy response headers exceed 16 KiB".into(),
            ));
        }
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = std::str::from_utf8(&header)
        .map_err(|_| ProxyError::HttpProtocol("non-UTF-8 response headers".into()))?;
    let status_line = text
        .split("\r\n")
        .next()
        .ok_or_else(|| ProxyError::HttpProtocol("missing status line".into()))?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts
        .next()
        .ok_or_else(|| ProxyError::HttpProtocol("missing HTTP version".into()))?;
    if !version.starts_with("HTTP/") {
        return Err(ProxyError::HttpProtocol(format!(
            "invalid HTTP response line: {status_line}"
        )));
    }
    let code = parts
        .next()
        .ok_or_else(|| ProxyError::HttpProtocol("missing HTTP status code".into()))?;
    let status: u16 = code
        .parse()
        .map_err(|_| ProxyError::HttpProtocol(format!("invalid HTTP status code: {code}")))?;
    let reason = parts.next().unwrap_or("").trim().to_string();
    match status {
        200..=299 => Ok(()),
        407 => Err(ProxyError::HttpAuthRequired),
        _ => Err(ProxyError::HttpStatus { status, reason }),
    }
}

struct ProcessStream {
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    _child: tokio::process::Child,
}

impl AsyncRead for ProcessStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ProcessStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

/// Spawn a ProxyCommand (via `sh -c` on Unix, `cmd /C` on Windows) and return
/// its stdin/stdout as a bidirectional stream. The process is killed on drop.
pub async fn spawn_proxy_command(command: &str) -> Result<BoxStream> {
    if command.trim().is_empty() {
        return Err(SshError::ProxyCommand("ProxyCommand is empty".to_string()));
    }
    let mut cmd = {
        #[cfg(unix)]
        {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(command);
            c
        }
        #[cfg(windows)]
        {
            let mut c = tokio::process::Command::new("cmd");
            c.arg("/C").arg(command);
            c
        }
        #[cfg(not(any(unix, windows)))]
        {
            return Err(SshError::ProxyCommand(
                "ProxyCommand is not supported on this platform".to_string(),
            ));
        }
    };
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| SshError::ProxyCommand(format!("failed to spawn: {e}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| SshError::ProxyCommand("child stdin unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| SshError::ProxyCommand("child stdout unavailable".into()))?;
    Ok(BoxStream::new(ProcessStream {
        stdin,
        stdout,
        _child: child,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::ProxyKind;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::timeout;

    fn proxy(kind: ProxyKind, user: Option<&str>, pass: Option<&str>) -> ProxyConfig {
        ProxyConfig {
            kind,
            host: "proxy.local".into(),
            port: 1080,
            username: user.map(str::to_string),
            password: pass.map(|p| Zeroizing::new(p.to_string())),
        }
    }

    fn target() -> Endpoint {
        Endpoint::new("target.example", 2222)
    }

    async fn read_exact_n<S: AsyncRead + Unpin>(stream: &mut S, n: usize) -> Vec<u8> {
        let mut buf = vec![0u8; n];
        stream.read_exact(&mut buf).await.unwrap();
        buf
    }

    #[tokio::test]
    async fn socks5_no_auth_domain_connect_and_passthrough() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::Socks5, None, None);
        let server_task = tokio::spawn(async move {
            let greeting = read_exact_n(&mut server, 3).await;
            assert_eq!(greeting, vec![0x05, 0x01, 0x00]);
            server.write_all(&[0x05, 0x00]).await.unwrap();
            let req = read_exact_n(&mut server, 4 + 1 + "target.example".len() + 2).await;
            assert_eq!(&req[..4], &[0x05, 0x01, 0x00, 0x03]);
            assert_eq!(req[4] as usize, "target.example".len());
            assert_eq!(&req[5..5 + "target.example".len()], b"target.example");
            assert_eq!(&req[req.len() - 2..], &2222u16.to_be_bytes());
            // Reply with IPv4 BND.ADDR + PORT, then tunnel bytes immediately.
            server
                .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 80])
                .await
                .unwrap();
            server.write_all(b"TUNNEL-DATA").await.unwrap();
            // Echo one more chunk from client.
            let mut buf = [0u8; 5];
            server.read_exact(&mut buf).await.unwrap();
            server.write_all(&buf).await.unwrap();
        });
        socks5_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap();
        let mut tunnel = [0u8; 11];
        client.read_exact(&mut tunnel).await.unwrap();
        assert_eq!(&tunnel, b"TUNNEL-DATA");
        client.write_all(b"hello").await.unwrap();
        let mut echoed = [0u8; 5];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"hello");
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_username_password_auth_rfc1929() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::Socks5, Some("alice"), Some("s3cr3t"));
        let server_task = tokio::spawn(async move {
            let greeting = read_exact_n(&mut server, 4).await;
            assert_eq!(greeting, vec![0x05, 0x02, 0x00, 0x02]);
            server.write_all(&[0x05, 0x02]).await.unwrap();
            let auth = read_exact_n(&mut server, 3 + 5 + 6).await;
            assert_eq!(auth[0], 0x01);
            assert_eq!(auth[1], 5);
            assert_eq!(&auth[2..7], b"alice");
            assert_eq!(auth[7], 6);
            assert_eq!(&auth[8..14], b"s3cr3t");
            server.write_all(&[0x01, 0x00]).await.unwrap();
            // Request is IPv4 ATYP for literal IP target.
            let req = read_exact_n(&mut server, 4 + 4 + 2).await;
            assert_eq!(&req[..4], &[0x05, 0x01, 0x00, 0x01]);
            assert_eq!(&req[4..8], &[10, 0, 0, 5]);
            assert_eq!(&req[8..10], &22u16.to_be_bytes());
            // IPv6-style reply BND.ADDR.
            let mut reply = vec![0x05, 0x00, 0x00, 0x04];
            reply.extend_from_slice(&[0u8; 16]);
            reply.extend_from_slice(&0u16.to_be_bytes());
            server.write_all(&reply).await.unwrap();
            server.write_all(b"ok").await.unwrap();
        });
        socks5_handshake(&mut client, &proxy_cfg, &Endpoint::new("10.0.0.5", 22))
            .await
            .unwrap();
        let mut tail = [0u8; 2];
        client.read_exact(&mut tail).await.unwrap();
        assert_eq!(&tail, b"ok");
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_ipv6_target_uses_atyp_4() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::Socks5, None, None);
        let server_task = tokio::spawn(async move {
            read_exact_n(&mut server, 3).await;
            server.write_all(&[0x05, 0x00]).await.unwrap();
            let req = read_exact_n(&mut server, 4 + 16 + 2).await;
            assert_eq!(&req[..4], &[0x05, 0x01, 0x00, 0x04]);
            assert_eq!(
                &req[4..20],
                &[0u8; 15].iter().chain(&[1]).copied().collect::<Vec<_>>()[..]
            );
            assert_eq!(&req[20..22], &2200u16.to_be_bytes());
            server
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        });
        socks5_handshake(&mut client, &proxy_cfg, &Endpoint::new("[::1]", 2200))
            .await
            .unwrap();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_auth_failures() {
        // Server selects username/password when none were offered.
        let (mut client, mut server) = tokio::io::duplex(256);
        let task = tokio::spawn(async move {
            read_exact_n(&mut server, 3).await;
            server.write_all(&[0x05, 0x02]).await.unwrap();
        });
        let err = socks5_handshake(
            &mut client,
            &proxy(ProxyKind::Socks5, None, None),
            &target(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ProxyError::Socks5AuthRequired));
        task.await.unwrap();

        // RFC 1929 auth rejected.
        let (mut client, mut server) = tokio::io::duplex(256);
        let task = tokio::spawn(async move {
            read_exact_n(&mut server, 4).await;
            server.write_all(&[0x05, 0x02]).await.unwrap();
            read_exact_n(&mut server, 3 + 5 + 6).await;
            server.write_all(&[0x01, 0x01]).await.unwrap();
        });
        let err = socks5_handshake(
            &mut client,
            &proxy(ProxyKind::Socks5, Some("alice"), Some("s3cr3t")),
            &target(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ProxyError::Socks5AuthFailed(1)));
        task.await.unwrap();

        // No acceptable methods.
        let (mut client, mut server) = tokio::io::duplex(256);
        let task = tokio::spawn(async move {
            read_exact_n(&mut server, 3).await;
            server.write_all(&[0x05, 0xff]).await.unwrap();
        });
        let err = socks5_handshake(
            &mut client,
            &proxy(ProxyKind::Socks5, None, None),
            &target(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ProxyError::Socks5NoAcceptableMethod(0xff)));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_all_reply_codes_mapped() {
        let expected: [(u8, &str); 8] = [
            (0x01, "general failure"),
            (0x02, "not allowed"),
            (0x03, "network unreachable"),
            (0x04, "host unreachable"),
            (0x05, "connection refused"),
            (0x06, "TTL expired"),
            (0x07, "command not supported"),
            (0x08, "address type not supported"),
        ];
        for (code, needle) in expected {
            let (mut client, mut server) = tokio::io::duplex(256);
            let proxy_cfg = proxy(ProxyKind::Socks5, None, None);
            let task = tokio::spawn(async move {
                read_exact_n(&mut server, 3).await;
                server.write_all(&[0x05, 0x00]).await.unwrap();
                read_exact_n(&mut server, 4 + 1 + "target.example".len() + 2).await;
                server
                    .write_all(&[0x05, code, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await
                    .unwrap();
            });
            let err = socks5_handshake(&mut client, &proxy_cfg, &target())
                .await
                .unwrap_err();
            assert!(
                matches!(err, ProxyError::Socks5GeneralFailure)
                    | matches!(err, ProxyError::Socks5NotAllowed)
                    | matches!(err, ProxyError::Socks5NetworkUnreachable)
                    | matches!(err, ProxyError::Socks5HostUnreachable)
                    | matches!(err, ProxyError::Socks5ConnectionRefused)
                    | matches!(err, ProxyError::Socks5TtlExpired)
                    | matches!(err, ProxyError::Socks5CommandNotSupported)
                    | matches!(err, ProxyError::Socks5AddressTypeNotSupported),
                "unexpected error for code {code}: {err:?}"
            );
            assert!(err.to_string().contains(needle), "code {code}: {err}");
            task.await.unwrap();
        }
        // Unknown reply code.
        let (mut client, mut server) = tokio::io::duplex(256);
        let proxy_cfg = proxy(ProxyKind::Socks5, None, None);
        let task = tokio::spawn(async move {
            read_exact_n(&mut server, 3).await;
            server.write_all(&[0x05, 0x00]).await.unwrap();
            read_exact_n(&mut server, 4 + 1 + "target.example".len() + 2).await;
            server
                .write_all(&[0x05, 0x09, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        });
        let err = socks5_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap_err();
        assert!(matches!(err, ProxyError::Socks5UnknownReply(9)));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_domain_reply_consumes_domain_exactly() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::Socks5, None, None);
        let task = tokio::spawn(async move {
            read_exact_n(&mut server, 3).await;
            server.write_all(&[0x05, 0x00]).await.unwrap();
            read_exact_n(&mut server, 4 + 1 + "target.example".len() + 2).await;
            let mut reply = vec![0x05, 0x00, 0x00, 0x03, 6];
            reply.extend_from_slice(b"bound1");
            reply.extend_from_slice(&0u16.to_be_bytes());
            reply.extend_from_slice(b"XYZ");
            server.write_all(&reply).await.unwrap();
        });
        socks5_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap();
        let mut tail = [0u8; 3];
        client.read_exact(&mut tail).await.unwrap();
        assert_eq!(&tail, b"XYZ");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn http_connect_success_basic_auth_and_byte_exact_passthrough() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::HttpConnect, Some("alice"), Some("s3cr3t"));
        let task = tokio::spawn(async move {
            // Read request headers byte by byte too.
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            loop {
                let n = server.read(&mut b).await.unwrap();
                assert_eq!(n, 1);
                req.push(b[0]);
                if req.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8(req).unwrap();
            assert!(text.starts_with("CONNECT target.example:2222 HTTP/1.1\r\n"));
            assert!(text.contains("Host: target.example:2222\r\n"));
            // base64("alice:s3cr3t") = YWxpY2U6czNjcjN0
            assert!(text.contains("Proxy-Authorization: Basic YWxpY2U6czNjcjN0\r\n"));
            // Write headers in two chunks and append tunnel data right away.
            server
                .write_all(b"HTTP/1.1 200 Connection established\r\nX-Test: 1\r\n")
                .await
                .unwrap();
            server.write_all(b"\r\nIMMEDIATE-TUNNEL").await.unwrap();
        });
        http_connect_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap();
        let mut data = [0u8; 16];
        client.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"IMMEDIATE-TUNNEL");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn http_connect_one_byte_at_a_time_response() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::HttpConnect, None, None);
        let task = tokio::spawn(async move {
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            loop {
                server.read_exact(&mut b).await.unwrap();
                req.push(b[0]);
                if req.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let req_text = String::from_utf8(req).unwrap();
            assert!(req_text.starts_with("CONNECT [::1]:22 HTTP/1.1\r\n"));
            assert!(!req_text.contains("Proxy-Authorization"));
            let response = b"HTTP/1.1 200 OK\r\nServer: test\r\n\r\nBODY";
            for byte in response {
                server.write_all(&[*byte]).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        http_connect_handshake(&mut client, &proxy_cfg, &Endpoint::new("::1", 22))
            .await
            .unwrap();
        let mut body = [0u8; 4];
        client.read_exact(&mut body).await.unwrap();
        assert_eq!(&body, b"BODY");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn http_connect_error_statuses() {
        // 407 requires auth.
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::HttpConnect, None, None);
        let task = tokio::spawn(async move {
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            loop {
                server.read_exact(&mut b).await.unwrap();
                req.push(b[0]);
                if req.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            server
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"x\"\r\n\r\n")
                .await
                .unwrap();
        });
        let err = http_connect_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap_err();
        assert!(matches!(err, ProxyError::HttpAuthRequired));
        task.await.unwrap();

        // 403 Forbidden.
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::HttpConnect, None, None);
        let task = tokio::spawn(async move {
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            loop {
                server.read_exact(&mut b).await.unwrap();
                req.push(b[0]);
                if req.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            server
                .write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n")
                .await
                .unwrap();
        });
        let err = http_connect_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap_err();
        match err {
            ProxyError::HttpStatus { status, reason } => {
                assert_eq!(status, 403);
                assert_eq!(reason, "Forbidden");
            }
            other => panic!("unexpected: {other:?}"),
        }
        task.await.unwrap();

        // 502 Bad Gateway.
        let (mut client, mut server) = tokio::io::duplex(1024);
        let proxy_cfg = proxy(ProxyKind::HttpConnect, None, None);
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let _ = server.read(&mut buf).await.unwrap();
            server
                .write_all(b"HTTP/1.0 502 Bad Gateway\r\n\r\n")
                .await
                .unwrap();
        });
        let err = http_connect_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap_err();
        match err {
            ProxyError::HttpStatus { status, reason } => {
                assert_eq!(status, 502);
                assert_eq!(reason, "Bad Gateway");
            }
            other => panic!("unexpected: {other:?}"),
        }
        task.await.unwrap();
    }

    #[tokio::test]
    async fn http_connect_truncated_or_malformed_response() {
        let (mut client, mut server) = tokio::io::duplex(256);
        let proxy_cfg = proxy(ProxyKind::HttpConnect, None, None);
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let _ = server.read(&mut buf).await.unwrap();
            server.write_all(b"HTTP/1.1 200 OK\r\n").await.unwrap();
            drop(server);
        });
        let err = http_connect_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap_err();
        assert!(matches!(err, ProxyError::HttpProtocol(_)));
        task.await.unwrap();

        let (mut client, mut server) = tokio::io::duplex(256);
        let proxy_cfg = proxy(ProxyKind::HttpConnect, None, None);
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let _ = server.read(&mut buf).await.unwrap();
            server.write_all(b"NOT-HTTP\r\n\r\n").await.unwrap();
        });
        let err = http_connect_handshake(&mut client, &proxy_cfg, &target())
            .await
            .unwrap_err();
        assert!(matches!(err, ProxyError::HttpProtocol(_)));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_handshake_timeout() {
        let (mut client, _server) = tokio::io::duplex(256);
        let proxy_cfg = proxy(ProxyKind::Socks5, None, None);
        let err = proxy_handshake(
            &mut client,
            &proxy_cfg,
            &target(),
            Duration::from_millis(50),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ProxyError::Timeout(_)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn proxy_command_stream_echo() {
        let mut stream = spawn_proxy_command("cat").await.unwrap();
        stream.write_all(b"ping-through-cat").await.unwrap();
        stream.flush().await.unwrap();
        let mut buf = [0u8; 16];
        timeout(Duration::from_secs(3), stream.read_exact(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf, b"ping-through-cat");
    }

    #[tokio::test]
    async fn proxy_command_empty_rejected() {
        let err = spawn_proxy_command("   ").await.unwrap_err();
        assert!(matches!(err, SshError::ProxyCommand(_)));
    }
}
