mod common;

use std::collections::HashMap;
use std::time::Duration;

use common::{
    ServerControl, collect_until_finished, connect_client, default_config, seed_remote_file,
    test_bytes,
};
use lilac_sftp::{
    ConflictPolicy, FileId, TransferDestination, TransferDirection, TransferEvent, TransferManager,
    TransferRequest, TransferSource, TransferState,
};
use tempfile::tempdir;

fn assert_progress_monotonic(events: &[TransferEvent]) -> HashMap<FileId, Vec<(u64, u64)>> {
    let mut per_file: HashMap<FileId, Vec<(u64, u64)>> = HashMap::new();
    for event in events {
        if let TransferEvent::Progress {
            file_id,
            transferred,
            total,
            speed_bps,
            eta_secs,
            ..
        } = event
        {
            assert!(speed_bps.is_finite() && *speed_bps >= 0.0);
            let _ = eta_secs;
            assert!(
                transferred <= total,
                "transferred {transferred} > total {total}"
            );
            let list = per_file.entry(*file_id).or_default();
            if let Some((prev, _)) = list.last() {
                assert!(
                    transferred >= prev,
                    "progress went backwards: {prev} -> {transferred}"
                );
            }
            list.push((*transferred, *total));
        }
    }
    per_file
}

#[tokio::test]
async fn upload_download_large_binary_tiny_chunks_short_reads() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    control.set_short_read_max(Some(700));
    let max_packet_len = 16 * 1024;
    control.advertise_limits(common::LimitsValues {
        max_packet_len,
        max_read_len: 4096,
        max_write_len: 4096,
        max_open_handles: 64,
    });
    let mut config = default_config(journal.path());
    config.chunk_size = 1024; // tiny chunks for pipelining
    config.max_in_flight = 16;
    config.parallel_files = 3;
    config.resume_threshold = 100 * 1024;
    let client = connect_client(root.path(), control.clone(), config)
        .await
        .unwrap();
    let manager = TransferManager::new(client.clone());
    let mut rx = manager.subscribe();

    let data = test_bytes(1_100_000, 42); // > 1 MiB
    let src = local.path().join("big.bin");
    std::fs::write(&src, &data).unwrap();

    let request = TransferRequest::upload([src.clone()], "/up")
        .with_conflict_policy(ConflictPolicy::Resume)
        .with_endpoint_fingerprint("host-a");
    let id = manager.enqueue(request).unwrap();
    let (result, events) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "upload failed: {result:?}");
    assert_eq!(result.files_total, 1);
    assert_eq!(result.files_completed, 1);
    assert_eq!(result.files_failed, 0);
    assert_eq!(result.bytes_total, data.len() as u64);
    assert_eq!(result.bytes_transferred, data.len() as u64);
    assert!(!result.cancelled);

    assert!(matches!(
        events.first(),
        Some(TransferEvent::BatchStarted { .. })
    ));
    assert!(matches!(
        events.last(),
        Some(TransferEvent::BatchFinished { .. })
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TransferEvent::FileStarted { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TransferEvent::FileFinished { .. }))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TransferEvent::FileFailed { .. }))
    );
    let progress = assert_progress_monotonic(&events);
    assert_eq!(progress.len(), 1);
    let file_progress = progress.values().next().unwrap();
    assert!(!file_progress.is_empty());
    assert_eq!(file_progress.last().unwrap().0, data.len() as u64);

    let remote_file = root.path().join("up/big.bin");
    assert_eq!(std::fs::read(&remote_file).unwrap(), data);
    assert!(!root.path().join("up/big.bin.filepart").exists());

    // Snapshot should reflect a completed batch.
    let snaps = manager.snapshot();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].state, TransferState::Completed);
    assert_eq!(snaps[0].transferred_bytes, data.len() as u64);
    assert!(snaps[0].result.is_some());

    // Download with short reads and out-of-order/short-gap recovery.
    control.reset_stats();
    let mut rx2 = manager.subscribe();
    let download = TransferRequest::download(["/up/big.bin"], local_out.path())
        .with_conflict_policy(ConflictPolicy::Resume);
    let did = manager.enqueue(download).unwrap();
    let (dresult, devents) = collect_until_finished(&mut rx2, did).await;
    assert!(dresult.is_success(), "download failed: {dresult:?}");
    assert_eq!(dresult.files_completed, 1);
    assert_eq!(dresult.bytes_transferred, data.len() as u64);
    assert_eq!(
        std::fs::read(local_out.path().join("big.bin")).unwrap(),
        data
    );
    assert!(!local_out.path().join("big.bin.filepart").exists());
    let dprogress = assert_progress_monotonic(&devents);
    assert_eq!(dprogress.len(), 1);
    assert_eq!(
        dprogress.values().next().unwrap().last().unwrap().0,
        data.len() as u64
    );
    let stats = control.stats();
    assert!(stats.bytes_read >= data.len() as u64);
    // Short reads increase the number of read requests beyond ceil(size/chunk).
    assert!(stats.read_requests > data.len() / 1024);
}

