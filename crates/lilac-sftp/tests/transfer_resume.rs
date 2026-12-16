mod common;

use std::path::Path;
use std::time::{Duration, SystemTime};

use common::{
    ServerControl, collect_until_finished, connect_client, default_config, seed_remote_file,
    set_mtime, test_bytes,
};
use lilac_sftp::{ConflictPolicy, TransferEvent, TransferId, TransferManager, TransferRequest};
use tempfile::tempdir;

fn journal_records(dir: &Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            let bytes = std::fs::read(entry.path()).unwrap();
            out.push(serde_json::from_slice(&bytes).unwrap());
        }
    }
    out
}

async fn cancel_after_progress(
    manager: &TransferManager,
    rx: &mut tokio::sync::broadcast::Receiver<TransferEvent>,
    id: TransferId,
    min_transferred: u64,
) -> (lilac_sftp::BatchResult, Vec<TransferEvent>) {
    let mut events = Vec::new();
    let mut cancelled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(event)) => event,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                panic!("channel closed")
            }
            Err(_) => panic!("timed out waiting for progress"),
        };
        let finish = matches!(&event, TransferEvent::BatchFinished { id: eid, .. } if *eid == id);
        match &event {
            TransferEvent::Progress {
                id: eid,
                transferred,
                ..
            } if *eid == id && !cancelled && *transferred >= min_transferred => {
                manager.cancel(&id);
                cancelled = true;
            }
            _ => {}
        }
        events.push(event);
        if finish {
            let result = match events.last().unwrap() {
                TransferEvent::BatchFinished { result, .. } => result.clone(),
                _ => unreachable!(),
            };
            return (result, events);
        }
    }
}

#[tokio::test]
async fn upload_resume_after_cancel_and_manager_restart() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let size = 600_000usize;
    let data = test_bytes(size, 77);
    let src = local.path().join("resume.bin");
    std::fs::write(&src, &data).unwrap();

    let control = ServerControl::new();
    control.set_delays(None, Some(Duration::from_millis(2)));
    let mut config = default_config(journal.path());
    config.chunk_size = 16 * 1024;
    config.max_in_flight = 4;
    config.parallel_files = 1;
    config.resume_threshold = 100 * 1024;
    config.retries = vec![];
    let client = connect_client(root.path(), control.clone(), config.clone())
        .await
        .unwrap();
    let manager = TransferManager::new(client.clone());
    let mut rx = manager.subscribe();
    let req = TransferRequest::upload([src.clone()], "/up")
        .with_conflict_policy(ConflictPolicy::Resume)
        .with_endpoint_fingerprint("host-1");
    let id = manager.enqueue(req).unwrap();
    let (result, events) = cancel_after_progress(&manager, &mut rx, id, 150 * 1024).await;
    assert!(result.cancelled, "expected cancellation, got {result:?}");

    // Progress events are monotonic.
    let mut last = 0u64;
    for event in &events {
        if let TransferEvent::Progress { transferred, .. } = event {
            assert!(*transferred >= last);
            last = *transferred;
        }
    }

    let partial = root.path().join("up/resume.bin.filepart");
    let final_path = root.path().join("up/resume.bin");
    assert!(partial.is_file(), "partial file should remain for resume");
    assert!(!final_path.exists());
    let partial_size = std::fs::metadata(&partial).unwrap().len();
    assert!(partial_size > 0 && partial_size < size as u64);
    assert_eq!(
        &std::fs::read(&partial).unwrap()[..],
        &data[..partial_size as usize]
    );

    let records = journal_records(journal.path());
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["direction"], "upload");
    assert_eq!(record["total_size"], size as u64);
    assert_eq!(record["endpoint_fingerprint"], "host-1");
    let journal_offset = record["offset"].as_u64().unwrap();
    assert!(journal_offset > 0);
    assert!(journal_offset <= partial_size);
    assert!(final_path.parent().unwrap().is_dir());

    // Fully restart the manager and the SFTP session/server on the same root.
    drop(manager);
    drop(client);
    let control2 = ServerControl::new();
    let client2 = connect_client(root.path(), control2.clone(), config)
        .await
        .unwrap();
    let manager2 = TransferManager::new(client2);
    let mut rx2 = manager2.subscribe();
    let req2 = TransferRequest::upload([src.clone()], "/up")
        .with_conflict_policy(ConflictPolicy::Resume)
        .with_endpoint_fingerprint("host-1");
    let id2 = manager2.enqueue(req2).unwrap();
    let (result2, events2) = collect_until_finished(&mut rx2, id2).await;
    assert!(result2.is_success(), "resume failed: {result2:?}");
    assert_eq!(result2.bytes_transferred, size as u64);
    assert_eq!(std::fs::read(&final_path).unwrap(), data);
    assert!(!partial.exists());
    assert!(journal_records(journal.path()).is_empty());

    let stats2 = control2.stats();
    assert!(stats2.bytes_written > 0);
    assert!(
        stats2.bytes_written < size as u64,
        "resume should not rewrite the entire file: {:?}",
        stats2
    );

    // The resumed progress starts at the existing partial offset.
    let mut last_progress = 0u64;
    let mut first_progress: Option<u64> = None;
    for event in &events2 {
        if let TransferEvent::Progress { transferred, .. } = event {
            if first_progress.is_none() {
                first_progress = Some(*transferred);
            }
            assert!(*transferred >= last_progress);
            last_progress = *transferred;
        }
    }
    let first = first_progress.expect("progress event");
    assert!(
        first >= partial_size,
        "resume should start at least at the existing partial size ({partial_size}), got {first}"
    );
}

