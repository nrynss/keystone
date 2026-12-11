use keystone::{backup, relate::Value, schema::StoreConfig, store::StoreManager};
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

#[test]
fn failed_snapshot_removes_plaintext_staging_when_deletion_is_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let manager = StoreManager::new(tmp.path().join("data"), 1, StoreConfig::default()).unwrap();
    manager.store("ann").unwrap();
    manager.begin_deletion("ann").unwrap();
    let root = tmp.path().join("backups");
    assert!(backup::snapshot(&manager, None, &root, 14).is_err());
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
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
