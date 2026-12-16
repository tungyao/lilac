mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use common::{
    ServerControl, collect_until_finished, connect_client, default_config, seed_remote_file,
    set_mtime, test_bytes,
};
use lilac_sftp::{
    ConflictDecision, ConflictInfo, ConflictPolicy, ConflictResolver, TransferEvent,
    TransferManager, TransferRequest,
};
use tempfile::tempdir;

fn skip_resolver() -> Arc<dyn ConflictResolver> {
    Arc::new(|_info: ConflictInfo| async move { ConflictDecision::Skip })
}

#[tokio::test]
async fn upload_conflict_policies() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let mut config = default_config(journal.path());
    config.chunk_size = 4096;
    config.max_in_flight = 4;
    config.resume_threshold = 100 * 1024;
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);

    let new_data = test_bytes(150_000, 21);
    let src = local.path().join("src.bin");
    std::fs::write(&src, &new_data).unwrap();
    let remote_final = root.path().join("dst/src.bin");

    // Skip
    seed_remote_file(root.path(), "/dst/src.bin", b"OLD");
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/dst")
                .with_conflict_policy(ConflictPolicy::Skip)
                .with_preserve_permissions(false)
                .with_preserve_mtime(false),
        )
        .unwrap();
    let (result, events) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(result.files_skipped, 1);
    assert_eq!(result.files_completed, 0);
    assert_eq!(std::fs::read(&remote_final).unwrap(), b"OLD");
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, TransferEvent::FileStarted { .. }))
    );

    // Overwrite
    seed_remote_file(root.path(), "/dst/src.bin", b"OLD");
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/dst")
                .with_conflict_policy(ConflictPolicy::Overwrite)
                .with_preserve_mtime(false),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(result.files_completed, 1);
    assert_eq!(std::fs::read(&remote_final).unwrap(), new_data);
    assert!(!root.path().join("dst/src.bin.filepart").exists());

    // Rename
    seed_remote_file(root.path(), "/dst/src.bin", b"OLD");
    let _ = std::fs::remove_file(root.path().join("dst/src (1).bin"));
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/dst")
                .with_conflict_policy(ConflictPolicy::Rename)
                .with_preserve_mtime(false),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(result.files_completed, 1);
    assert_eq!(std::fs::read(&remote_final).unwrap(), b"OLD");
    assert_eq!(
        std::fs::read(root.path().join("dst/src (1).bin")).unwrap(),
        new_data
    );

    // Resume with an existing final destination but no partial restarts and replaces.
    seed_remote_file(root.path(), "/dst/src.bin", b"OLD");
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/dst")
                .with_conflict_policy(ConflictPolicy::Resume)
                .with_preserve_mtime(false),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(std::fs::read(&remote_final).unwrap(), new_data);

    // Ask without resolver defaults to Skip.
    seed_remote_file(root.path(), "/ask/src.bin", b"OLD");
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/ask")
                .with_conflict_policy(ConflictPolicy::Ask)
                .with_preserve_mtime(false),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert_eq!(result.files_skipped, 1);
    assert_eq!(
        std::fs::read(root.path().join("ask/src.bin")).unwrap(),
        b"OLD"
    );
}

