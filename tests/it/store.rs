//! T1.3: the store manager.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use keystone::schema::{self, StoreConfig};
use keystone::store::{StoreManager, validate_student_id};
use keystone::{Error, relate::Value};

fn manager(dir: &std::path::Path, capacity: usize) -> StoreManager {
    StoreManager::new(dir, capacity, StoreConfig::default()).unwrap()
}

fn count_probes(m: &StoreManager, id: &str) -> i64 {
    m.with_connection(id, |c| {
        let r = c.query("MATCH (p:Probe) RETURN count(p)")?;
        match r.rows[0][0] {
            Value::Int(n) => Ok(n),
            ref v => panic!("{v:?}"),
        }
    })
    .unwrap()
}

#[test]
fn invalid_student_ids_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 2);
    let long = "a".repeat(65);
    for bad in [
        "",
        ".",
        "..",
        "../x",
        "a/b",
        "a\\b",
        "/etc/passwd",
        "a.rl",
        ".hidden",
        "-lead",
        "_lead",
        "Upper",
        "sp ace",
        "nul\0byte",
        "é",
        "con",
        "prn",
        "aux",
        "nul",
        "com1",
        "com9",
        "lpt1",
        "lpt9",
        long.as_str(),
    ] {
        assert!(
            matches!(m.store(bad), Err(Error::BadStudentId { .. })),
            "{bad:?} was accepted"
        );
        assert!(validate_student_id(bad).is_err());
    }
    for good in ["a", "0", "student-1", "s_2", &"a".repeat(64)] {
        validate_student_id(good).unwrap();
    }
    // Nothing was created by the refused ids.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn new_store_is_created_and_existing_one_keeps_its_config() {
    let dir = tempfile::tempdir().unwrap();
    {
        let cfg = StoreConfig {
            timezone: "Asia/Kolkata".into(),
            ..Default::default()
        };
        let m = StoreManager::new(dir.path(), 2, cfg).unwrap();
        assert_eq!(m.store("ann").unwrap().meta().timezone, "Asia/Kolkata");
        assert!(dir.path().join("ann.rl").exists());
    }
    let m = manager(dir.path(), 2); // UTC config, but ann already exists
    assert_eq!(m.store("ann").unwrap().meta().timezone, "Asia/Kolkata");
    assert_eq!(m.store("bob").unwrap().meta().timezone, "UTC");
}

#[test]
fn eviction_and_reopen_keep_data() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 4);
    let ids: Vec<String> = (0..50).map(|i| format!("student-{i}")).collect();
    for (i, id) in ids.iter().enumerate() {
        m.with_connection(id, |c| {
            for n in 0..=(i % 3) {
                c.query(&format!("CREATE (:Probe {{n: {n}}})"))?;
            }
            Ok(())
        })
        .unwrap();
        assert!(m.cached() <= 4, "cache holds {}", m.cached());
    }
    // Two passes, the second in reverse, so every store is evicted and reopened.
    for _ in 0..2 {
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(count_probes(&m, id), (i % 3) as i64 + 1, "{id}");
            assert!(m.cached() <= 4);
        }
    }
    for (i, id) in ids.iter().enumerate().rev() {
        assert_eq!(count_probes(&m, id), (i % 3) as i64 + 1, "{id}");
    }
    assert_eq!(m.students().unwrap().len(), 50);
}

#[test]
fn lru_keeps_the_recently_used() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 2);
    let a = m.store("a").unwrap();
    m.store("b").unwrap();
    m.store("a").unwrap(); // a is now newer than b
    m.store("c").unwrap(); // evicts b
    assert_eq!(m.cached(), 2);
    // `a` is still the same open Database (a hit), not a reopen.
    assert!(std::sync::Arc::ptr_eq(&a, &m.store("a").unwrap()));
}

#[test]
fn concurrent_requests_for_different_students_run_in_parallel() {
    const N: usize = 6;
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), N);
    let inside = AtomicUsize::new(0);
    let entered = AtomicUsize::new(0); // never decremented, so a fast leaver cannot hide the overlap
    std::thread::scope(|sc| {
        for i in 0..N {
            let (m, inside, entered) = (&m, &inside, &entered);
            sc.spawn(move || {
                m.with_connection(&format!("par-{i}"), |c| {
                    c.query("CREATE (:Probe {n: 1})")?;
                    inside.fetch_add(1, Ordering::SeqCst);
                    entered.fetch_add(1, Ordering::SeqCst);
                    // Wait until all N requests are inside their closures at once. If requests
                    // were serialised this never happens and the test fails.
                    let t = Instant::now();
                    while entered.load(Ordering::SeqCst) < N {
                        assert!(
                            t.elapsed() < Duration::from_secs(10),
                            "requests for different students did not overlap"
                        );
                        std::thread::yield_now();
                    }
                    c.query("CREATE (:Probe {n: 2})")?;
                    inside.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .unwrap();
            });
        }
    });
}

#[test]
fn many_threads_on_one_student() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 2);
    std::thread::scope(|sc| {
        for t in 0..8 {
            let m = &m;
            sc.spawn(move || {
                for n in 0..10 {
                    m.with_connection("shared", |c| {
                        c.query(&format!("CREATE (:Probe {{t: {t}, n: {n}}})"))?;
                        Ok(())
                    })
                    .unwrap();
                }
            });
        }
    });
    assert_eq!(count_probes(&m, "shared"), 80);
}

