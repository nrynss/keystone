//! The store manager: one `.rl` file per student, with an LRU cache of open databases.
//!
//! # Student ids
//!
//! A student id names the file (`<data_dir>/<id>.rl`), so it is validated before it touches the
//! filesystem: 1 to 64 characters, ASCII lowercase letters, digits, `-` and `_` only, and the first
//! character a letter or digit. No dots, slashes, backslashes, spaces or uppercase letters, so an
//! id can never contain a path separator or `..`, never be a hidden file, and two ids never
//! collide on a case-insensitive filesystem. Anything else is [`Error::BadStudentId`].
//!
//! # Concurrency and eviction
//!
//! * [`StoreManager::store`] returns an `Arc<Store>`. A [`Store`] owns the `Database` (which is
//!   `Send + Sync`); a caller turns it into a [`Connection`] with [`Store::connect`]. A
//!   `Connection` must stay on one thread, so every thread asks for its own; nothing here shares
//!   one. [`StoreManager::with_connection`] does both steps for a single request.
//! * The cache is a map from id to a *slot*. One short global mutex guards the map and the LRU
//!   order and is never held while a store is opened, queried or checkpointed. Each slot has its
//!   own mutex, held only while that one store is being opened or closed. So two threads asking
//!   for the same cold student open it once (the second waits on the slot and shares the result),
//!   while requests for different students open and run fully in parallel.
//! * Eviction drops only the cache's reference. A store whose `Arc<Store>` is still held by a
//!   running request is never evicted: it is skipped and the cache goes briefly over capacity
//!   instead (a soft cap). This matters because a `.rl` file is locked whole by its writer: if an
//!   in-use store were dropped from the cache, the next request for that student would try to
//!   open a second `Database` on the same file and fail on the lock. A store with no outside
//!   handles is checkpointed and closed (the lock released) while its slot mutex is held, so a
//!   thread that wants it back waits for the close to finish and then reopens it.
//! * A store whose file another process holds (Relate's `Locked`: a `serve --stdio` session for
//!   that student, say) fails to open with [`Error::StoreInUse`], which names no path. Nothing is
//!   cached, so a later request tries again and succeeds once that process has let go.
//! * [`StoreManager::shutdown`] checkpoints every cached store and empties the cache. Handles still
//!   held by callers keep working until dropped; no new store can be opened afterwards
//!   ([`Error::StoreManagerClosed`]).

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use relate::{Connection, Database};

use crate::schema::{self, Meta, StoreConfig};
use crate::{Error, Result};
use tokio_util::sync::CancellationToken;

/// Longest student id, in characters.
pub const MAX_STUDENT_ID_LEN: usize = 64;

/// Windows device names: a file called `con.rl` still opens the device there.
const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Whether `path` exists as a regular file (does not follow symlinks, matching
/// [`StoreManager::students`]).
pub(crate) fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn snapshot_cancelled() -> Error {
    Error::Io {
        path: "snapshot".into(),
        source: std::io::Error::new(std::io::ErrorKind::Interrupted, "snapshot cancelled"),
    }
}

/// Whether `e` is Relate refusing to open a file whose lock another `Database` (in practice,
/// another process) holds: `relate::Error::Locked`, with or without a source span.
fn is_store_locked(e: &Error) -> bool {
    matches!(e, Error::Relate(r) if matches!(r.unlocated(), relate::Error::Locked(_)))
}

/// Checks a student id against the format in the module docs.
pub fn validate_student_id(id: &str) -> Result<()> {
    let bad = |why: &'static str| Error::BadStudentId {
        id: id.chars().take(80).collect(),
        why,
    };
    if id.is_empty() {
        return Err(bad("empty"));
    }
    if id.len() > MAX_STUDENT_ID_LEN {
        return Err(bad("longer than 64 characters"));
    }
    if RESERVED.contains(&id) {
        return Err(bad("a reserved Windows device name"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(bad("only a-z, 0-9, '-' and '_' are allowed"));
    }
    if !id.as_bytes()[0].is_ascii_alphanumeric() {
        return Err(bad("must start with a letter or digit"));
    }
    Ok(())
}

/// Removes what a failed creation left at `path` (the `.rl` file and any sidecar named after it).
fn discard_new_store(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let n = entry.file_name();
        let Some(n) = n.to_str() else { continue };
        if n == name || n.starts_with(&format!("{name}-")) || n.starts_with(&format!("{name}.")) {
            let p = entry.path();
            let removed = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                std::fs::remove_dir_all(&p)
            } else {
                std::fs::remove_file(&p)
            };
            if let Err(e) = removed {
                tracing::warn!(path = %p.display(), error = %e, "could not remove a failed new store");
            }
        }
    }
}

