//! Consistent, checksummed snapshots and verified restore.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::mcp::auth::{Auth, COMMIT};
use crate::store::{StoreManager, validate_student_id};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
static RESTORE_TEMP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn snapshot_cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "snapshot cancelled")
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub last_success: Option<String>,
    pub last_error: Option<String>,
    pub failures: u64,
}
pub type SharedStatus = Arc<Mutex<Status>>;

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    keystone_commit: String,
    relate_version: String,
    files: Vec<Entry>,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    size: u64,
    sha256: String,
}

fn digest(path: &Path) -> Result<(u64, String)> {
    digest_with_cancel(path, None)
}
fn digest_with_cancel(path: &Path, stop: Option<&CancellationToken>) -> Result<(u64, String)> {
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buf = [0u8; 65536];
    loop {
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return Err(snapshot_cancelled().into());
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hash.update(&buf[..n]);
    }
    Ok((
        size,
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    ))
}
fn private_dir(path: &Path, recursive: bool) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}
fn private_new_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}
fn publish_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let source = std::ffi::CString::new(source.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in restore path"))?;
        let target = std::ffi::CString::new(target.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in restore path"))?;
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let source = std::ffi::CString::new(source.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in restore path"))?;
        let target = std::ffi::CString::new(target.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in restore path"))?;
        let result = unsafe {
            libc::renameatx_np(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (source, target);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "atomic no-replace restore publication requires Linux",
        ))
    }
}
fn timestamp() -> String {
    jiff::Timestamp::now()
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string()
}
fn snapshot_name(name: &str) -> bool {
    name.len() == 16
        && name.as_bytes()[8] == b'T'
        && name.as_bytes()[15] == b'Z'
        && name
            .bytes()
            .enumerate()
            .all(|(i, c)| i == 8 || i == 15 || c.is_ascii_digit())
}
fn clean_staging(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        if snapshot_name(name)
            && entry.file_type()?.is_dir()
            && !path.join("manifest.json").exists()
        {
            // Timestamp-shaped directories are exclusively created by this implementation.
            // Without a complete manifest they are failed/private plaintext staging areas.
            fs::remove_dir_all(path)?;
        }
    }
    sync_dir(root)?;
    Ok(())
}
fn valid_path(name: &str) -> bool {
    if name == ".auth/auth.rl" {
        return true;
    }
    name.strip_suffix(".rl")
        .is_some_and(|id| validate_student_id(id).is_ok())
}
fn stage<F>(dir: &Path, name: &str, stop: &CancellationToken, copy: F) -> Result<Entry>
where
    F: FnOnce(&mut File) -> Result<()>,
{
    let target = dir.join(name);
    let parent = target.parent().ok_or("missing parent")?;
    private_dir(parent, true)?;
    let temp = target.with_extension("rl.tmp");
    let mut out = private_new_file(&temp)?;
    copy(&mut out)?;
    if stop.is_cancelled() {
        return Err(snapshot_cancelled().into());
    }
    out.sync_all()?;
    drop(out);
    let (size, sha256) = digest_with_cancel(&temp, Some(stop))?;
    if stop.is_cancelled() {
        return Err(snapshot_cancelled().into());
    }
    fs::rename(&temp, &target)?;
    sync_dir(parent)?;
    Ok(Entry {
        path: name.to_string(),
        size,
        sha256,
    })
}

/// Takes one snapshot. Only a successfully synced and renamed manifest marks it complete.
pub fn snapshot(
    manager: &StoreManager,
    auth: Option<&Auth>,
    root: &Path,
    keep: usize,
) -> Result<PathBuf> {
    snapshot_with_cancel(manager, auth, root, keep, &CancellationToken::new())
}

fn root_writer_lock(root: &Path, stop: &CancellationToken) -> Result<File> {
    let path = root.join(".snapshot.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    if !fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err("snapshot lock is not a regular file".into());
    }
    file.sync_all()?;
    sync_dir(root)?;
    loop {
        if stop.is_cancelled() {
            return Err(snapshot_cancelled().into());
        }
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(25)),
            Err(std::fs::TryLockError::Error(e)) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25))
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

pub fn snapshot_with_cancel(
    manager: &StoreManager,
    auth: Option<&Auth>,
    root: &Path,
    keep: usize,
    stop: &CancellationToken,
) -> Result<PathBuf> {
    if keep == 0 {
        return Err("backup retention must be at least one".into());
    }
    private_dir(root, true)?;
    let _root_lock = root_writer_lock(root, stop)?;
    if stop.is_cancelled() {
        return Err(snapshot_cancelled().into());
    }
    clean_staging(root)?;
    let name = timestamp();
    let dir = root.join(name);
    private_dir(&dir, false)?; // never overwrite an earlier snapshot
    let result = snapshot_into(manager, auth, root, keep, &dir, stop);
    if result.is_err() {
        // The directory name is ours and was created exclusively above. Remove plaintext
        // remnants on every failure so interrupted runs cannot accumulate private data.
        let _ = fs::remove_dir_all(&dir);
        let _ = sync_dir(root);
    }
    result
}