#[test]
fn eviction_churn_while_a_store_is_in_use() {
    // Capacity 1 with 4 threads on 4 students: stores are constantly wanted while others hold
    // theirs. Held stores must not be evicted from under their users (the soft cap), and the
    // same student must never end up opened twice (a lock error).
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 1);
    std::thread::scope(|sc| {
        for t in 0..4 {
            let m = &m;
            sc.spawn(move || {
                for round in 0..30 {
                    let id = format!("churn-{}", (t + round) % 4);
                    m.with_connection(&id, |c| {
                        c.query("CREATE (:Probe {n: 1})")?;
                        Ok(())
                    })
                    .unwrap();
                }
            });
        }
    });
    let total: i64 = (0..4)
        .map(|i| count_probes(&m, &format!("churn-{i}")))
        .sum();
    assert_eq!(total, 120);
}

#[test]
fn a_held_store_survives_eviction_pressure() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 1);
    let held = m.store("held").unwrap();
    let mut conn = held.connect().unwrap();
    for i in 0..5 {
        m.store(&format!("other-{i}")).unwrap();
    }
    conn.query("CREATE (:Probe {n: 1})").unwrap(); // still usable
    assert!(std::sync::Arc::ptr_eq(&held, &m.store("held").unwrap()));
}

#[test]
fn shutdown_leaves_stores_reopenable() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 3);
    for i in 0..10 {
        m.with_connection(&format!("s{i}"), |c| {
            c.query(&format!("CREATE (:Probe {{n: {i}}})"))?;
            Ok(())
        })
        .unwrap();
    }
    let held = m.store("s9").unwrap();
    m.shutdown().unwrap();
    m.shutdown().unwrap(); // idempotent
    assert_eq!(m.cached(), 0);
    assert!(matches!(m.store("s0"), Err(Error::StoreManagerClosed)));
    held.connect().unwrap(); // an outstanding handle still works
    drop(held);
    // Reopen straight away with the raw API (shutdown released every file lock) ...
    for i in 0..10 {
        let (db, _) =
            schema::open(dir.path().join(format!("s{i}.rl")), &StoreConfig::default()).unwrap();
        let mut c = db.connect().unwrap();
        let r = c.query("MATCH (p:Probe) RETURN p.n").unwrap();
        assert_eq!(r.rows[0][0], Value::Int(i));
    }
    // ... and with a new manager.
    let m2 = manager(dir.path(), 3);
    assert_eq!(count_probes(&m2, "s0"), 1);
}

#[test]
fn dropping_the_manager_closes_stores() {
    let dir = tempfile::tempdir().unwrap();
    {
        let m = manager(dir.path(), 3);
        m.with_connection("d", |c| {
            c.query("CREATE (:Probe {n: 1})")?;
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(count_probes(&manager(dir.path(), 3), "d"), 1);
}

/// Prints the cost of a cold open and of a cached access. Run with `--nocapture` to see it.
#[test]
fn open_and_access_cost() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 4);
    let t = Instant::now();
    for i in 0..20 {
        m.store(&format!("new-{i}")).unwrap(); // created: schema applied
    }
    let create = t.elapsed() / 20;
    m.shutdown().unwrap();
    let m = manager(dir.path(), 64);
    let t = Instant::now();
    for i in 0..20 {
        m.store(&format!("new-{i}")).unwrap(); // existing, cold
    }
    let cold = t.elapsed() / 20;
    let t = Instant::now();
    for _ in 0..1000 {
        m.store("new-0").unwrap();
    }
    let hit = t.elapsed() / 1000;
    let s = m.store("new-0").unwrap();
    let t = Instant::now();
    for _ in 0..1000 {
        s.connect().unwrap();
    }
    let connect = t.elapsed() / 1000;
    println!("create {create:?}, cold open {cold:?}, cache hit {hit:?}, connect {connect:?}");
}

#[test]
fn reserved_device_names_are_refused_but_lookalikes_are_not() {
    for n in 1..=9 {
        assert!(validate_student_id(&format!("com{n}")).is_err());
        assert!(validate_student_id(&format!("lpt{n}")).is_err());
    }
    for bad in ["con", "prn", "aux", "nul"] {
        assert!(validate_student_id(bad).is_err());
    }
    for ok in ["com0", "com10", "lpt", "console", "nul2", "con-1"] {
        validate_student_id(ok).unwrap();
    }
}

#[test]
fn a_live_connection_keeps_its_store_from_being_evicted() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 1);
    let mut c = m.store("a").unwrap().connect().unwrap(); // the Arc<Store> is a temporary
    m.store("b").unwrap(); // would have evicted a while c still held its file lock
    m.store("a").unwrap(); // used to fail with `storage locked`
    c.query("CREATE (:Probe {n: 1})").unwrap();
    drop(c);
    m.store("c").unwrap(); // now a is idle and can go
    assert_eq!(count_probes(&m, "a"), 1);
}