#[tokio::test]
async fn ask_callback_receives_info_and_decision_is_applied() {
    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let mut config = default_config(journal.path());
    config.chunk_size = 4096;
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);

    let data = test_bytes(40_000, 31);
    let src = local.path().join("file.bin");
    std::fs::write(&src, &data).unwrap();
    seed_remote_file(root.path(), "/ask/file.bin", b"existing");

    let seen: Arc<Mutex<Vec<ConflictInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let resolver: Arc<dyn ConflictResolver> = Arc::new(move |info: ConflictInfo| {
        seen2.lock().unwrap().push(info);
        async move { ConflictDecision::Overwrite }
    });
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/ask")
                .with_conflict_policy(ConflictPolicy::Ask)
                .with_conflict_resolver(resolver),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(
        std::fs::read(root.path().join("ask/file.bin")).unwrap(),
        data
    );
    let infos = seen.lock().unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].target, "/ask/file.bin");
    assert_eq!(infos[0].existing_size, Some(8));
    assert_eq!(infos[0].source_size, data.len() as u64);
    assert!(!infos[0].partial_exists);
    drop(infos);

    // Ask -> Skip keeps destination
    seed_remote_file(root.path(), "/ask2/file.bin", b"existing");
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src.clone()], "/ask2")
                .with_conflict_policy(ConflictPolicy::Ask)
                .with_conflict_resolver(skip_resolver()),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert_eq!(result.files_skipped, 1);
    assert_eq!(
        std::fs::read(root.path().join("ask2/file.bin")).unwrap(),
        b"existing"
    );
}

#[tokio::test]
async fn download_conflict_policies() {
    let root = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let mut config = default_config(journal.path());
    config.chunk_size = 4096;
    let client = connect_client(root.path(), control, config).await.unwrap();
    let manager = TransferManager::new(client);

    let new_data = test_bytes(60_000, 41);
    seed_remote_file(root.path(), "/dl/file.bin", &new_data);
    let local_final = local_out.path().join("file.bin");
    std::fs::write(&local_final, b"OLD").unwrap();

    // Skip
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::download(["/dl/file.bin"], local_out.path())
                .with_conflict_policy(ConflictPolicy::Skip),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success());
    assert_eq!(result.files_skipped, 1);
    assert_eq!(std::fs::read(&local_final).unwrap(), b"OLD");

    // Rename
    let _ = std::fs::remove_file(local_out.path().join("file (1).bin"));
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::download(["/dl/file.bin"], local_out.path())
                .with_conflict_policy(ConflictPolicy::Rename),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(std::fs::read(&local_final).unwrap(), b"OLD");
    assert_eq!(
        std::fs::read(local_out.path().join("file (1).bin")).unwrap(),
        new_data
    );

    // Overwrite
    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::download(["/dl/file.bin"], local_out.path())
                .with_conflict_policy(ConflictPolicy::Overwrite),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    assert_eq!(std::fs::read(&local_final).unwrap(), new_data);
    assert!(!local_out.path().join("file.bin.filepart").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn permissions_and_mtime_are_preserved_when_requested() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    let local = tempdir().unwrap();
    let local_out = tempdir().unwrap();
    let journal = tempdir().unwrap();
    let control = ServerControl::new();
    let client = connect_client(root.path(), control, default_config(journal.path()))
        .await
        .unwrap();
    let manager = TransferManager::new(client);

    let data = b"attributes".to_vec();
    let src = local.path().join("attrs.bin");
    std::fs::write(&src, &data).unwrap();
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_650_000_000);
    set_mtime(&src, mtime);

    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::upload([src], "/attrs")
                .with_conflict_policy(ConflictPolicy::Overwrite)
                .with_preserve_permissions(true)
                .with_preserve_mtime(true),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    let remote_path = root.path().join("attrs/attrs.bin");
    let meta = std::fs::metadata(&remote_path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let remote_mtime = meta
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(remote_mtime, 1_650_000_000);

    let mut rx = manager.subscribe();
    let id = manager
        .enqueue(
            TransferRequest::download(["/attrs/attrs.bin"], local_out.path())
                .with_conflict_policy(ConflictPolicy::Overwrite)
                .with_preserve_permissions(true)
                .with_preserve_mtime(true),
        )
        .unwrap();
    let (result, _) = collect_until_finished(&mut rx, id).await;
    assert!(result.is_success(), "{result:?}");
    let out_path = local_out.path().join("attrs.bin");
    assert_eq!(std::fs::read(&out_path).unwrap(), data);
    let meta = std::fs::metadata(&out_path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let out_mtime = meta
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(out_mtime, 1_650_000_000);
}