fn snapshot_into(
    manager: &StoreManager,
    auth: Option<&Auth>,
    root: &Path,
    keep: usize,
    dir: &Path,
    stop: &CancellationToken,
) -> Result<PathBuf> {
    // Orders the whole captured state against deletion, including auth rows and the final
    // manifest rename. Acquired before enumeration; released only after publication.
    let _publication = manager
        .snapshot_publication_read_lease_cancellable(stop)
        .map_err(|error| {
            if stop.is_cancelled() {
                Box::new(snapshot_cancelled()) as Box<dyn std::error::Error + Send + Sync>
            } else {
                Box::new(error) as Box<dyn std::error::Error + Send + Sync>
            }
        })?;
    let mut files = Vec::new();
    for student in manager.students()? {
        if stop.is_cancelled() {
            return Err(snapshot_cancelled().into());
        }
        // The lifecycle lease spans the marker checks and file copy. Deletion may publish its
        // marker without the lease, but cannot unlink or clear it until this copy is finished.
        let _lifecycle = manager.lifecycle_read_lease(&student)?;
        if manager.deletion_pending(&student)? {
            // A previous deletion may have revoked credentials and then failed while cleaning
            // the .rl file. Once the global publication lease is held, its state cannot be
            // changing underneath this check. Include the account's pending-deletion data only
            // when auth still has state for it; if auth is absent, fail closed.
            let Some(auth) = auth else {
                return Err("pending deletion cannot be verified without the auth store".into());
            };
            if auth.store().account_exists(&student)? {
                return Err("pending deletion still has live authentication state".into());
            }
            continue;
        }
        let Some(store) = manager.existing_store(&student)? else {
            return Err("student disappeared during snapshot".into());
        };
        files.push(stage(dir, &format!("{student}.rl"), stop, |out| {
            store.snapshot_copy_cancellable(out, stop)?;
            Ok(())
        })?);
        if manager.deletion_pending(&student)? {
            return Err("student deletion began during snapshot".into());
        }
    }
    if let Some(auth) = auth {
        if stop.is_cancelled() {
            return Err(snapshot_cancelled().into());
        }
        files.push(stage(dir, ".auth/auth.rl", stop, |out| {
            auth.store().snapshot_copy_cancellable(out, stop)?;
            Ok(())
        })?);
    }
    if stop.is_cancelled() {
        return Err(snapshot_cancelled().into());
    }
    let manifest = Manifest {
        format: 1,
        keystone_commit: COMMIT.into(),
        relate_version: "1.6.0".into(),
        files,
    };
    let mut f = private_new_file(&dir.join("manifest.json.tmp"))?;
    serde_json::to_writer_pretty(&mut f, &manifest)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    fs::rename(dir.join("manifest.json.tmp"), dir.join("manifest.json"))?;
    sync_dir(dir)?;
    sync_dir(root)?;
    // A completed manifest is durable and must never be retracted because best-effort old
    // snapshot removal failed. Surface the retention problem separately from capture success.
    if let Err(error) = prune(root, keep) {
        tracing::warn!(error = %error, root = %root.display(), "snapshot published; retention pruning failed");
    }
    Ok(dir.to_path_buf())
}
fn prune(root: &Path, keep: usize) -> Result<()> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if snapshot_name(&name)
            && entry.file_type()?.is_dir()
            && entry.path().join("manifest.json").is_file()
        {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    // Retain one newest complete snapshot per UTC date, then the newest N dates.
    // Restarting the server repeatedly must not shorten the retention window.
    let mut dates = std::collections::BTreeMap::new();
    let mut remove = Vec::new();
    for path in dirs {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid snapshot name")?;
        let date = name[..8].to_string();
        if let Some(previous) = dates.insert(date, path) {
            remove.push(previous);
        }
    }
    let old_days = dates.len().saturating_sub(keep.max(1));
    remove.extend(dates.into_values().take(old_days));
    for path in remove {
        fs::remove_dir_all(path)?;
    }
    sync_dir(root)?;
    Ok(())
}