#[tokio::test]
async fn download_resume_after_cancel_and_restart() {
    let root = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let size = 500_000usize;
    let data = test_bytes(size, 88);
    seed_remote_file(root.path(), "/src/dl.bin", &data);

    let control = ServerControl::new();
    control.set_delays(Some(Duration::from_millis(1)), None);
    let mut config = default_config(journal.path());
    config.chunk_size = 16 * 1024;
    config.max_in_flight = 4;
    config.parallel_files = 1;
    config.resume_threshold = 100 * 1024;
    config.retries = vec![];
    let client = connect_client(root.path(), control.clone(), config.clone())
        .await
        .unwrap();
    let manager = TransferManager::new(client.clone());
    let mut rx = manager.subscribe();
    let req = TransferRequest::download(["/src/dl.bin"], local_out.path())
        .with_conflict_policy(ConflictPolicy::Resume)
        .with_endpoint_fingerprint("host-d");
    let id = manager.enqueue(req).unwrap();
    let (result, _events) = cancel_after_progress(&manager, &mut rx, id, 120 * 1024).await;
    assert!(result.cancelled);

    let partial = local_out.path().join("dl.bin.filepart");
    let final_path = local_out.path().join("dl.bin");
    assert!(partial.is_file());
    assert!(!final_path.exists());
    let partial_size = std::fs::metadata(&partial).unwrap().len();
    assert!(partial_size > 0 && partial_size < size as u64);
    assert_eq!(
        &std::fs::read(&partial).unwrap()[..],
        &data[..partial_size as usize]
    );
    let records = journal_records(journal.path());
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["direction"], "download");
    assert_eq!(records[0]["source"], "/src/dl.bin");
    assert_eq!(records[0]["total_size"], size as u64);
    let journal_offset = records[0]["offset"].as_u64().unwrap();
    assert_eq!(journal_offset, partial_size);

    drop(manager);
    drop(client);
    let control2 = ServerControl::new();
    let client2 = connect_client(root.path(), control2.clone(), config)
        .await
        .unwrap();
    let manager2 = TransferManager::new(client2);
    let mut rx2 = manager2.subscribe();
    let req2 = TransferRequest::download(["/src/dl.bin"], local_out.path())
        .with_conflict_policy(ConflictPolicy::Resume)
        .with_endpoint_fingerprint("host-d");
    let id2 = manager2.enqueue(req2).unwrap();
    let (result2, events2) = collect_until_finished(&mut rx2, id2).await;
    assert!(result2.is_success(), "download resume failed: {result2:?}");
    assert_eq!(result2.bytes_transferred, size as u64);
    assert_eq!(std::fs::read(&final_path).unwrap(), data);
    assert!(!partial.exists());
    assert!(journal_records(journal.path()).is_empty());
    let stats2 = control2.stats();
    assert!(stats2.bytes_read > 0);
    assert!(
        stats2.bytes_read < size as u64,
        "download resume should skip existing bytes: {:?}",
        stats2
    );
    let mut last = 0u64;
    let mut first_progress = None;
    for event in &events2 {
        if let TransferEvent::Progress { transferred, .. } = event {
            if first_progress.is_none() {
                first_progress = Some(*transferred);
            }
            assert!(*transferred >= last);
            last = *transferred;
        }
    }
    assert!(first_progress.unwrap() >= partial_size);
}

