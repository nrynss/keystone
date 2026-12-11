use keystone::{backup, relate::Value, schema::StoreConfig, store::StoreManager};
#[cfg(target_os = "linux")]
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[test]
fn snapshot_waits_for_live_connection_and_restores_verified_history() {
    let tmp = tempfile::tempdir().unwrap();
    let manager =
        Arc::new(StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap());
    let store = manager.store("ann").unwrap();
    let mut connection = store.connect().unwrap();
    connection.query("CREATE (:Probe {n: 42})").unwrap();
    keystone::graph::add_concepts(
        &mut connection,
        &[],
        &[keystone::graph::NewConcept {
            id: "topic".into(),
            name: "Topic".into(),
            description: "A study topic".into(),
            prerequisites: vec![],
            materials: vec![],
        }],
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
    let why_before =
        keystone::study::why(&mut connection, "topic", "2026-02-01T00:00:00Z").unwrap();
    let (tx, rx) = mpsc::channel();
    let m = manager.clone();
    let backup_dir = tmp.path().join("backups");
    let path = backup_dir.clone();
    let thread = std::thread::spawn(move || {
        tx.send(backup::snapshot(&m, None, &path, 14).unwrap())
            .unwrap();
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(150)).is_err(),
        "snapshot must wait for active connections"
    );
    drop(connection);
    let snapshot = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    thread.join().unwrap();
    let restored = tmp.path().join("restored");
    backup::restore(&snapshot, &restored).unwrap();
    let restored_manager = StoreManager::new(&restored, 1, StoreConfig::default()).unwrap();
    let value = restored_manager
        .with_connection("ann", |conn| {
            Ok(conn.query("MATCH (p:Probe) RETURN p.n")?.rows[0][0].clone())
        })
        .unwrap();
    assert!(matches!(value, Value::Int(42)));
    let why_after = restored_manager
        .with_connection("ann", |conn| {
            keystone::study::why(conn, "topic", "2026-02-01T00:00:00Z")
        })
        .unwrap();
    assert_eq!(why_before, why_after);
    std::fs::write(snapshot.join("ann.rl"), b"corrupt").unwrap();
    let refused = tmp.path().join("refused");
    assert!(backup::restore(&snapshot, &refused).is_err());
    assert!(!refused.exists());
}

#[test]
fn retention_prunes_complete_and_cleans_incomplete_staging() {
    let tmp = tempfile::tempdir().unwrap();
    let manager = StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap();
    let root = tmp.path().join("backups");
    let old = root.join("20000101T000000Z");
    let incomplete = root.join("20000102T000000Z");
    let today = jiff::Timestamp::now().strftime("%Y%m%d").to_string();
    let earlier_today = root.join(format!("{today}T000000Z"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("manifest.json"), b"{}").unwrap();
    std::fs::create_dir_all(&incomplete).unwrap();
    std::fs::create_dir_all(&earlier_today).unwrap();
    std::fs::write(earlier_today.join("manifest.json"), b"{}").unwrap();
    let newest = backup::snapshot(&manager, None, &root, 1).unwrap();
    assert!(!old.exists());
    assert!(!earlier_today.exists());
    assert!(!incomplete.exists());
    assert!(newest.join("manifest.json").exists());
}

#[cfg(unix)]
#[test]
fn retention_failure_does_not_retract_a_published_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let manager = StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap();
    let root = tmp.path().join("backups");
    let old = root.join("20000101T000000Z");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("manifest.json"), b"{}\n").unwrap();
    std::fs::write(old.join("old.rl"), b"old plaintext").unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o100)).unwrap();

    let latest = backup::snapshot(&manager, None, &root, 1).unwrap();
    assert!(latest.join("manifest.json").is_file());
    assert!(
        old.exists(),
        "failed pruning should be reported without retracting the newest snapshot"
    );

    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn failed_snapshot_removes_plaintext_staging_when_deletion_is_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let manager = StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap();
    manager.store("ann").unwrap();
    manager.begin_deletion("ann").unwrap();
    let root = tmp.path().join("backups");
    assert!(backup::snapshot(&manager, None, &root, 14).is_err());
    assert_eq!(
        std::fs::read_dir(root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() != ".snapshot.lock")
            .count(),
        0
    );
}