#[test]
fn evict_racing_reopen_never_loses_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 1);
    let next = AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..8 {
            let (m, next) = (&m, &next);
            sc.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= 2000 {
                        break;
                    }
                    let id = format!("race-{}", (i * 7 + i / 3) % 3);
                    m.with_connection(&id, |c| {
                        c.query("CREATE (:Probe {n: 1})")?;
                        Ok(())
                    })
                    .unwrap_or_else(|e| panic!("{id}: {e}"));
                }
            });
        }
    });
    let total: i64 = (0..3).map(|i| count_probes(&m, &format!("race-{i}"))).sum();
    assert_eq!(total, 2000);
}

#[test]
fn eviction_budget_is_not_spent_on_held_stores() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 2);
    let a = m.store("a").unwrap(); // oldest, and held
    m.store("b").unwrap();
    m.store("c").unwrap();
    m.store("d").unwrap(); // over by two: b and c go, a is skipped
    assert_eq!(m.cached(), 2);
    assert!(std::sync::Arc::ptr_eq(&a, &m.store("a").unwrap()));
}

#[test]
fn a_failed_open_leaves_no_slot() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 4);
    std::fs::create_dir(dir.path().join("broken.rl")).unwrap(); // not a store
    assert!(m.store("broken").is_err());
    assert_eq!(m.cached(), 0);
}

#[test]
fn students_lists_only_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 4);
    m.store("ann").unwrap();
    std::fs::create_dir(dir.path().join("dir.rl")).unwrap();
    std::fs::write(dir.path().join("Bad.rl"), b"").unwrap();
    std::fs::write(dir.path().join("notes.txt"), b"").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("ann.rl"), dir.path().join("sym.rl")).unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("missing.rl"),
            dir.path().join("dangling.rl"),
        )
        .unwrap();
    }
    assert_eq!(m.students().unwrap(), vec!["ann"]);
}

#[test]
fn existing_store_never_creates_or_evicts_on_miss() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 1);
    let ann = m.store("ann").unwrap();

    assert!(m.existing_store("missing").unwrap().is_none());
    assert!(!dir.path().join("missing.rl").exists());
    // Must not evict ann or leave an empty slot behind.
    assert_eq!(m.cached(), 1);
    assert!(std::sync::Arc::ptr_eq(&ann, &m.store("ann").unwrap()));

    std::fs::create_dir(dir.path().join("dir.rl")).unwrap();
    assert!(m.existing_store("dir").unwrap().is_none());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("ann.rl"), dir.path().join("sym.rl")).unwrap();
        assert!(m.existing_store("sym").unwrap().is_none());
    }

    // Works both when cached and when cold on disk.
    assert!(std::sync::Arc::ptr_eq(
        &ann,
        &m.existing_store("ann").unwrap().unwrap()
    ));
    drop(ann);
    m.shutdown().unwrap();

    let m2 = manager(dir.path(), 1);
    assert!(m2.existing_store("ann").unwrap().is_some());
    assert!(m2.existing_store("missing").unwrap().is_none());
}

