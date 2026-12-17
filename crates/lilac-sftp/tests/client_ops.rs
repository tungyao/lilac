mod common;

use common::{LimitsValues, ServerControl, connect_client, default_config, test_bytes};
use lilac_sftp::{ChecksumAlgorithm, EntryKind, SftpError};
use tempfile::tempdir;

#[tokio::test]
async fn client_file_operations_roundtrip() {
    let root = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let client = connect_client(root.path(), control.clone(), default_config(journal.path()))
        .await
        .unwrap();

    // mkdir / mkdir_all / write_file / read_file
    client.mkdir("/single").await.unwrap();
    assert!(controller_is_dir(root.path().join("single")));
    client.mkdir_all("/a/b/c").await.unwrap();
    assert!(root.path().join("a/b/c").is_dir());
    // mkdir_all is idempotent on existing dirs and rejects files.
    client.mkdir_all("/a/b").await.unwrap();
    let data = test_bytes(70_000, 7);
    client
        .write_file("/a/b/c/big.bin", &data, Some(0o640))
        .await
        .unwrap();
    let read = client.read_file("/a/b/c/big.bin", 100_000).await.unwrap();
    assert_eq!(read, data);
    let too_big = client.read_file("/a/b/c/big.bin", 1024).await;
    assert!(matches!(too_big, Err(SftpError::LimitExceeded(_))));

    // Empty file
    client.write_file("/empty", &[], None).await.unwrap();
    assert_eq!(
        client.read_file("/empty", 10).await.unwrap(),
        Vec::<u8>::new()
    );
    assert_eq!(client.metadata("/empty").await.unwrap().size, 0);

    // Metadata and list_dir
    let meta = client.metadata("/a/b/c/big.bin").await.unwrap();
    assert_eq!(meta.kind, EntryKind::File);
    assert_eq!(meta.size, data.len() as u64);
    assert!(!meta.is_symlink);
    #[cfg(unix)]
    assert_eq!(meta.mode.map(|m| m & 0o777), Some(0o640));

    let entries = client.list_dir("/a/b/c").await.unwrap();
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["big.bin"]);
    assert_eq!(entries[0].path, "/a/b/c/big.bin");
    assert_eq!(entries[0].kind, EntryKind::File);
    assert_eq!(entries[0].size, data.len() as u64);
    assert!(entries[0].modified.is_some());

    // realpath
    assert_eq!(client.realpath("/a/b/c").await.unwrap(), "/a/b/c");
    assert_eq!(client.realpath("/a/./b/../b/c/").await.unwrap(), "/a/b/c");

    // chmod
    client
        .set_permissions("/a/b/c/big.bin", 0o600)
        .await
        .unwrap();
    let meta = client.metadata("/a/b/c/big.bin").await.unwrap();
    #[cfg(unix)]
    assert_eq!(meta.mode.map(|m| m & 0o777), Some(0o600));

    // rename replacing destination via posix-rename
    client
        .write_file("/a/rename_src", b"new", None)
        .await
        .unwrap();
    client
        .write_file("/a/rename_dst", b"old", None)
        .await
        .unwrap();
    client
        .rename("/a/rename_src", "/a/rename_dst")
        .await
        .unwrap();
    assert!(!root.path().join("a/rename_src").exists());
    assert_eq!(
        client.read_file("/a/rename_dst", 100).await.unwrap(),
        b"new"
    );

    // remove file/dir
    client.remove_file("/a/rename_dst").await.unwrap();
    assert!(matches!(
        client.metadata("/a/rename_dst").await,
        Err(SftpError::NotFound(_))
    ));
    client.remove_file("/a/b/c/big.bin").await.unwrap();
    client.remove_dir("/a/b/c").await.unwrap();
    assert!(!root.path().join("a/b/c").exists());

    // Errors are typed and clear.
    let missing = client.metadata("/does/not/exist").await.unwrap_err();
    assert!(matches!(missing, SftpError::NotFound(_)));
    assert!(
        client
            .remove_file("/does/not/exist")
            .await
            .unwrap_err()
            .is_not_found()
    );
    assert!(matches!(
        client.list_dir("/does/not/exist").await,
        Err(SftpError::NotFound(_))
    ));
    // mkdir_all on a file -> NotADirectory
    client.write_file("/plain_file", b"x", None).await.unwrap();
    assert!(matches!(
        client.mkdir_all("/plain_file/sub").await,
        Err(SftpError::NotADirectory(_))
            | Err(SftpError::Status { .. })
            | Err(SftpError::NotFound(_))
    ));
}

