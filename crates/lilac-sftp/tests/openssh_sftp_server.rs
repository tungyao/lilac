#![cfg(unix)]

mod common;

use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};
use std::time::Duration;

use common::{collect_until_finished, test_bytes};
use lilac_sftp::{ConflictPolicy, SftpClient, SftpConfig, TransferManager, TransferRequest};
use tempfile::tempdir;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

struct StdioStream {
    reader: ChildStdout,
    writer: ChildStdin,
}

impl AsyncRead for StdioStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.reader).poll_read(cx, buf)
    }
}

impl AsyncWrite for StdioStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.writer).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.writer).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.writer).poll_shutdown(cx)
    }
}

fn find_sftp_server() -> Option<PathBuf> {
    [
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

struct ServerProcess {
    _child: Child,
}

async fn connect_openssh(
    root: &std::path::Path,
    config: SftpConfig,
) -> Option<(std::sync::Arc<SftpClient>, ServerProcess)> {
    let server = find_sftp_server()?;
    let mut child = Command::new(server)
        .arg("-d")
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn sftp-server");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let stream = StdioStream {
        reader: stdout,
        writer: stdin,
    };
    let client = SftpClient::new(stream, config)
        .await
        .expect("sftp handshake");
    Some((std::sync::Arc::new(client), ServerProcess { _child: child }))
}

#[tokio::test]
async fn openssh_sftp_server_roundtrip_and_transfer() {
    if find_sftp_server().is_none() {
        eprintln!("skipping: no OpenSSH sftp-server available");
        return;
    }
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let config = SftpConfig {
        chunk_size: 4096,
        max_in_flight: 8,
        parallel_files: 2,
        resume_threshold: 64 * 1024,
        journal_dir: journal.path().to_path_buf(),
        retries: vec![Duration::from_millis(50)],
    };
    let (client, _server) = connect_openssh(root.path(), config.clone()).await.unwrap();

    let base = client.realpath(".").await.unwrap();
    assert!(base.starts_with('/')); // OpenSSH returns an absolute path
    let caps = client.capabilities();
    assert!(caps.posix_rename, "OpenSSH supports posix-rename");
    assert!(caps.fsync, "OpenSSH supports fsync");
    assert!(caps.limits.is_some(), "OpenSSH advertises limits");

    let dir = format!("{base}/nested/dir");
    client.mkdir_all(&dir).await.unwrap();
    let file_path = format!("{dir}/data.bin");
    let data = test_bytes(200_000, 101);
    client
        .write_file(&file_path, &data, Some(0o640))
        .await
        .unwrap();
    assert_eq!(client.read_file(&file_path, 300_000).await.unwrap(), data);
    assert!(client.read_file(&file_path, 100).await.is_err());
    let meta = client.metadata(&file_path).await.unwrap();
    assert_eq!(meta.size, data.len() as u64);
    assert_eq!(meta.mode.map(|m| m & 0o777), Some(0o640));
    let entries = client.list_dir(&dir).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "data.bin");

    client.set_permissions(&file_path, 0o600).await.unwrap();
    assert_eq!(
        client
            .metadata(&file_path)
            .await
            .unwrap()
            .mode
            .map(|m| m & 0o777),
        Some(0o600)
    );

    // Rename replace
    let other = format!("{dir}/other.bin");
    client.write_file(&other, b"other", None).await.unwrap();
    client.rename(&other, &file_path).await.unwrap();
    assert_eq!(client.read_file(&file_path, 100).await.unwrap(), b"other");

    // Manager upload/download against the real sftp-server.
    let local_src = local.path().join("payload.bin");
    let payload = test_bytes(300_000, 202);
    std::fs::write(&local_src, &payload).unwrap();
    let manager = TransferManager::new(client.clone());
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([local_src], &dir)
                .with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    let uploaded_path = format!("{dir}/payload.bin");
    assert_eq!(
        std::fs::read(root.path().join("nested/dir/payload.bin")).unwrap(),
        payload,
        "remote path {uploaded_path}"
    );

    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::download([uploaded_path.as_str()], local_out.path())
                .with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(
        std::fs::read(local_out.path().join("payload.bin")).unwrap(),
        payload
    );
    assert!(std::fs::read_dir(journal.path()).unwrap().next().is_none());

    // Remove
    client.remove_file(&file_path).await.unwrap();
    assert!(client.metadata(&file_path).await.is_err());
}