#[derive(Default)]
struct ConnectionGate {
    state: Mutex<(usize, bool)>,
    changed: Condvar,
}
struct ConnectionPermit(Arc<ConnectionGate>);
struct ExclusivePermit<'a>(&'a ConnectionGate);
impl ConnectionGate {
    fn enter(self: &Arc<Self>) -> ConnectionPermit {
        let mut state = lock(&self.state);
        while state.1 {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.0 += 1;
        ConnectionPermit(self.clone())
    }
    fn exclusive_cancellable(&self, stop: &CancellationToken) -> Option<ExclusivePermit<'_>> {
        let mut state = lock(&self.state);
        while state.1 {
            if stop.is_cancelled() {
                return None;
            }
            state = self
                .changed
                .wait_timeout(state, std::time::Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if stop.is_cancelled() {
            return None;
        }
        state.1 = true;
        while state.0 != 0 {
            if stop.is_cancelled() {
                state.1 = false;
                self.changed.notify_all();
                return None;
            }
            state = self
                .changed
                .wait_timeout(state, std::time::Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Some(ExclusivePermit(self))
    }
}
impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.0 -= 1;
        if state.0 == 0 {
            self.0.changed.notify_all();
        }
    }
}
impl Drop for ExclusivePermit<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).1 = false;
        self.0.changed.notify_all();
    }
}

/// One open student store, shared by `Arc`. Dropping the last handle closes the database.
pub struct Store {
    id: String,
    path: PathBuf,
    db: Database,
    meta: Meta,
    gate: Arc<ConnectionGate>,
    // Held until the database closes, including eviction and shutdown.
    _lifecycle: std::fs::File,
}

impl Store {
    pub fn student_id(&self) -> &str {
        &self.id
    }

    /// The store's Meta node as read when it was opened.
    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    pub(crate) fn snapshot_copy_cancellable(
        &self,
        out: &mut std::fs::File,
        stop: &CancellationToken,
    ) -> Result<()> {
        let _exclusive = self
            .gate
            .exclusive_cancellable(stop)
            .ok_or_else(snapshot_cancelled)?;
        if stop.is_cancelled() {
            return Err(snapshot_cancelled());
        }
        self.db.checkpoint()?;
        let path = self.db_path();
        let mut input = std::fs::File::open(path).map_err(|source| Error::Io {
            path: path.display().to_string(),
            source,
        })?;
        let mut buf = [0u8; 65536];
        loop {
            if stop.is_cancelled() {
                return Err(snapshot_cancelled());
            }
            let n = std::io::Read::read(&mut input, &mut buf).map_err(|source| Error::Io {
                path: path.display().to_string(),
                source,
            })?;
            if n == 0 {
                break;
            }
            std::io::Write::write_all(out, &buf[..n]).map_err(|source| Error::Io {
                path: "snapshot staging".into(),
                source,
            })?;
        }
        Ok(())
    }

    fn db_path(&self) -> &Path {
        &self.path
    }

    /// A new connection. A `Connection` must not be shared across threads: call this once per
    /// thread (or per request). The returned guard keeps the store alive, so the cache will not
    /// evict (and release the file lock of) a store while a connection to it exists.
    pub fn connect(self: &Arc<Self>) -> Result<StoreConn> {
        let permit = self.gate.enter();
        let conn = self.db.connect()?;
        Ok(StoreConn {
            conn,
            _permit: permit,
            _store: self.clone(),
        })
    }
}

/// A [`Connection`] that also holds its [`Store`]. Derefs to `Connection`.
pub struct StoreConn {
    // Declared first so it drops first: the connection goes before the store handle.
    conn: Connection,
    _permit: ConnectionPermit,
    _store: Arc<Store>,
}

