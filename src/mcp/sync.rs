//! Concept embeddings, kept off the request path.
//!
//! `embed::sync_embeddings` has no cap: it embeds every concept that needs it and holds its
//! `StoreConn` the whole time (see `docs/graph-model.md`, "Cost of a sync"). So no tool runs it.
//! A tool that writes concepts commits the graph change (`graph::add_concepts`) and then calls
//! [`Syncer::request`], which queues the student for a background task that runs
//! `sync_embeddings` on its own blocking thread and its own connection. Requests for the same
//! student coalesce, and the server queues one sync at startup so a backlog (concepts written
//! while no embedder was configured, or a sync that failed) is repaired off the request path too.
//!
//! The embedder is either ready at once ([`EmbedderSource::Ready`], `HashEmbedder`) or loaded by
//! the background task itself ([`EmbedderSource::Load`], fastembed's BGE, which downloads its
//! weights on first use): loading never runs on a request. Until it is loaded, queued students
//! wait; if it fails to load, syncing is off for this process (logged) and concepts stay
//! unembedded for a later sync. Once it is ready, [`Syncer::embedder`] shares it with the read
//! tools (`recall` embeds its search text with it).
//!
//! **Retrying a sync that failed.** A sync that returns an error (a write that lost all its
//! conflict retries, a model failure) or that skipped concepts (renamed between its read and its
//! write) leaves those concepts stale: their `embedding_text` no longer matches their text. The
//! student is then put on a retry list, and on a later tick ([`SyncOptions::retry_every`] after
//! the failure) the task syncs them again; `sync_embeddings` finds exactly the concepts whose
//! `embedding_text` does not match `concept_text` (or that have no vector), so a retry embeds only
//! what is stale. Bounded: only students whose last sync failed are retried, at most once per
//! tick, and a student that fails [`SyncOptions::max_retries`] retries in a row is dropped from
//! the list (logged) until its next request. A success clears it.
//!
//! **A sync never creates a store.** It opens the student's store with
//! `StoreManager::existing_store`: a student whose file is gone (deleted or moved after the
//! request, or never created) has nothing to sync and is dropped from the retry list, so a timer
//! retry cannot recreate an empty store.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::embed::{self, Embedder};
use crate::store::StoreManager;

/// Where the background task gets its embedder.
pub enum EmbedderSource {
    /// Already built (cheap embedders such as `HashEmbedder`).
    Ready(Arc<dyn Embedder>),
    /// Built by the background task, on a blocking thread, before its first sync.
    Load(Box<dyn FnOnce() -> crate::Result<Arc<dyn Embedder>> + Send>),
}

/// How the background task retries failed syncs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncOptions {
    /// How long after a failed sync the student is synced again.
    pub retry_every: Duration,
    /// Retries in a row after which a student is dropped from the retry list (until its next
    /// request). 0: a failed sync is never retried.
    pub max_retries: u32,
}

impl Default for SyncOptions {
    /// Every 30 s, at most 5 retries in a row.
    fn default() -> Self {
        Self {
            retry_every: Duration::from_secs(30),
            max_retries: 5,
        }
    }
}

struct Inner {
    manager: Arc<StoreManager>,
    options: SyncOptions,
    pending: Mutex<BTreeSet<String>>,
    /// Students whose last sync failed, with how many retries in a row they have had, and when the
    /// next retry tick is due (`None`: nothing to retry).
    retry: Mutex<Retry>,
    wake: Notify,
    stop: AtomicBool,
    /// `true` while nothing is queued or running (or syncing is off). A student waiting on the
    /// retry list is not queued.
    idle: watch::Sender<bool>,
    /// Set once the embedder failed to load: requests are ignored from then on.
    off: AtomicBool,
    /// The embedder, once ready.
    embedder: OnceLock<Arc<dyn Embedder>>,
}

#[derive(Default)]
struct Retry {
    students: BTreeMap<String, u32>,
    due: Option<Instant>,
}