#[tokio::test]
async fn empty_and_non_multiple_files_roundtrip() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let mut config = default_config(journal.path());
    config.chunk_size = 1000;
    config.max_in_flight = 8;
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);

    let empty = local.path().join("empty.bin");
    std::fs::write(&empty, b"").unwrap();
    let odd = local.path().join("odd.bin");
    let odd_data = test_bytes(54321, 9);
    std::fs::write(&odd, &odd_data).unwrap();

    let mut rx = manager.subscribe();
    let req = TransferRequest::upload([empty.clone(), odd.clone()], "/dst")
        .with_conflict_policy(ConflictPolicy::Overwrite);
    let id = manager.enqueue(req).unwrap();
    let (result, events) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(result.files_completed, 2);
    assert_eq!(result.bytes_total, odd_data.len() as u64);
    assert!(
        events
            .iter()
            .filter(|e| matches!(e, TransferEvent::FileStarted { .. }))
            .count()
            == 2
    );
    assert_eq!(
        std::fs::read(root.path().join("dst/empty.bin")).unwrap(),
        b""
    );
    assert_eq!(
        std::fs::read(root.path().join("dst/odd.bin")).unwrap(),
        odd_data
    );
    assert_progress_monotonic(&events);

    let mut rx2 = manager.subscribe();
    let download = TransferRequest::download(["/dst/empty.bin", "/dst/odd.bin"], local_out.path())
        .with_conflict_policy(ConflictPolicy::Overwrite);
    let did = manager.enqueue(download).unwrap();
    let (dresult, devents) = collect_until_finished(&mut rx2, did).await;
    assert!(dresult.is_success(), "{dresult:?}");
    assert_eq!(dresult.files_completed, 2);
    assert_eq!(
        std::fs::read(local_out.path().join("empty.bin")).unwrap(),
        b""
    );
    assert_eq!(
        std::fs::read(local_out.path().join("odd.bin")).unwrap(),
        odd_data
    );
    assert_progress_monotonic(&devents);
}

#[tokio::test]
async fn nested_directories_are_recursive_and_symlinks_are_skipped() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let mut config = default_config(journal.path());
    config.chunk_size = 2048;
    config.max_in_flight = 8;
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);

    let tree = local.path().join("tree");
    std::fs::create_dir_all(tree.join("sub/deep")).unwrap();
    std::fs::create_dir_all(tree.join("empty_dir")).unwrap();
    std::fs::write(tree.join("a.txt"), b"hello").unwrap();
    let big = test_bytes(150_000, 17);
    std::fs::write(tree.join("sub/b.bin"), &big).unwrap();
    std::fs::write(tree.join("sub/deep/empty.bin"), b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("a.txt", tree.join("link.txt")).unwrap();
        symlink("sub", tree.join("linkdir")).unwrap();
    }

    let mut rx = manager.subscribe();
    let req = TransferRequest::upload([tree.clone()], "/dest")
        .with_conflict_policy(ConflictPolicy::Overwrite);
    let id = manager.enqueue(req).unwrap();
    let (result, _events) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(result.files_completed, 3);
    assert!(root.path().join("dest/tree/a.txt").is_file());
    assert_eq!(
        std::fs::read(root.path().join("dest/tree/sub/b.bin")).unwrap(),
        big
    );
    assert!(root.path().join("dest/tree/sub/deep/empty.bin").is_file());
    assert!(root.path().join("dest/tree/empty_dir").is_dir());
    #[cfg(unix)]
    {
        assert!(!root.path().join("dest/tree/link.txt").exists());
        assert!(!root.path().join("dest/tree/linkdir").exists());
        use std::os::unix::fs::symlink;
        symlink("a.txt", root.path().join("dest/tree/remote_link")).unwrap();
    }

    let mut rx2 = manager.subscribe();
    let download = TransferRequest::download(["/dest/tree"], local_out.path())
        .with_conflict_policy(ConflictPolicy::Overwrite);
    let did = manager.enqueue(download).unwrap();
    let (dresult, _devents) = collect_until_finished(&mut rx2, did).await;
    assert!(dresult.is_success(), "{dresult:?}");
    assert_eq!(dresult.files_completed, 3);
    let out_tree = local_out.path().join("tree");
    assert_eq!(std::fs::read(out_tree.join("a.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(out_tree.join("sub/b.bin")).unwrap(), big);
    assert_eq!(
        std::fs::read(out_tree.join("sub/deep/empty.bin")).unwrap(),
        b""
    );
    assert!(out_tree.join("empty_dir").is_dir());
    #[cfg(unix)]
    assert!(!out_tree.join("remote_link").exists());
}

#[tokio::test]
async fn multiple_parallel_files_with_delayed_server() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    control.set_delays(None, Some(Duration::from_millis(1)));
    let mut config = default_config(journal.path());
    config.chunk_size = 4096;
    config.max_in_flight = 8;
    config.parallel_files = 3;
    let client = connect_client(root.path(), control.clone(), config)
        .await
        .unwrap();
    let manager = TransferManager::new(client);

    let mut sources = Vec::new();
    let mut expected = HashMap::new();
    for i in 0..5u64 {
        let data = test_bytes(120_000 + i as usize * 777, 100 + i);
        let path = local.path().join(format!("file{i}.bin"));
        std::fs::write(&path, &data).unwrap();
        expected.insert(format!("file{i}.bin"), data);
        sources.push(path);
    }

    let mut rx = manager.subscribe();
    let req =
        TransferRequest::upload(sources, "/multi").with_conflict_policy(ConflictPolicy::Overwrite);
    let id = manager.enqueue(req).unwrap();
    let (result, events) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(result.files_completed, 5);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, TransferEvent::FileFinished { .. }))
            .count(),
        5
    );
    assert_progress_monotonic(&events);
    for (name, data) in &expected {
        assert_eq!(
            std::fs::read(root.path().join("multi").join(name)).unwrap(),
            *data
        );
    }
    let stats = control.stats();
    assert!(
        stats.max_open_file_handles >= 2,
        "expected parallel file opens, stats={stats:?}"
    );
}