impl Deref for StoreConn {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl DerefMut for StoreConn {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

#[derive(Default)]
struct Slot {
    store: Mutex<Option<Arc<Store>>>,
}

#[derive(Default)]
struct Inner {
    opened: bool,
    slots: HashMap<String, (Arc<Slot>, u64)>,
    tick: u64,
}

/// Opens, caches and closes one `.rl` store per student under a data directory.
pub struct StoreManager {
    dir: PathBuf,
    config: StoreConfig,
    capacity: usize,
    inner: Mutex<Inner>,
    closed: AtomicBool,
    quotas: std::sync::OnceLock<(usize, usize)>,
    admission: Mutex<()>,
}

/// Exclusive account fence held from deletion admission through auth and store cleanup.
pub struct DeletionLease {
    student: String,
    file: std::fs::File,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StoreManager {
    /// A manager over `dir` (created if missing) that keeps at most `capacity` stores open
    /// (at least 1). `config` is used for stores created here; existing stores keep their own.
    pub fn new(dir: impl AsRef<Path>, capacity: usize, config: StoreConfig) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir).map_err(|source| Error::Io {
            path: dir.display().to_string(),
            source,
        })?;
        Ok(Self {
            dir,
            config,
            capacity: capacity.max(1),
            inner: Mutex::new(Inner::default()),
            closed: AtomicBool::new(false),
            quotas: std::sync::OnceLock::new(),
            admission: Mutex::new(()),
        })
    }

    /// Configure public-mode store count and logical byte limits before opening stores.
    pub fn set_quotas(&self, stores: usize, bytes: usize) -> std::result::Result<(), String> {
        let inner = lock(&self.inner);
        if let Some(current) = self.quotas.get() {
            return if *current == (stores, bytes) {
                Ok(())
            } else {
                Err("store quotas already configured differently".into())
            };
        }
        if inner.opened {
            return Err("configure public store quotas before opening any stores".into());
        }
        self.quotas
            .set((stores, bytes))
            .map_err(|_| "store quotas already configured".to_string())
    }

    /// The `.rl` path for a student, after validating the id. Does not open or create anything.
    pub fn path_for(&self, student: &str) -> Result<PathBuf> {
        validate_student_id(student)?;
        Ok(self.dir.join(format!("{student}.rl")))
    }

    /// The ids of the students that have a `.rl` file in the data directory, sorted. Reads the
    /// directory only: opens and creates nothing. Only regular files count (not directories or symlinks), and names that are not valid ids are skipped.
    pub fn students(&self) -> Result<Vec<String>> {
        let io = |source| Error::Io {
            path: self.dir.display().to_string(),
            source,
        };
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(&self.dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            // Regular files only: `file_type` does not follow symlinks, so a directory or a
            // symlink called `x.rl` is not a student.
            if !entry.file_type().map_err(io)?.is_file() {
                continue;
            }
            let name = entry.file_name();
            if let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".rl"))
                && validate_student_id(id).is_ok()
            {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Cross-manager lifecycle lock, separate from the Relate file so it stays held while the
    /// database is closed and unlinked. Lock files are stable and must never be removed.
    fn lifecycle_lock(&self, student: &str) -> Result<std::fs::File> {
        validate_student_id(student)?;
        let dir = self.dir.join(".lifecycle");
        let io = |source| Error::Io {
            path: dir.display().to_string(),
            source,
        };
        std::fs::create_dir_all(&dir).map_err(io)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(student))
            .map_err(io)?;
        file.try_lock().map_err(|source| match source {
            std::fs::TryLockError::WouldBlock => Error::StoreInUse,
            std::fs::TryLockError::Error(source) => io(source),
        })?;
        Ok(file)
    }

