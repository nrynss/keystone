use keystone::{Error, schema::StoreConfig, store::StoreManager};
use std::sync::{Arc, Barrier};

#[test]
fn admission_is_atomic_and_existing_stores_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(StoreManager::new(dir.path(), 2, StoreConfig::default()).unwrap());
    manager.set_quotas(1, 64 * 1024 * 1024).unwrap();
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for id in ["alice", "bob"] {
        let m = manager.clone();
        let b = barrier.clone();
        workers.push(std::thread::spawn(move || {
            b.wait();
            (id, m.store(id).is_ok())
        }));
    }
    barrier.wait();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|(_, ok)| *ok).count(), 1);
    let winner = results.iter().find(|(_, ok)| *ok).unwrap().0;
    assert!(matches!(manager.store("charlie"), Err(Error::StoreQuota)));
    manager.shutdown().unwrap();
    drop(manager);
    let manager = StoreManager::new(dir.path(), 2, StoreConfig::default()).unwrap();
    manager.set_quotas(1, 64 * 1024 * 1024).unwrap();
    assert!(manager.store(winner).is_ok());
    assert!(matches!(manager.store("charlie"), Err(Error::StoreQuota)));
    manager.shutdown().unwrap();
    drop(manager);
    // This is a disposable test directory; only remove the closed fixture's bundle.
    std::fs::remove_file(dir.path().join(format!("{winner}.rl"))).unwrap();
    let manager = StoreManager::new(dir.path(), 2, StoreConfig::default()).unwrap();
    manager.set_quotas(1, 64 * 1024 * 1024).unwrap();
    assert!(manager.store("charlie").is_ok());
}