#[tokio::test]
async fn backups_reject_directory_auth_store_before_startup() {
    let tmp = tempfile::tempdir().unwrap();
    let auth_dir = tmp.path().join("auth.rl");
    std::fs::create_dir(&auth_dir).unwrap();
    let mut cfg = keystone::serve::HttpConfig::new(tmp.path().join("data"));
    cfg.backup_dir = Some(tmp.path().join("backups"));
    let mut public = keystone::mcp::auth::PublicConfig::new("backup.test");
    public.auth_store = Some(auth_dir);
    cfg.public = Some(public);
    let error = keystone::serve::start(cfg).await.err().unwrap().to_string();
    assert!(
        error.contains("regular file") && error.contains("directory"),
        "{error}"
    );
}

#[test]
fn cancellation_releases_snapshot_waiting_for_a_live_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let manager =
        Arc::new(StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap());
    let store = manager.store("ann").unwrap();
    let connection = store.connect().unwrap();
    let root = tmp.path().join("backups");
    let worker_root = root.clone();
    let stop = tokio_util::sync::CancellationToken::new();
    let worker_stop = stop.clone();
    let worker_manager = manager.clone();
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        tx.send(backup::snapshot_with_cancel(
            &worker_manager,
            None,
            &worker_root,
            14,
            &worker_stop,
        ))
        .unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
    stop.cancel();
    assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap().is_err());
    worker.join().unwrap();
    drop(connection);
    let leftovers = std::fs::read_dir(root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name() != ".snapshot.lock")
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn second_writer_cannot_clean_an_active_snapshot_stage() {
    let tmp = tempfile::tempdir().unwrap();
    let manager =
        Arc::new(StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap());
    let store = manager.store("ann").unwrap();
    let connection = store.connect().unwrap();
    let root = tmp.path().join("backups");
    let first_manager = manager.clone();
    let first_root = root.clone();
    let (first_tx, first_rx) = mpsc::channel();
    let first = std::thread::spawn(move || {
        first_tx
            .send(backup::snapshot(&first_manager, None, &first_root, 14))
            .unwrap();
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let staging_exists = loop {
        let exists = std::fs::read_dir(&root).ok().is_some_and(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|e| e.path().join("ann.rl.tmp").exists())
        });
        if exists || std::time::Instant::now() >= deadline {
            break exists;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        staging_exists,
        "first writer should have staged before waiting on the live connection"
    );
    let second_manager = manager.clone();
    let second_root = root.clone();
    let (second_tx, second_rx) = mpsc::channel();
    let second = std::thread::spawn(move || {
        second_tx
            .send(backup::snapshot(&second_manager, None, &second_root, 14))
            .unwrap();
    });
    std::thread::sleep(Duration::from_millis(100));
    drop(connection);
    let first_result = first_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let _ = second_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    first.join().unwrap();
    second.join().unwrap();
    assert!(first_result.is_ok());
    assert_eq!(
        std::fs::read_dir(root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() != ".snapshot.lock")
            .filter(|entry| entry.path().join("manifest.json").is_file())
            .count(),
        1
    );
}

#[test]
fn deletion_publication_lease_refuses_during_snapshot_then_succeeds() {
    let tmp = tempfile::tempdir().unwrap();
    let manager =
        Arc::new(StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap());
    let store = manager.store("ann").unwrap();
    let connection = store.connect().unwrap();
    let root = tmp.path().join("backups");
    let snapshot_manager = manager.clone();
    let snapshot_root = root.clone();
    let (snapshot_tx, snapshot_rx) = mpsc::channel();
    let snapshot = std::thread::spawn(move || {
        snapshot_tx
            .send(backup::snapshot(
                &snapshot_manager,
                None,
                &snapshot_root,
                14,
            ))
            .unwrap();
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let staged = std::fs::read_dir(&root).ok().is_some_and(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|entry| entry.path().join("ann.rl.tmp").exists())
        });
        if staged {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "snapshot did not reach staged copy"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(
            manager.snapshot_publication_delete_lease(),
            Err(keystone::Error::StoreInUse)
        ),
        "deletion must return a retryable busy result while a snapshot owns the publication lease"
    );
    drop(connection);
    let snapshot_path = snapshot_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert!(snapshot_path.join("manifest.json").is_file());
    let deletion_lease = manager.snapshot_publication_delete_lease().unwrap();
    drop(deletion_lease);
    snapshot.join().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn bash_flock_shared_lease_blocks_rust_snapshot_root_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("backups");
    std::fs::create_dir(&root).unwrap();
    let lock = root.join(".snapshot.lock");
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock)
        .unwrap();
    let ready = tmp.path().join("flock-ready");
    let mut flock = Command::new("flock")
        .arg("--shared")
        .arg(&lock)
        .arg("sh")
        .arg("-c")
        .arg("touch \"$LOCK_READY\"; sleep 0.5")
        .env("LOCK_READY", &ready)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !ready.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "flock helper did not acquire its lock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let manager = StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap();
    let snapshot_root = root.clone();
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        tx.send(backup::snapshot(&manager, None, &snapshot_root, 14))
            .unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert!(flock.wait().unwrap().success());
    assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
    worker.join().unwrap();
}

