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
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buf = [0u8; 65536];
    loop {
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
fn valid_path(name: &str) -> bool {
    if name == ".auth/auth.rl" {
        return true;
    }
    name.strip_suffix(".rl")
        .is_some_and(|id| validate_student_id(id).is_ok())
}
fn stage<F>(dir: &Path, name: &str, copy: F) -> Result<Entry>
where
    F: FnOnce(&mut File) -> Result<()>,
{
    let target = dir.join(name);
    let parent = target.parent().ok_or("missing parent")?;
    private_dir(parent, true)?;
    let temp = target.with_extension("rl.tmp");
    let mut out = private_new_file(&temp)?;
    copy(&mut out)?;
    out.sync_all()?;
    drop(out);
    let (size, sha256) = digest(&temp)?;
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
    if keep == 0 {
        return Err("backup retention must be at least one".into());
    }
    private_dir(root, true)?;
    let name = timestamp();
    let dir = root.join(name);
    private_dir(&dir, false)?; // never overwrite an earlier snapshot
    let mut files = Vec::new();
    for student in manager.students()? {
        let Some(store) = manager.existing_store(&student)? else {
            return Err("student disappeared during snapshot".into());
        };
        files.push(stage(&dir, &format!("{student}.rl"), |out| {
            store.snapshot_copy(out)?;
            Ok(())
        })?);
    }
    if let Some(auth) = auth {
        files.push(stage(&dir, ".auth/auth.rl", |out| {
            auth.store().snapshot_copy(out)?;
            Ok(())
        })?);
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
    sync_dir(&dir)?;
    sync_dir(root)?;
    prune(root, keep)?;
    Ok(dir)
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
    private_dir(target, false)?; // refuse to overwrite anything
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
                let result = tokio::task::spawn_blocking(move || {
                    snapshot(&manager, auth.as_deref(), &root, keep)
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
    pub async fn stop(self) {
        self.stop.cancel();
        let _ = self.task.await;
    }
}