/// Restore a directory snapshot into a new directory after checking every file and hash.
pub fn restore(snapshot: &Path, target: &Path) -> Result<()> {
    if fs::symlink_metadata(target).is_ok() {
        return Err("restore target already exists".into());
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let name = target
        .file_name()
        .ok_or("restore target has no name")?
        .to_string_lossy();
    let scratch = parent.join(format!(
        ".{name}.restore-{}-{}-{}",
        timestamp(),
        std::process::id(),
        RESTORE_TEMP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    private_dir(&scratch, false)?;
    let result = restore_into(snapshot, &scratch);
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&scratch);
        return Err(e);
    }
    // Publication is a single same-filesystem rename after every member was checked and synced.
    if let Err(e) = publish_no_replace(&scratch, target) {
        let _ = fs::remove_dir_all(&scratch);
        return Err(e.into());
    }
    if let Err(e) = sync_dir(parent) {
        let _ = fs::remove_dir_all(target);
        let _ = sync_dir(parent);
        return Err(e.into());
    }
    Ok(())
}

fn restore_into(snapshot: &Path, target: &Path) -> Result<()> {
    let manifest_path = snapshot.join("manifest.json");
    if !fs::symlink_metadata(&manifest_path)?.file_type().is_file() {
        return Err("manifest is not a regular file".into());
    }
    let manifest: Manifest = serde_json::from_reader(File::open(manifest_path)?)?;
    if manifest.format != 1 {
        return Err("unsupported snapshot format".into());
    }
    let mut names = std::collections::HashSet::new();
    for entry in &manifest.files {
        if !valid_path(&entry.path) || !names.insert(&entry.path) {
            return Err("invalid or duplicate manifest path".into());
        }
        let path = snapshot.join(&entry.path);
        if entry.path == ".auth/auth.rl"
            && !fs::symlink_metadata(snapshot.join(".auth"))?
                .file_type()
                .is_dir()
        {
            return Err("auth directory is not a directory".into());
        }
        if !fs::symlink_metadata(&path)?.file_type().is_file() {
            return Err("snapshot member is not a regular file".into());
        }
        let (size, hash) = digest(&path)?;
        if size != entry.size || hash != entry.sha256 {
            return Err(format!("snapshot checksum mismatch: {}", entry.path).into());
        }
    }
    for entry in &manifest.files {
        let dest = target.join(&entry.path);
        private_dir(dest.parent().ok_or("missing parent")?, true)?;
        let mut from = File::open(snapshot.join(&entry.path))?;
        let mut to = private_new_file(&dest)?;
        io::copy(&mut from, &mut to)?;
        to.sync_all()?;
        drop(to);
        let (size, hash) = digest(&target.join(&entry.path))?;
        if size != entry.size || hash != entry.sha256 {
            return Err("snapshot changed while restoring".into());
        }
    }
    for entry in &manifest.files {
        let parent = target.join(&entry.path).parent().unwrap().to_path_buf();
        sync_dir(&parent)?;
    }
    sync_dir(target)?;
    Ok(())
}

pub struct Scheduler {
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}
impl Scheduler {
    pub fn start(
        manager: Arc<StoreManager>,
        auth: Option<Arc<Auth>>,
        root: PathBuf,
        every: Duration,
        keep: usize,
        status: SharedStatus,
    ) -> Self {
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(every);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! { _ = stopped.cancelled() => break, _ = interval.tick() => {} }
                let manager = manager.clone();
                let auth = auth.clone();
                let root = root.clone();
                let stop = stopped.clone();
                let result = tokio::task::spawn_blocking(move || {
                    snapshot_with_cancel(&manager, auth.as_deref(), &root, keep, &stop)
                })
                .await;
                let mut s = status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match result {
                    Ok(Ok(path)) => {
                        s.last_success = Some(jiff::Timestamp::now().to_string());
                        s.last_error = None;
                        tracing::info!(path = %path.display(), "snapshot complete");
                    }
                    other => {
                        let e = match other {
                            Ok(Err(e)) => e.to_string(),
                            Err(e) => e.to_string(),
                            _ => unreachable!(),
                        };
                        s.failures += 1;
                        s.last_error = Some(e.clone());
                        tracing::error!(error = %e, "snapshot failed");
                    }
                }
            }
        });
        Self { stop, task }
    }
    pub fn request_stop(&self) {
        self.stop.cancel();
    }
    pub async fn stop(self) {
        self.request_stop();
        let mut task = self.task;
        if tokio::time::timeout(Duration::from_secs(5), &mut task)
            .await
            .is_err()
        {
            // Do not detach the spawn_blocking capture: StoreManager shutdown must not race it.
            // Every wait and streaming step is cancellation-aware, so this is only a diagnostic
            // threshold for slow local checkpoints or filesystem syncs.
            tracing::warn!(
                "snapshot scheduler still unwinding after cancellation; waiting for capture to release stores"
            );
            let _ = task.await;
        }
    }
}