#[test]
fn the_zone_check_matches_what_store_creation_accepts() {
    for ok in [
        "UTC",
        "Asia/Kolkata",
        "Etc/GMT+5",
        "America/Argentina/Buenos_Aires",
    ] {
        schema::check_timezone(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    // jiff takes these (any case, its own aliases); Relate, and so store creation, does not.
    for bad in [
        "asia/kolkata",
        "ASIA/KOLKATA",
        "posixrules",
        "Factory",
        "Mars/Base",
        "",
    ] {
        assert!(
            matches!(schema::check_timezone(bad), Err(Error::BadTimezone(_))),
            "{bad}"
        );
    }
}

#[test]
fn a_store_that_cannot_be_created_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    // A config zone jiff accepts and Relate refuses: the open fails after the file was begun.
    let config = StoreConfig {
        timezone: "posixrules".into(),
        ..StoreConfig::default()
    };
    let m = StoreManager::new(dir.path(), 4, config).unwrap();
    assert!(matches!(m.store("kol"), Err(Error::BadTimezone(_))));
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    // Lifecycle locks are stable empty coordination files, not student stores, and cannot
    // be unlinked safely while another process might hold or wait on one.
    assert_eq!(left, vec![std::ffi::OsString::from(".lifecycle")]);
    assert_eq!(
        std::fs::metadata(dir.path().join(".lifecycle/kol"))
            .unwrap()
            .len(),
        0
    );
    assert!(m.students().unwrap().is_empty());
    assert!(m.existing_store("kol").unwrap().is_none());
    assert_eq!(m.cached(), 0);
    // A good manager then creates it with its own zone.
    let good = manager(dir.path(), 4);
    assert_eq!(good.store("kol").unwrap().meta().timezone, "UTC");
    // store_in_zone refuses a zone Relate does not know before creating anything.
    assert!(matches!(
        good.store_in_zone("lee", Some("asia/kolkata")),
        Err(Error::BadTimezone(_))
    ));
    assert_eq!(good.students().unwrap(), vec!["kol".to_string()]);
    let z = good.store_in_zone("lee", Some("Asia/Kolkata")).unwrap();
    assert_eq!(z.meta().timezone, "Asia/Kolkata");
}

#[test]
fn deletion_marker_blocks_reopen_and_keeps_open_store_intact() {
    let dir = tempfile::tempdir().unwrap();
    let m = manager(dir.path(), 2);
    let held = m.store("gh-1").unwrap();
    m.store("gh-2").unwrap();
    std::fs::write(dir.path().join("gh-1.rl.extra"), b"sidecar").unwrap();
    m.begin_deletion("gh-1").unwrap();
    assert!(matches!(
        m.store("gh-1"),
        Err(keystone::Error::AccountDeleting)
    ));
    assert!(matches!(
        m.remove_deleted_store("gh-1"),
        Err(keystone::Error::StoreInUse)
    ));
    assert!(dir.path().join("gh-1.rl").exists());
    drop(held);
    m.remove_deleted_store("gh-1").unwrap();
    assert!(!dir.path().join("gh-1.rl").exists());
    assert!(!dir.path().join("gh-1.rl.extra").exists());
    assert!(dir.path().join("gh-2.rl").exists());
    assert_eq!(m.pending_deletions().unwrap(), vec!["gh-1"]);
    m.clear_deletion("gh-1").unwrap();
    assert!(m.store("gh-1").is_ok());
}

#[test]
fn deletion_refuses_store_open_in_another_manager() {
    let dir = tempfile::tempdir().unwrap();
    let owner = manager(dir.path(), 2);
    let held = owner.store("gh-3").unwrap();
    let deleter = manager(dir.path(), 2);
    deleter.begin_deletion("gh-3").unwrap();
    assert!(matches!(
        deleter.remove_deleted_store("gh-3"),
        Err(keystone::Error::StoreInUse)
    ));
    assert!(dir.path().join("gh-3.rl").exists());
    drop(held);
    owner.shutdown().unwrap();
    deleter.remove_deleted_store("gh-3").unwrap();
    assert!(!dir.path().join("gh-3.rl").exists());
}

#[test]
fn deletion_waits_for_shared_filesystem_read_lease() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path(), 2);
    let held = manager.store("gh-4").unwrap();
    manager.begin_deletion("gh-4").unwrap();
    let snapshot = manager.lifecycle_read_lease("gh-4").unwrap();
    drop(held);
    assert!(matches!(
        manager.remove_deleted_store("gh-4"),
        Err(keystone::Error::StoreInUse)
    ));
    assert!(dir.path().join("gh-4.rl").exists());
    drop(snapshot);
    manager.remove_deleted_store("gh-4").unwrap();
    manager.clear_deletion("gh-4").unwrap();
    assert!(!dir.path().join("gh-4.rl").exists());
}

#[test]
fn malformed_deletion_marker_does_not_block_recovery_list() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path(), 2);
    std::fs::create_dir_all(dir.path().join(".deletions")).unwrap();
    std::fs::write(dir.path().join(".deletions/bad!"), b"").unwrap();
    assert!(manager.pending_deletions().unwrap().is_empty());
}