#[cfg(unix)]
#[test]
fn restore_refuses_a_dangling_symlink_target() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("snapshot");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("manifest.json"), b"not reached").unwrap();
    let target = tmp.path().join("restore");
    symlink(tmp.path().join("missing"), &target).unwrap();
    assert!(backup::restore(&source, &target).is_err());
    assert!(
        std::fs::symlink_metadata(target)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn concurrent_restores_never_replace_the_published_target() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("snapshot");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("manifest.json"),
        br#"{"format":1,"keystone_commit":"test","relate_version":"1.6.0","files":[]}"#,
    )
    .unwrap();
    let target = tmp.path().join("restored");
    let source_a = source.clone();
    let target_a = target.clone();
    let source_b = source.clone();
    let target_b = target.clone();
    let a = std::thread::spawn(move || backup::restore(&source_a, &target_a));
    let b = std::thread::spawn(move || backup::restore(&source_b, &target_b));
    let results = [a.join().unwrap(), b.join().unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(target.is_dir());
}

#[tokio::test(flavor = "multi_thread")]
async fn server_schedules_snapshot_at_startup() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("backups");
    let mut cfg = keystone::serve::HttpConfig::new(tmp.path().join("data"));
    cfg.addr = "127.0.0.1:0".parse().unwrap();
    cfg.backup_dir = Some(root.clone());
    let server = keystone::serve::start(cfg).await.unwrap();
    let mut found = false;
    for _ in 0..100 {
        if std::fs::read_dir(&root).ok().is_some_and(|mut entries| {
            entries.any(|e| e.unwrap().path().join("manifest.json").is_file())
        }) {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    server.shutdown().await.unwrap();
    assert!(found, "startup snapshot was not created");
}

#[test]
fn restore_rejects_paths_outside_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let snapshot = tmp.path().join("snapshot");
    std::fs::create_dir(&snapshot).unwrap();
    std::fs::write(snapshot.join("manifest.json"), r#"{"format":1,"keystone_commit":"test","relate_version":"1.6.0","files":[{"path":"../outside.rl","size":0,"sha256":""}]}"#).unwrap();
    let target = tmp.path().join("target");
    assert!(backup::restore(&snapshot, &target).is_err());
    assert!(!target.exists());
}