/// Handle on the background sync task. Cloning shares the task. A disabled syncer (no embedder
/// configured) ignores requests.
#[derive(Clone)]
pub struct Syncer {
    inner: Option<Arc<Inner>>,
    task: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Syncer {
    /// No embedder: concepts are left for a later sync by a process that has one.
    pub fn disabled() -> Self {
        Self {
            inner: None,
            task: Arc::default(),
        }
    }

    /// Starts the background task (on the current Tokio runtime) with the default
    /// [`SyncOptions`].
    pub fn start(manager: Arc<StoreManager>, source: EmbedderSource) -> Self {
        Self::start_with(manager, source, SyncOptions::default())
    }

    /// Starts the background task with `options`.
    pub fn start_with(
        manager: Arc<StoreManager>,
        source: EmbedderSource,
        options: SyncOptions,
    ) -> Self {
        let inner = Arc::new(Inner {
            manager,
            options,
            pending: Mutex::default(),
            retry: Mutex::default(),
            wake: Notify::new(),
            stop: AtomicBool::new(false),
            idle: watch::channel(true).0,
            off: AtomicBool::new(false),
            embedder: OnceLock::new(),
        });
        let task = tokio::spawn(run(inner.clone(), source));
        Self {
            inner: Some(inner),
            task: Arc::new(Mutex::new(Some(task))),
        }
    }

    /// Whether an embedder is configured.
    pub fn enabled(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|i| !i.off.load(Ordering::SeqCst))
    }

    /// The embedder, once it is ready (at once for [`EmbedderSource::Ready`], after the
    /// background load for [`EmbedderSource::Load`]); `None` when syncing is disabled or off, or
    /// the model is still loading.
    pub fn embedder(&self) -> Option<Arc<dyn Embedder>> {
        let inner = self.inner.as_ref()?;
        if inner.off.load(Ordering::SeqCst) {
            return None;
        }
        inner.embedder.get().cloned()
    }

    /// Queues a sync of `student`'s store. Returns at once; never blocks on the model.
    pub fn request(&self, student: &str) {
        let Some(inner) = &self.inner else { return };
        if inner.off.load(Ordering::SeqCst) || inner.stop.load(Ordering::SeqCst) {
            return;
        }
        {
            let mut pending = inner.pending.lock().unwrap_or_else(PoisonError::into_inner);
            pending.insert(student.to_string());
            inner.idle.send_replace(false);
        }
        inner.wake.notify_one();
    }

    /// Students on the retry list, with their retries in a row so far.
    pub fn retrying(&self) -> Vec<(String, u32)> {
        let Some(inner) = &self.inner else {
            return Vec::new();
        };
        let retry = inner.retry.lock().unwrap_or_else(PoisonError::into_inner);
        retry
            .students
            .iter()
            .map(|(s, n)| (s.clone(), *n))
            .collect()
    }

    /// Completes when nothing is queued or running (tests and shutdown use it). A student
    /// waiting on the retry list does not count.
    pub async fn wait_idle(&self) {
        let Some(inner) = &self.inner else { return };
        let mut rx = inner.idle.subscribe();
        let _ = rx.wait_for(|idle| *idle).await;
    }

    /// Stops the task after the sync it is running, if any; queued students are left for the
    /// next start. Waits at most `timeout` (a model load cannot be interrupted).
    pub async fn stop(&self, timeout: Duration) {
        let Some(inner) = &self.inner else { return };
        inner.stop.store(true, Ordering::SeqCst);
        inner.wake.notify_one();
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task
            && tokio::time::timeout(timeout, task).await.is_err()
        {
            tracing::warn!("embedding sync did not stop within {timeout:?}");
        }
    }
}