    /// Separate fence for filesystem readers such as snapshot copies. Store ownership continues
    /// to use `.lifecycle`; this fence lets snapshots share access without changing the existing
    /// one-manager-per-store admission behavior.
    fn deletion_fence(&self, student: &str, exclusive: bool) -> Result<std::fs::File> {
        validate_student_id(student)?;
        let dir = self.dir.join(".deletion-fences");
        let io = |source| Error::Io {
            path: dir.display().to_string(),
            source,
        };
        std::fs::create_dir_all(&dir).map_err(io)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(student))
            .map_err(io)?;
        if exclusive {
            file.try_lock().map_err(|source| match source {
                std::fs::TryLockError::WouldBlock => Error::StoreInUse,
                std::fs::TryLockError::Error(source) => io(source),
            })?;
        } else {
            file.try_lock_shared().map_err(|source| match source {
                std::fs::TryLockError::WouldBlock => Error::StoreInUse,
                std::fs::TryLockError::Error(source) => io(source),
            })?;
        }
        Ok(file)
    }

    fn deletion_fence_wait(&self, student: &str) -> Result<std::fs::File> {
        validate_student_id(student)?;
        let dir = self.dir.join(".deletion-fences");
        let io = |source| Error::Io {
            path: dir.display().to_string(),
            source,
        };
        std::fs::create_dir_all(&dir).map_err(io)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(student))
            .map_err(io)?;
        file.lock().map_err(io)?;
        Ok(file)
    }

    fn deletion_dir(&self) -> PathBuf {
        self.dir.join(".deletions")
    }

    fn snapshot_publication_lease(&self, exclusive: bool) -> Result<std::fs::File> {
        let path = self.dir.join(".snapshot-publication");
        let io = |source| Error::Io {
            path: path.display().to_string(),
            source,
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io)?;
        if exclusive {
            file.lock().map_err(io)?;
        } else {
            file.lock_shared().map_err(io)?;
        }
        Ok(file)
    }

    /// Shared guard held from account enumeration through snapshot manifest publication.
    pub fn snapshot_publication_read_lease(&self) -> Result<std::fs::File> {
        self.snapshot_publication_lease(false)
    }

    /// Cancellable form for snapshot workers waiting behind account deletion.
    pub fn snapshot_publication_read_lease_cancellable(
        &self,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Result<std::fs::File> {
        let path = self.dir.join(".snapshot-publication");
        let io = |source| Error::Io {
            path: path.display().to_string(),
            source,
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io)?;
        loop {
            if stop.is_cancelled() {
                return Err(Error::StoreManagerClosed);
            }
            match file.try_lock_shared() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::Error(source)) => return Err(io(source)),
            }
        }
    }

    /// Exclusive guard held from deletion admission through marker clear.
    pub fn snapshot_publication_delete_lease(&self) -> Result<std::fs::File> {
        let path = self.dir.join(".snapshot-publication");
        let io = |source| Error::Io {
            path: path.display().to_string(),
            source,
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io)?;
        file.try_lock().map_err(|source| match source {
            std::fs::TryLockError::WouldBlock => Error::StoreInUse,
            std::fs::TryLockError::Error(source) => io(source),
        })?;
        Ok(file)
    }

    /// Whether a durable deletion marker exists. Invalid ids are never used as paths.
    pub fn deletion_pending(&self, student: &str) -> Result<bool> {
        validate_student_id(student)?;
        match std::fs::symlink_metadata(self.deletion_dir().join(student)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(Error::Io {
                path: self.deletion_dir().display().to_string(),
                source,
            }),
        }
    }

    /// Durably blocks store admission before credentials are revoked. The slot lock orders this
    /// marker against an open already in progress. A marker must remain until recovery completes.
    pub fn begin_deletion(&self, student: &str) -> Result<DeletionLease> {
        validate_student_id(student)?;
        let fence = self.deletion_fence_wait(student)?;
        self.write_deletion_marker(student)?;
        Ok(DeletionLease {
            student: student.to_string(),
            file: fence,
        })
    }

    pub fn acquire_deletion_lease(&self, student: &str) -> Result<DeletionLease> {
        validate_student_id(student)?;
        let fence = self.deletion_fence(student, true)?;
        Ok(DeletionLease {
            student: student.to_string(),
            file: fence,
        })
    }

    pub fn mark_deletion(&self, lease: &DeletionLease) -> Result<()> {
        self.validate_deletion_lease(lease, false)?;
        self.write_deletion_marker(&lease.student)
    }

    fn write_deletion_marker(&self, student: &str) -> Result<()> {
        let slot = {
            let mut inner = lock(&self.inner);
            inner
                .slots
                .entry(student.to_string())
                .or_insert_with(|| (Arc::default(), 0))
                .0
                .clone()
        };
        let _guard = lock(&slot.store);
        let dir = self.deletion_dir();
        let io = |source| Error::Io {
            path: dir.display().to_string(),
            source,
        };
        std::fs::create_dir_all(&dir).map_err(io)?;
        std::fs::File::open(&self.dir)
            .and_then(|d| d.sync_all())
            .map_err(io)?;
        let marker = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(student))
            .map_err(io)?;
        marker.sync_all().map_err(io)?;
        std::fs::File::open(&dir)
            .and_then(|d| d.sync_all())
            .map_err(io)?;
        Ok(())
    }

    /// Close an idle cached store and remove its file and sidecars. Never unlink a store while
    /// another handle is alive. On any error the marker remains for retry after restart.
    pub fn remove_deleted_store(&self, student: &str) -> Result<()> {
        let _fence = self.deletion_fence(student, true)?;
        self.remove_deleted_store_inner(student)
    }

    /// Remove a store under the exclusive lease returned by [`Self::begin_deletion`].
    pub fn remove_deleted_store_with_lease(&self, lease: &DeletionLease) -> Result<()> {
        self.validate_deletion_lease(lease, true)?;
        self.remove_deleted_store_inner(&lease.student)
    }

    fn remove_deleted_store_inner(&self, student: &str) -> Result<()> {
        let path = self.path_for(student)?;
        if !self.deletion_pending(student)? {
            return Err(Error::AccountDeleting);
        }
        let slot = {
            let mut inner = lock(&self.inner);
            inner
                .slots
                .entry(student.to_string())
                .or_insert_with(|| (Arc::default(), 0))
                .0
                .clone()
        };
        let mut guard = lock(&slot.store);
        if guard.as_ref().is_some_and(|s| Arc::strong_count(s) > 1) {
            return Err(Error::StoreInUse);
        }
        *guard = None;
        // The stable lifecycle lock excludes current StoreManagers. Relate's reset operation
        // takes its own exclusive bundle lease, which also excludes owners that bypassed this
        // manager (for example, an older Keystone binary), through the unlink itself.
        let _lifecycle = self.lifecycle_lock(student)?;
        relate_storage::reset_uri(path.to_string_lossy().as_ref(), None).map_err(|e| {
            if matches!(e.unlocated(), relate::Error::Locked(_)) {
                Error::StoreInUse
            } else {
                Error::Relate(e)
            }
        })?;
        let io = |source| Error::Io {
            path: self.dir.display().to_string(),
            source,
        };
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("validated id");
        for entry in std::fs::read_dir(&self.dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let filename = entry.file_name();
            let Some(n) = filename.to_str() else { continue };
            // Relate reset_uri already removed the primary bundle while holding the exclusive
            // Relate lease. Never sweep that name again: a legacy process may reopen it after
            // the lease is released while Keystone removes its own sidecars.
            if n == name
                || (!n.starts_with(&format!("{name}-")) && !n.starts_with(&format!("{name}.")))
            {
                continue;
            }
            // reset_uri already removed the Relate bundle under its exclusive lease. Here only
            // Keystone-owned sidecars and any Relate files it leaves beside a successful reset
            // are removed. A failed unlink leaves the durable deletion marker for retry.
            let ty = entry.file_type().map_err(io)?;
            if ty.is_dir() {
                std::fs::remove_dir_all(entry.path()).map_err(io)?;
            } else {
                std::fs::remove_file(entry.path()).map_err(io)?;
            }
        }
        std::fs::File::open(&self.dir)
            .and_then(|d| d.sync_all())
            .map_err(io)?;
        Ok(())
    }

    /// Pending ids, for recovery before accepting requests.
    pub fn pending_deletions(&self) -> Result<Vec<String>> {
        let dir = self.deletion_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(source) => {
                return Err(Error::Io {
                    path: dir.display().to_string(),
                    source,
                });
            }
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| Error::Io {
                path: dir.display().to_string(),
                source,
            })?;
            let name = match entry.file_name().into_string() {
                Ok(name) => name,
                Err(_) => {
                    tracing::warn!(path = %entry.path().display(), "ignoring malformed account deletion marker name");
                    continue;
                }
            };
            if validate_student_id(&name).is_err() {
                tracing::warn!(name, "ignoring malformed account deletion marker name");
                continue;
            }
            ids.push(name);
        }
        Ok(ids)
    }

    /// Clear a completed marker only when no pre-deletion requests can exist (startup recovery).
    pub fn clear_deletion(&self, student: &str) -> Result<()> {
        validate_student_id(student)?;
        let _lease = self.deletion_fence(student, true)?;
        self.clear_deletion_marker(student)
    }

    /// Clear the marker while retaining the account's deletion fence.
    pub fn clear_deletion_with_lease(&self, lease: DeletionLease) -> Result<()> {
        self.validate_deletion_lease(&lease, true)?;
        self.clear_deletion_marker(&lease.student)
    }

    fn validate_deletion_lease(&self, lease: &DeletionLease, require_marker: bool) -> Result<()> {
        let _ = &lease.file;
        if require_marker && !self.deletion_pending(&lease.student)? {
            return Err(Error::AccountDeleting);
        }
        Ok(())
    }

    fn clear_deletion_marker(&self, student: &str) -> Result<()> {
        let dir = self.deletion_dir();
        let io = |source| Error::Io {
            path: dir.display().to_string(),
            source,
        };
        std::fs::remove_file(dir.join(student)).map_err(io)?;
        std::fs::File::open(&dir)
            .and_then(|d| d.sync_all())
            .map_err(io)?;
        Ok(())
    }

    /// Shared lease for an operation reading/copying an account's filesystem state. Deletion
    /// waits for existing readers, then excludes new readers until the marker is cleared.
    pub fn lifecycle_read_lease(&self, student: &str) -> Result<std::fs::File> {
        self.deletion_fence(student, false)
    }

    /// Acquire a read lease for auth writes that are valid only while the account is not being
    /// deleted. Callers must check `deletion_pending` while this lease is held.
    pub fn account_admission_lease(&self, student: &str) -> Result<std::fs::File> {
        self.lifecycle_read_lease(student)
    }

    /// Number of stores currently held by the cache (may briefly exceed the capacity while
    /// in-use stores cannot be evicted).
    pub fn cached(&self) -> usize {
        lock(&self.inner).slots.len()
    }

    /// The config new stores are created with.
    pub fn config(&self) -> &StoreConfig {
        &self.config
    }

    /// The student's store, opening (and creating, if new) it when it is not cached.
    pub fn store(&self, student: &str) -> Result<Arc<Store>> {
        match self.open(student, true, &self.config)? {
            Some(store) => Ok(store),
            None => unreachable!("open with create always returns a store"),
        }
    }

    /// [`Self::store`], but a store created by this call gets the IANA zone `timezone` instead
    /// of the manager's (`None`: the manager's). An existing store keeps its own zone: the zone
    /// only matters on creation. An unknown zone is [`Error::BadTimezone`] and creates nothing.
    pub fn store_in_zone(&self, student: &str, timezone: Option<&str>) -> Result<Arc<Store>> {
        let Some(tz) = timezone else {
            return self.store(student);
        };
        schema::check_timezone(tz)?;
        let config = StoreConfig {
            timezone: tz.to_string(),
            ..self.config.clone()
        };
        match self.open(student, true, &config)? {
            Some(store) => Ok(store),
            None => unreachable!("open with create always returns a store"),
        }
    }

    /// The student's store if it already exists (cached, or a regular `.rl` file on disk), else
    /// `None`. Never creates a file on a miss or non-regular file (symlinks included).
    ///
    /// Note: Relate's `Database::open` has no open-without-create flag, so a file deleted in the
    /// microsecond between the `symlink_metadata` check under the slot lock and `schema::open`
    /// would still create a fresh empty store; closing that tiny window requires an upstream flag.
    pub fn existing_store(&self, student: &str) -> Result<Option<Arc<Store>>> {
        self.open(student, false, &self.config)
    }

    fn open(
        &self,
        student: &str,
        create: bool,
        config: &StoreConfig,
    ) -> Result<Option<Arc<Store>>> {
        let path = self.path_for(student)?;
        if self.deletion_pending(student)? {
            return Err(Error::AccountDeleting);
        }
        // Fast path for non-creating callers: return an already-cached store (bumping LRU), or
        // return None without inserting a slot or evicting anything when no regular file exists.
        if !create {
            let cached_slot = {
                let mut inner = lock(&self.inner);
                if self.closed.load(Ordering::SeqCst) {
                    return Err(Error::StoreManagerClosed);
                }
                let next_tick = inner.tick + 1;
                if let Some((slot, used)) = inner.slots.get_mut(student) {
                    *used = next_tick;
                    let slot = slot.clone();
                    inner.tick = next_tick;
                    Some(slot)
                } else {
                    None
                }
            };
            if let Some(slot) = cached_slot {
                let guard = lock(&slot.store);
                if self.deletion_pending(student)? {
                    return Err(Error::AccountDeleting);
                }
                if self.closed.load(Ordering::SeqCst) {
                    return Err(Error::StoreManagerClosed);
                }
                if let Some(store) = guard.as_ref() {
                    return Ok(Some(store.clone()));
                }
                drop(guard);
                if !is_regular_file(&path) {
                    self.forget_if_idle(student, &slot);
                    return Ok(None);
                }
            } else if !is_regular_file(&path) {
                return Ok(None);
            }
        }
        let (slot, victims) = {
            let mut inner = lock(&self.inner);
            if self.closed.load(Ordering::SeqCst) {
                return Err(Error::StoreManagerClosed);
            }
            inner.opened = true;
            inner.tick += 1;
            let tick = inner.tick;
            let entry = inner
                .slots
                .entry(student.to_string())
                .or_insert_with(|| (Arc::default(), tick));
            entry.1 = tick;
            let slot = entry.0.clone();
            let victims = self.pick_victims(&inner, student);
            (slot, victims)
        };
        for (id, victim) in victims {
            self.evict(&id, &victim);
        }
        let mut guard = lock(&slot.store);
        if self.deletion_pending(student)? {
            return Err(Error::AccountDeleting);
        }
        // Checked with the slot lock held. `shutdown` sets `closed` first and only then takes
        // each slot's lock to collect its store, so either we see `closed` here, or our open
        // finishes before `shutdown` can lock this slot and it collects (and checkpoints) the
        // store we put in. An open can never finish after `shutdown` has drained the slot.
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::StoreManagerClosed);
        }
        if let Some(store) = guard.as_ref() {
            return Ok(Some(store.clone()));
        }
        if !create && !is_regular_file(&path) {
            drop(guard);
            self.forget_if_idle(student, &slot); // do not leave an empty slot behind
            return Ok(None);
        }
        // Only new stores contend for admission; retain the lock until creation finishes.
        let _admission = if create && !is_regular_file(&path) && self.quotas.get().is_some() {
            Some(lock(&self.admission))
        } else {
            None
        };
        if _admission.is_some()
            && let Some((max, _)) = self.quotas.get()
            && !is_regular_file(&path)
            && self.students()?.len() >= *max
        {
            drop(guard);
            self.forget_if_idle(student, &slot);
            return Err(Error::StoreQuota);
        }
        let lifecycle = match self.lifecycle_lock(student) {
            Ok(lock) => lock,
            Err(error) => {
                drop(guard);
                self.forget_if_idle(student, &slot);
                return Err(error);
            }
        };
        // A different manager may have created the marker while we waited for admission.
        if self.deletion_pending(student)? {
            return Err(Error::AccountDeleting);
        }
        let existed = std::fs::symlink_metadata(&path).is_ok();
        let (db, meta) = match schema::open_with_limit(
            &path,
            config,
            self.quotas.get().map(|(_, bytes)| *bytes as u64),
        ) {
            Ok(opened) => opened,
            Err(e) => {
                let locked = is_store_locked(&e);
                // Creation is all or nothing: a store this call began (the file did not exist)
                // and could not finish is removed, so no half-made store is left for a later
                // open (the dashboard's, say) to complete with other settings. The `Database`
                // was dropped inside `schema::open`, releasing the file; the slot lock is held.
                // A locked file is another process's (it created the file meanwhile), never
                // ours to remove.
                if !existed && !locked {
                    discard_new_store(&path);
                }
                drop(guard);
                self.forget_if_idle(student, &slot); // do not leave an empty slot behind
                // Relate's lock error names the file; callers get a typed error without it.
                return Err(if locked { Error::StoreInUse } else { e });
            }
        };
        let store = Arc::new(Store {
            id: student.to_string(),
            path,
            db,
            meta,
            gate: Arc::default(),
            _lifecycle: lifecycle,
        });
        *guard = Some(store.clone());
        Ok(Some(store))
    }

    /// Runs `f` with a fresh connection to the student's store. The store is held (so it cannot
    /// be evicted) until `f` returns.
    pub fn with_connection<T>(
        &self,
        student: &str,
        f: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let store = self.store(student)?;
        let mut conn = store.connect()?;
        f(&mut conn)
    }

    /// Least recently used slots, beyond the capacity, that nothing else holds. Called with the
    /// global lock held; `keep` is the id being requested. The returned clones are re-checked in
    /// [`Self::evict`], so a store someone grabs in between is left alone.
    fn pick_victims(&self, inner: &Inner, keep: &str) -> Vec<(String, Arc<Slot>)> {
        let over = inner.slots.len().saturating_sub(self.capacity);
        if over == 0 {
            return Vec::new();
        }
        let mut order: Vec<_> = inner
            .slots
            .iter()
            .filter(|(id, (slot, _))| {
                id.as_str() != keep
                    && Arc::strong_count(slot) == 1
                    // Skip stores in use (or mid open/close) so the budget is not spent on them.
                    && slot
                        .store
                        .try_lock()
                        .is_ok_and(|g| g.as_ref().is_none_or(|s| Arc::strong_count(s) == 1))
            })
            .collect();
        order.sort_by_key(|(_, (_, used))| *used);
        order
            .into_iter()
            .take(over)
            .map(|(id, (slot, _))| (id.clone(), slot.clone()))
            .collect()
    }

    /// Checkpoints and closes the slot's store if no caller holds it, then forgets the slot if
    /// nobody else has come for it. Runs without the global lock.
    fn evict(&self, id: &str, slot: &Arc<Slot>) {
        {
            let mut guard = lock(&slot.store);
            match guard.as_ref() {
                Some(store) if Arc::strong_count(store) > 1 => return, // in use: keep it
                Some(store) => {
                    // A failed checkpoint leaves the WAL, which replays on open: warn, go on.
                    if let Err(e) = store.db.checkpoint_if_pending() {
                        tracing::warn!(student = id, error = %e, "checkpoint failed on eviction");
                    }
                    *guard = None; // drops the Database, releasing the file lock
                }
                None => {}
            }
        }
        self.forget_if_idle(id, slot);
    }

    /// Removes the slot from the map if it is still the mapped one, still empty, and nobody
    /// else holds it. Decided with the global lock held; the slot lock is only `try_lock`ed
    /// (never waited on) so the lock order cannot deadlock. Checking emptiness here matters:
    /// another thread may have reopened the store into this slot after the evictor released it.
    fn forget_if_idle(&self, id: &str, slot: &Arc<Slot>) {
        let mut inner = lock(&self.inner);
        let idle = inner.slots.get(id).is_some_and(|(s, _)| {
            // Map entry + the caller's clone only: nobody is waiting on this slot.
            Arc::ptr_eq(s, slot)
                && Arc::strong_count(s) == 2
                && slot.store.try_lock().is_ok_and(|g| g.is_none())
        });
        if idle {
            inner.slots.remove(id);
        }
    }

    /// Checkpoints every cached store and empties the cache; afterwards no store can be opened.
    /// Stores still held by callers are checkpointed too and close when their last handle drops.
    /// Idempotent. Returns the first checkpoint error, after trying every store.
    pub fn shutdown(&self) -> Result<()> {
        let slots: Vec<Arc<Slot>> = {
            let mut inner = lock(&self.inner);
            self.closed.store(true, Ordering::SeqCst);
            inner.slots.drain().map(|(_, (slot, _))| slot).collect()
        };
        let mut first = None;
        for slot in slots {
            if let Some(store) = lock(&slot.store).take()
                && let Err(e) = store.db.checkpoint_if_pending()
            {
                first.get_or_insert(Error::from(e));
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl Drop for StoreManager {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