#[tokio::test]
async fn client_streaming_checksums_and_errors() {
    let root = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let client = connect_client(root.path(), control, default_config(journal.path()))
        .await
        .unwrap();

    client.write_file("/abc.txt", b"abc", None).await.unwrap();
    client.write_file("/empty.bin", &[], None).await.unwrap();
    let big = test_bytes(200_000, 11);
    client.write_file("/big.bin", &big, None).await.unwrap();

    assert_eq!(
        client
            .checksum_file("/abc.txt", ChecksumAlgorithm::Md5)
            .await
            .unwrap(),
        "900150983cd24fb0d6963f7d28e17f72"
    );
    assert_eq!(
        client
            .checksum_file("/abc.txt", ChecksumAlgorithm::Sha1)
            .await
            .unwrap(),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        client
            .checksum_file("/abc.txt", ChecksumAlgorithm::Sha256)
            .await
            .unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        client
            .checksum_file("/empty.bin", ChecksumAlgorithm::Md5)
            .await
            .unwrap(),
        "d41d8cd98f00b204e9800998ecf8427e"
    );

    for algorithm in [
        ChecksumAlgorithm::Md5,
        ChecksumAlgorithm::Sha1,
        ChecksumAlgorithm::Sha256,
    ] {
        let mut hasher = lilac_sftp::ChecksumHasher::new(algorithm);
        for chunk in big.chunks(4096) {
            hasher.update(chunk);
        }
        let expected = hasher.finalize_hex();
        assert_eq!(
            client.checksum_file("/big.bin", algorithm).await.unwrap(),
            expected
        );
    }

    // Directories and missing paths fail cleanly.
    assert!(
        client
            .checksum_file("/", ChecksumAlgorithm::Md5)
            .await
            .is_err()
    );
    assert!(
        client
            .checksum_file("/missing.bin", ChecksumAlgorithm::Md5)
            .await
            .is_err()
    );
}

fn controller_is_dir(path: std::path::PathBuf) -> bool {
    path.is_dir()
}

#[tokio::test]
async fn client_reports_symlinks_and_longname() {
    let root = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let client = connect_client(root.path(), control, default_config(journal.path()))
        .await
        .unwrap();
    std::fs::write(root.path().join("target.txt"), b"target-data").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("target.txt", root.path().join("link.txt")).unwrap();
        let entries = client.list_dir("/").await.unwrap();
        let link = entries.iter().find(|e| e.name == "link.txt").unwrap();
        assert_eq!(link.kind, EntryKind::Symlink);
        assert!(link.is_symlink);
        let target = entries.iter().find(|e| e.name == "target.txt").unwrap();
        assert_eq!(target.kind, EntryKind::File);
        assert!(!target.is_symlink);

        let lstat = client.symlink_metadata("/link.txt").await.unwrap();
        assert_eq!(lstat.kind, EntryKind::Symlink);
        assert!(lstat.is_symlink);
        let stat = client.metadata("/link.txt").await.unwrap();
        assert_eq!(stat.kind, EntryKind::File);
        assert!(!stat.is_symlink);
    }
}

#[tokio::test]
async fn client_limits_bound_chunk_and_inflight() {
    let root = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    control.advertise_limits(LimitsValues {
        max_packet_len: 8192,
        max_read_len: 2048,
        max_write_len: 1024,
        max_open_handles: 4,
    });
    let mut config = default_config(journal.path());
    config.chunk_size = 32 * 1024;
    config.max_in_flight = 16;
    config.parallel_files = 8;
    let client = connect_client(root.path(), control.clone(), config)
        .await
        .unwrap();

    let caps = client.capabilities();
    assert!(caps.posix_rename);
    assert!(caps.fsync);
    let limits = caps.limits.expect("limits negotiated");
    assert_eq!(limits.max_write_len, Some(1024));
    assert_eq!(limits.max_read_len, Some(2048));
    assert_eq!(limits.max_packet_len, Some(8192));
    assert_eq!(limits.max_open_handles, Some(4));
    assert_eq!(client.effective_upload_chunk_size(), 1024);
    assert_eq!(client.effective_download_chunk_size(), 2048);
    assert_eq!(client.effective_max_in_flight(), 4);
    assert_eq!(client.effective_parallel_files(), 4);

    let data = test_bytes(20_000, 11);
    client
        .write_file("/limited.bin", &data, None)
        .await
        .unwrap();
    let got = client.read_file("/limited.bin", 20_000).await.unwrap();
    assert_eq!(got, data);
    let stats = control.stats();
    assert!(stats.write_requests >= 20);
    assert!(stats.read_requests >= 10);
}

#[tokio::test]
async fn client_rename_falls_back_without_posix_extension() {
    let root = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    control.set_posix_rename(false);
    control.set_fsync(false);
    let client = connect_client(root.path(), control, default_config(journal.path()))
        .await
        .unwrap();
    assert!(!client.capabilities().posix_rename);
    assert!(!client.capabilities().fsync);
    assert!(client.capabilities().limits.is_none());

    client
        .write_file("/from", b"from-data", None)
        .await
        .unwrap();
    client.write_file("/to", b"to-data", None).await.unwrap();
    client.rename("/from", "/to").await.unwrap();
    assert_eq!(client.read_file("/to", 100).await.unwrap(), b"from-data");
    assert!(matches!(
        client.metadata("/from").await,
        Err(SftpError::NotFound(_))
    ));
}

#[tokio::test]
async fn client_invalid_config_is_rejected() {
    let root = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let mut config = default_config(journal.path());
    config.chunk_size = 0;
    // Connect manually: server startup is async but SftpClient::new validates first.
    let (client_stream, _server_stream) = tokio::io::duplex(1024);
    // Drop server stream; validation must fail before touching the stream.
    let err = lilac_sftp::SftpClient::new(client_stream, config)
        .await
        .err()
        .expect("zero chunk size must fail");
    assert!(matches!(err, SftpError::InvalidConfig(_)));
    let _ = control;
    let _ = root;
    let _ = journal;
}
