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
//! unembedded for a later sync.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::embed::{self, Embedder};
use crate::store::StoreManager;

/// Where the background task gets its embedder.
pub enum EmbedderSource {
    /// Already built (cheap embedders such as `HashEmbedder`).
    Ready(Arc<dyn Embedder>),
    /// Built by the background task, on a blocking thread, before its first sync.
    Load(Box<dyn FnOnce() -> crate::Result<Arc<dyn Embedder>> + Send>),
}

struct Inner {
    manager: Arc<StoreManager>,
    pending: Mutex<BTreeSet<String>>,
    wake: Notify,
    stop: AtomicBool,
    /// `true` while nothing is queued or running (or syncing is off).
    idle: watch::Sender<bool>,
    /// Set once the embedder failed to load: requests are ignored from then on.
    off: AtomicBool,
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

    /// Starts the background task (on the current Tokio runtime).
    pub fn start(manager: Arc<StoreManager>, source: EmbedderSource) -> Self {
        let inner = Arc::new(Inner {
            manager,
            pending: Mutex::default(),
            wake: Notify::new(),
            stop: AtomicBool::new(false),
            idle: watch::channel(true).0,
            off: AtomicBool::new(false),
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

    /// Completes when nothing is queued or running (tests and shutdown use it).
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
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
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
            inner.wake.notified().await;
            continue;
        };
        let manager = inner.manager.clone();
        let e = embedder.clone();
        let who = student.clone();
        let done = tokio::task::spawn_blocking(move || {
            // Its own StoreConn, held for the length of this sync only.
            let store = manager.store(&who)?;
            let mut conn = store.connect()?;
            embed::sync_embeddings(&mut conn, &*e)
        })
        .await;
        match done {
            Ok(Ok(s)) if s.embedded.is_empty() && s.skipped.is_empty() => {}
            Ok(Ok(s)) => tracing::info!(
                student,
                embedded = s.embedded.len(),
                skipped = s.skipped.len(),
                "concepts embedded"
            ),
            Ok(Err(crate::Error::StoreManagerClosed)) => break,
            Ok(Err(e)) => {
                tracing::warn!(student, error = %e, "embedding sync failed; the next sync retries")
            }
            Err(e) => tracing::error!(student, error = %e, "embedding sync task failed"),
        }
    }
    inner.idle.send_replace(true);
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