#[tokio::test]
async fn batch_fifo_queue_snapshot_and_queued_cancel() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    control.set_delays(None, Some(Duration::from_millis(2)));
    let mut config = default_config(journal.path());
    config.chunk_size = 8192;
    config.max_in_flight = 4;
    config.retries = vec![];
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);

    let f1 = local.path().join("one.bin");
    let f2 = local.path().join("two.bin");
    let data = test_bytes(80_000, 5);
    std::fs::write(&f1, &data).unwrap();
    std::fs::write(&f2, &data).unwrap();

    let mut rx = manager.subscribe();
    let id1 = manager
        .enqueue(
            TransferRequest::upload([f1], "/q").with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    let id2 = manager
        .enqueue(
            TransferRequest::upload([f2], "/q").with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    // cancel the queued second batch immediately
    manager.cancel(&id2);
    let snap_before = manager.snapshot();
    assert!(snap_before.iter().any(|v| v.id == id2));
    let (result1, _) = collect_until_finished(&mut rx, id1).await;
    assert!(result1.is_success(), "{result1:?}");
    let (result2, _) = collect_until_finished(&mut rx, id2).await;
    assert!(result2.cancelled);
    assert!(manager.wait_for_finish(&id2).await.unwrap().cancelled);
    let snap = manager.snapshot();
    let v1 = snap.iter().find(|v| v.id == id1).unwrap();
    let v2 = snap.iter().find(|v| v.id == id2).unwrap();
    assert_eq!(v1.state, TransferState::Completed);
    assert_eq!(v2.state, TransferState::Cancelled);
    assert_eq!(v1.direction, TransferDirection::Upload);

    // clear_finished removes completed/cancelled batches.
    manager.clear_finished();
    assert!(manager.snapshot().is_empty());
}

#[tokio::test]
async fn duplicate_id_and_bad_requests_rejected() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let client = connect_client(root.path(), control, default_config(journal.path()))
        .await
        .unwrap();
    let manager = TransferManager::new(client);
    let src = local.path().join("f.bin");
    std::fs::write(&src, b"x").unwrap();
    let req = TransferRequest::upload([src.clone()], "/d");
    let id = req.id;
    manager.enqueue(req).unwrap();
    let dup = manager.enqueue(TransferRequest::upload([src.clone()], "/d").with_id(id));
    assert!(matches!(dup, Err(lilac_sftp::SftpError::InvalidConfig(_))));

    let bad = TransferRequest {
        id: lilac_sftp::TransferId::new(),
        direction: TransferDirection::Upload,
        sources: vec![TransferSource::Remote("/x".into())],
        destination: TransferDestination::Local(local.path().to_path_buf()),
        conflict_policy: ConflictPolicy::Overwrite,
        conflict_resolver: None,
        endpoint_fingerprint: None,
        preserve_permissions: false,
        preserve_mtime: false,
    };
    assert!(matches!(
        manager.enqueue(bad),
        Err(lilac_sftp::SftpError::InvalidConfig(_))
    ));
    // Wait for first batch to finish to avoid dangling work.
    let _ = manager.wait_for_finish(&id).await;
    let _ = seed_remote_file(root.path(), "/unused", b"");
}