#[tokio::test]
async fn source_changed_restarts_from_scratch() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let size = 400_000usize;
    let old_data = test_bytes(size, 1);
    let new_data = test_bytes(size, 2);
    let src = local.path().join("changing.bin");
    set_mtime(
        &{
            std::fs::write(&src, &old_data).unwrap();
            src.clone()
        },
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    );

    let control = ServerControl::new();
    control.set_delays(None, Some(Duration::from_millis(2)));
    let mut config = default_config(journal.path());
    config.chunk_size = 16 * 1024;
    config.max_in_flight = 4;
    config.parallel_files = 1;
    config.resume_threshold = 100 * 1024;
    config.retries = vec![];
    let client = connect_client(root.path(), control, config.clone())
        .await
        .unwrap();
    let manager = TransferManager::new(client.clone());
    let mut rx = manager.subscribe();
    let req = TransferRequest::upload([src.clone()], "/up")
        .with_conflict_policy(ConflictPolicy::Resume)
        .with_endpoint_fingerprint("host-1");
    let id = manager.enqueue(req).unwrap();
    let (result, _) = cancel_after_progress(&manager, &mut rx, id, 120 * 1024).await;
    assert!(result.cancelled);
    drop(manager);
    drop(client);

    let partial = root.path().join("up/changing.bin.filepart");
    assert!(partial.is_file());
    // Change content (same size) and mtime.
    std::fs::write(&src, &new_data).unwrap();
    set_mtime(
        &src,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_100),
    );

    let control2 = ServerControl::new();
    let client2 = connect_client(root.path(), control2.clone(), config)
        .await
        .unwrap();
    let manager2 = TransferManager::new(client2);
    let mut rx2 = manager2.subscribe();
    let req2 = TransferRequest::upload([src.clone()], "/up")
        .with_conflict_policy(ConflictPolicy::Resume)
        .with_endpoint_fingerprint("host-1");
    let id2 = manager2.enqueue(req2).unwrap();
    let (result2, _) = collect_until_finished(&mut rx2, id2).await;
    assert!(result2.is_success(), "{result2:?}");
    let final_path = root.path().join("up/changing.bin");
    assert_eq!(std::fs::read(&final_path).unwrap(), new_data);
    assert!(!partial.exists());
    let stats2 = control2.stats();
    assert_eq!(
        stats2.bytes_written, size as u64,
        "changed source must restart from offset 0 and rewrite the whole file"
    );
}

#[tokio::test]
async fn endpoint_fingerprint_mismatch_restarts() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let size = 300_000usize;
    let data = test_bytes(size, 3);
    let src = local.path().join("endpoint.bin");
    std::fs::write(&src, &data).unwrap();
    let control = ServerControl::new();
    control.set_delays(None, Some(Duration::from_millis(2)));
    let mut config = default_config(journal.path());
    config.chunk_size = 16 * 1024;
    config.max_in_flight = 4;
    config.parallel_files = 1;
    config.resume_threshold = 100 * 1024;
    config.retries = vec![];
    let client = connect_client(root.path(), control, config.clone())
        .await
        .unwrap();
    let manager = TransferManager::new(client.clone());
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/up")
                .with_conflict_policy(ConflictPolicy::Resume)
                .with_endpoint_fingerprint("host-A"),
        )
        .unwrap();
    let (result, _) = cancel_after_progress(&manager, &mut rx, id, 80 * 1024).await;
    assert!(result.cancelled);
    drop(manager);
    drop(client);

    let control2 = ServerControl::new();
    let client2 = connect_client(root.path(), control2.clone(), config)
        .await
        .unwrap();
    let manager2 = TransferManager::new(client2);
    let mut rx2 = manager2.subscribe();
    let id2 = manager2
        .enqueue(
            TransferRequest::upload([src.clone()], "/up")
                .with_conflict_policy(ConflictPolicy::Resume)
                .with_endpoint_fingerprint("host-B"),
        )
        .unwrap();
    let (result2, _) = collect_until_finished(&mut rx2, id2).await;
    assert!(result2.is_success(), "{result2:?}");
    assert_eq!(
        std::fs::read(root.path().join("up/endpoint.bin")).unwrap(),
        data
    );
    assert_eq!(control2.stats().bytes_written, size as u64);
    assert!(journal_records(journal.path()).is_empty());
}