async fn run(inner: Arc<Inner>, source: EmbedderSource) {
    let embedder = match source {
        EmbedderSource::Ready(e) => e,
        EmbedderSource::Load(load) => {
            tracing::info!("loading the embedding model in the background");
            match tokio::task::spawn_blocking(load).await {
                Ok(Ok(e)) => {
                    tracing::info!(model = %e.contract().model, "embedding model loaded");
                    e
                }
                Ok(Err(e)) => return turn_off(&inner, &e.to_string()),
                Err(e) => return turn_off(&inner, &e.to_string()),
            }
        }
    };
    let _ = inner.embedder.set(embedder.clone());
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        requeue_due_retries(&inner);
        let next = {
            // `idle` changes only with `pending` locked, so it never says idle while queued.
            let mut pending = inner.pending.lock().unwrap_or_else(PoisonError::into_inner);
            let next = pending.pop_first();
            if next.is_none() {
                inner.idle.send_replace(true);
            }
            next
        };
        let Some(student) = next else {
            // Wait for a request, or for the next retry tick when a retry is waiting.
            let due = inner
                .retry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .due;
            match due {
                Some(due) => {
                    tokio::select! {
                        _ = inner.wake.notified() => {}
                        _ = tokio::time::sleep_until(due) => {}
                    }
                }
                None => inner.wake.notified().await,
            }
            continue;
        };
        let manager = inner.manager.clone();
        let e = embedder.clone();
        let who = student.clone();
        let done = tokio::task::spawn_blocking(move || {
            let _account_admission = manager.account_admission_lease(&who)?;
            if manager.deletion_pending(&who)? {
                return Ok(None);
            }
            // Its own StoreConn, held for the length of this sync only. Never creates a store:
            // a student whose file is gone (deleted or moved since the request, or never made)
            // has nothing to sync.
            let Some(store) = manager.existing_store(&who)? else {
                return Ok(None);
            };
            let mut conn = store.connect()?;
            embed::sync_embeddings(&mut conn, &*e).map(Some)
        })
        .await;
        match done {
            Ok(Ok(None)) => {
                tracing::info!(student, "no store for this student; nothing to sync");
                succeeded(&inner, &student)
            }
            Ok(Ok(Some(s))) if s.embedded.is_empty() && s.skipped.is_empty() => {
                succeeded(&inner, &student)
            }
            Ok(Ok(Some(s))) if s.skipped.is_empty() => {
                tracing::info!(student, embedded = s.embedded.len(), "concepts embedded");
                succeeded(&inner, &student)
            }
            Ok(Ok(Some(s))) => {
                tracing::info!(
                    student,
                    embedded = s.embedded.len(),
                    skipped = s.skipped.len(),
                    "concepts embedded; some changed meanwhile and are retried"
                );
                failed(&inner, &student)
            }
            Ok(Err(crate::Error::StoreManagerClosed)) => break,
            Ok(Err(e)) => {
                tracing::warn!(student, error = %e, "embedding sync failed; retried on a later tick");
                failed(&inner, &student)
            }
            Err(e) => {
                tracing::error!(student, error = %e, "embedding sync task failed");
                failed(&inner, &student)
            }
        }
    }
    inner.idle.send_replace(true);
}

/// A sync of `student` left nothing stale (or there is no store to sync): forget its retries.
fn succeeded(inner: &Inner, student: &str) {
    let mut retry = inner.retry.lock().unwrap_or_else(PoisonError::into_inner);
    retry.students.remove(student);
    if retry.students.is_empty() {
        retry.due = None;
    }
}

/// A sync of `student` failed or left concepts stale: retry it on a later tick, unless it has
/// already had `max_retries` retries in a row (so `max_retries` 0 never retries).
fn failed(inner: &Inner, student: &str) {
    let mut retry = inner.retry.lock().unwrap_or_else(PoisonError::into_inner);
    let n = retry.students.get(student).copied().unwrap_or(0);
    if n >= inner.options.max_retries {
        retry.students.remove(student);
        tracing::warn!(
            student,
            retries = n,
            "embedding sync keeps failing; not retried until the student's next request"
        );
    } else {
        retry.students.insert(student.to_string(), n);
    }
    if retry.students.is_empty() {
        retry.due = None;
    } else if retry.due.is_none() {
        retry.due = Some(Instant::now() + inner.options.retry_every);
    }
}

/// On a due tick, queues every student on the retry list (counting the retry) and schedules the
/// next tick only when a retry fails again.
fn requeue_due_retries(inner: &Inner) {
    let students: Vec<String> = {
        let mut retry = inner.retry.lock().unwrap_or_else(PoisonError::into_inner);
        match retry.due {
            Some(due) if due <= Instant::now() => {
                retry.due = None;
                for n in retry.students.values_mut() {
                    *n += 1;
                }
                retry.students.keys().cloned().collect()
            }
            _ => return,
        }
    };
    if students.is_empty() || inner.stop.load(Ordering::SeqCst) {
        return;
    }
    let mut pending = inner.pending.lock().unwrap_or_else(PoisonError::into_inner);
    pending.extend(students);
    inner.idle.send_replace(false);
}

fn turn_off(inner: &Inner, why: &str) {
    tracing::warn!(
        error = why,
        "the embedding model did not load; concepts stay unembedded until a later sync"
    );
    inner.off.store(true, Ordering::SeqCst);
    inner
        .pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    inner.idle.send_replace(true);
}