#[tokio::test]
async fn retryable_connection_loss_resumes() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let size = 256 * 1024usize;
    let data = test_bytes(size, 55);
    let src = local.path().join("retry.bin");
    std::fs::write(&src, &data).unwrap();

    let control = ServerControl::new();
    // Let four chunks (32 KiB) succeed, then fail the next write once with ConnectionLost.
    control.fail_write_once_after(4);
    let mut config = default_config(journal.path());
    config.chunk_size = 8 * 1024;
    config.max_in_flight = 4;
    config.parallel_files = 1;
    config.resume_threshold = 100 * 1024;
    config.retries = vec![Duration::from_millis(20), Duration::from_millis(20)];
    let client = connect_client(root.path(), control.clone(), config)
        .await
        .unwrap();
    let manager = TransferManager::new(client);
    let mut rx = manager.subscribe();
    let req = TransferRequest::upload([src], "/up")
        .with_conflict_policy(ConflictPolicy::Overwrite)
        .with_endpoint_fingerprint("host-r");
    let id = manager.enqueue(req).unwrap();
    let (result, events) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "retry should succeed: {result:?}");
    assert_eq!(result.files_completed, 1);
    assert_eq!(
        std::fs::read(root.path().join("up/retry.bin")).unwrap(),
        data
    );
    let stats = control.stats();
    assert_eq!(stats.write_requests, stats.successful_writes + 1);
    assert!(
        stats.bytes_written >= size as u64 && stats.bytes_written <= size as u64 + 4 * 8 * 1024,
        "resume on retry should only discard a bounded number of in-flight chunks: {stats:?}"
    );
    assert!(stats.open_requests >= 2);
    assert!(journal_records(journal.path()).is_empty());
    // Progress events are monotonic.
    let mut last = 0u64;
    for event in &events {
        if let TransferEvent::Progress { transferred, .. } = event {
            assert!(*transferred >= last);
            last = *transferred;
        }
    }
    assert_eq!(last, size as u64);
}

#[tokio::test]
async fn download_source_changed_restarts_from_scratch() {
    let root = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let size = 400_000usize;
    let old_data = test_bytes(size, 61);
    let new_data = test_bytes(size, 62);
    seed_remote_file(root.path(), "/src/dlchg.bin", &old_data);

    let control = ServerControl::new();
    control.set_delays(Some(Duration::from_millis(1)), None);
    let mut config = default_config(journal.path());
    config.chunk_size = 16 * 1024;
    config.max_in_flight = 4;
    config.parallel_files = 1;
    config.resume_threshold = 100 * 1024;
    config.retries = vec![];
    let client = connect_client(root.path(), control, config.clone())
        .await
        .unwrap();
    let manager = TransferManager::new(client.clone());
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::download(["/src/dlchg.bin"], local_out.path())
                .with_conflict_policy(ConflictPolicy::Resume)
                .with_endpoint_fingerprint("host-dc"),
        )
        .unwrap();
    let (result, _) = cancel_after_progress(&manager, &mut rx, id, 120 * 1024).await;
    assert!(result.cancelled);
    drop(manager);
    drop(client);

    let partial = local_out.path().join("dlchg.bin.filepart");
    assert!(partial.is_file());
    // Change remote source content (same size) and mtime.
    let remote_local = seed_remote_file(root.path(), "/src/dlchg.bin", &new_data);
    set_mtime(
        &remote_local,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_001_000),
    );

    let control2 = ServerControl::new();
    let client2 = connect_client(root.path(), control2.clone(), config)
        .await
        .unwrap();
    let manager2 = TransferManager::new(client2);
    let mut rx2 = manager2.subscribe();
    let id2 = manager2
        .enqueue(
            TransferRequest::download(["/src/dlchg.bin"], local_out.path())
                .with_conflict_policy(ConflictPolicy::Resume)
                .with_endpoint_fingerprint("host-dc"),
        )
        .unwrap();
    let (result2, _) = collect_until_finished(&mut rx2, id2).await;
    assert!(result2.is_success(), "{result2:?}");
    assert_eq!(
        std::fs::read(local_out.path().join("dlchg.bin")).unwrap(),
        new_data
    );
    assert!(!partial.exists());
    assert_eq!(control2.stats().bytes_read, size as u64);
    assert!(journal_records(journal.path()).is_empty());
}

#[tokio::test]
async fn cancel_small_upload_and_download_clean_up_targets() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let size = 60_000usize; // below the 100 KiB resume threshold
    let data = test_bytes(size, 70);
    let src = local.path().join("small.bin");
    std::fs::write(&src, &data).unwrap();
    seed_remote_file(root.path(), "/dl/small.bin", &data);

    let control = ServerControl::new();
    control.set_delays(
        Some(Duration::from_millis(2)),
        Some(Duration::from_millis(2)),
    );
    let mut config = default_config(journal.path());
    config.chunk_size = 2048;
    config.max_in_flight = 2;
    config.parallel_files = 1;
    config.resume_threshold = 100 * 1024;
    config.retries = vec![];
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);

    let mut rx = manager.subscribe();
    let upload_id = manager
        .enqueue(
            TransferRequest::upload([src], "/up").with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    let (result, _) = cancel_after_progress(&manager, &mut rx, upload_id, 8192).await;
    assert!(result.cancelled);
    let remote_target = root.path().join("up/small.bin");
    assert!(!remote_target.exists());
    assert!(!root.path().join("up/small.bin.filepart").exists());
    let snap = manager.snapshot();
    let view = snap.iter().find(|v| v.id == upload_id).unwrap();
    assert_eq!(view.state, lilac_sftp::TransferState::Cancelled);
    assert!(
        view.files
            .iter()
            .all(|f| f.state != lilac_sftp::FileState::Running
                && f.state != lilac_sftp::FileState::Pending)
    );

    let mut rx2 = manager.subscribe();
    let download_id = manager
        .enqueue(
            TransferRequest::download(["/dl/small.bin"], local_out.path())
                .with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    let (dresult, _) = cancel_after_progress(&manager, &mut rx2, download_id, 8192).await;
    assert!(dresult.cancelled);
    let local_target = local_out.path().join("small.bin");
    assert!(!local_target.exists());
    assert!(!local_out.path().join("small.bin.filepart").exists());
    // No journal should be left for small (non-resumable) files.
    assert!(journal_records(journal.path()).is_empty());
}

#[tokio::test]
async fn cancel_all_cancels_running_and_queued_batches() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    control.set_delays(None, Some(Duration::from_millis(2)));
    let mut config = default_config(journal.path());
    config.chunk_size = 2048;
    config.max_in_flight = 2;
    config.parallel_files = 1;
    config.retries = vec![];
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);
    let mut sources = Vec::new();
    for i in 0..2 {
        let p = local.path().join(format!("c{i}.bin"));
        std::fs::write(&p, test_bytes(50_000, 90 + i)).unwrap();
        sources.push(p);
    }
    let mut rx = manager.subscribe();
    let id1 = manager
        .enqueue(
            TransferRequest::upload([sources[0].clone()], "/c")
                .with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    let _id2 = manager
        .enqueue(
            TransferRequest::upload([sources[1].clone()], "/c")
                .with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    // Wait until the first batch reports progress, then cancel everything.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(TransferEvent::Progress { id, .. })) if id == id1 => {
                manager.cancel_all();
                break;
            }
            Ok(Ok(_)) => continue,
            _ => panic!("timed out waiting for progress"),
        }
    }
    let mut results = std::collections::HashMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while results.len() < 2 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = tokio::time::timeout(remaining, rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let TransferEvent::BatchFinished { id, result } = event {
            results.insert(id, result);
        }
    }
    assert!(results.values().all(|r| r.cancelled));
    let snap = manager.snapshot();
    assert!(
        snap.iter()
            .all(|v| v.state == lilac_sftp::TransferState::Cancelled)
    );
}

#[tokio::test]
async fn exhausted_retries_report_failure_and_clean_small_file() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let src = local.path().join("small_fail.bin");
    std::fs::write(&src, b"small file contents").unwrap();
    let control = ServerControl::new();
    control.fail_all_writes(true);
    let mut config = default_config(journal.path());
    config.chunk_size = 1024;
    config.max_in_flight = 4;
    config.retries = vec![Duration::from_millis(10), Duration::from_millis(10)];
    let client = connect_client(root.path(), control.clone(), config)
        .await
        .unwrap();
    let manager = TransferManager::new(client);
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(TransferRequest::upload([src], "/up").with_conflict_policy(ConflictPolicy::Skip))
        .unwrap();
    let (result, events) = collect_until_finished(&mut rx, id).await;
    assert!(!result.is_success());
    assert_eq!(result.files_failed, 1);
    assert_eq!(result.files_completed, 0);
    assert!(!result.errors.is_empty());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TransferEvent::FileFailed { .. }))
    );
    let stats = control.stats();
    assert!(stats.write_requests >= 2, "should have retried: {stats:?}");
    assert!(
        !root.path().join("up/small_fail.bin").exists(),
        "failed non-resumable file must be cleaned up"
    );
    let snaps = manager.snapshot();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].state, lilac_sftp::TransferState::Failed);
}
