//! `keystone serve --stdio`: the MCP server on stdin/stdout, for one student, with the dashboard
//! on loopback in the same process.
//!
//! The process that writes a student's `.rl` holds its lock, so the dashboard cannot be another
//! process: both share one [`StoreManager`] and one [`ChangeFeed`] here. Stdout is the MCP
//! channel; every log line goes to stderr (the binary installs a `tracing` subscriber writing to
//! stderr before calling [`run`]).
//!
//! Shutdown, on stdin EOF (the client went away), Ctrl-C or SIGTERM: the MCP service stops, new
//! tool calls are refused and running ones finish their store work ([`Tools::drain`]), the
//! background embedding sync stops, the dashboard ends its SSE streams and stops, and
//! [`StoreManager::shutdown`] checkpoints the store and releases its lock.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::service::ServerInitializeError;
use tokio::sync::{oneshot, watch};

use super::{EmbedderSource, Ids, Links, StudyServer, Syncer, Tools, wall_clock};
use crate::dashboard::{self, ChangeFeed};
use crate::embed::{self, Embedder, FastEmbedder, HashEmbedder};
use crate::schema::{EmbeddingContract, StoreConfig};
use crate::store::{self, StoreManager};

/// Dimension of the `hash` embedder's vectors.
pub const HASH_DIM: i64 = 384;

/// How long shutdown waits for each stage (running tool calls, the sync, the dashboard).
pub(crate) const STAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// Which embedder writes concept vectors (`--embedder`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedderChoice {
    /// None (the default): no model, no download. New stores get the default (BGE) contract and
    /// concepts stay unembedded until a process with `bge` syncs them. No T3.1 tool needs vectors.
    None,
    /// `HashEmbedder` (hashed words, no model): for tests and offline use. A store created with it
    /// is bound to it (its embedding contract), and a BGE store refuses it.
    Hash,
    /// fastembed's `BAAI/bge-small-en-v1.5`. Downloads about 128 MB on first use into
    /// `FASTEMBED_CACHE_DIR` (or `HF_HOME`, or `.fastembed_cache`), in the background at startup,
    /// never on a request.
    Bge,
}

impl std::str::FromStr for EmbedderChoice {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "none" => Ok(Self::None),
            "hash" => Ok(Self::Hash),
            "bge" => Ok(Self::Bge),
            other => Err(format!("unknown embedder `{other}` (none, hash or bge)")),
        }
    }
}

impl EmbedderChoice {
    /// The embedding contract a new store is created with.
    pub fn contract(self) -> EmbeddingContract {
        match self {
            Self::Hash => HashEmbedder::new(HASH_DIM).contract().clone(),
            Self::None | Self::Bge => EmbeddingContract::default(),
        }
    }
}

/// `keystone serve --stdio` options.
#[derive(Debug, Clone)]
pub struct StdioConfig {
    pub data: PathBuf,
    pub student: String,
    pub capacity: usize,
    /// Where the dashboard listens; `None` runs without it (and tools return no links).
    pub dashboard: Option<SocketAddr>,
    pub embedder: EmbedderChoice,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Runs until stdin closes, Ctrl-C or SIGTERM, then shuts down cleanly (module docs).
pub async fn run(cfg: StdioConfig) -> Result<(), BoxError> {
    let mut stop = install_stop();
    store::validate_student_id(&cfg.student)?;
    if let Some(addr) = cfg.dashboard
        && !addr.ip().is_loopback()
    {
        return Err(
            format!("{addr} is not a loopback address: the dashboard has no sign-in").into(),
        );
    }
    let config = StoreConfig {
        embedding: cfg.embedder.contract(),
        ..StoreConfig::default()
    };
    let manager = Arc::new(StoreManager::new(&cfg.data, cfg.capacity, config)?);
    if cfg.embedder == EmbedderChoice::Hash
        && !store::is_regular_file(&manager.path_for(&cfg.student)?)
    {
        tracing::warn!(
            student = %cfg.student,
            "creating the store with --embedder hash: it is bound to the hashed-words test \
             embedder for good and will refuse the bge model"
        );
    }

    // Open the student's store now: a lock held by another process, or a store embedded with
    // another model, fails here rather than on the first tool call.
    let opened = {
        let manager = manager.clone();
        let student = cfg.student.clone();
        let choice = cfg.embedder;
        tokio::task::spawn_blocking(move || -> crate::Result<()> {
            let store = manager.store(&student)?;
            if choice != EmbedderChoice::None {
                let mut conn = store.connect()?;
                embed::check_contract(&mut conn, &HashEmbedder::with_contract(choice.contract()))?;
            }
            Ok(())
        })
        .await?
    };
    if let Err(e) = opened {
        let _ = manager.shutdown();
        return Err(format!("cannot open student `{}`: {e}", cfg.student).into());
    }

    let feed = ChangeFeed::new();
    let (stop_dashboard, dashboard_task, links) = match cfg.dashboard {
        Some(addr) => {
            let listener = bind(addr).await?;
            let local = listener.local_addr()?;
            tracing::info!(
                "dashboard on http://{local}/students/{} (data: {})",
                cfg.student,
                cfg.data.display()
            );
            let (tx, rx) = oneshot::channel::<()>();
            let task = tokio::spawn(dashboard::serve(
                listener,
                manager.clone(),
                feed.clone(),
                async move {
                    let _ = rx.await;
                },
            ));
            (Some(tx), Some(task), Some(Links::new(local)))
        }
        None => (None, None, None),
    };

    let syncer = match cfg.embedder {
        EmbedderChoice::None => Syncer::disabled(),
        EmbedderChoice::Hash => Syncer::start(
            manager.clone(),
            EmbedderSource::Ready(Arc::new(HashEmbedder::new(HASH_DIM))),
        ),
        EmbedderChoice::Bge => Syncer::start(
            manager.clone(),
            EmbedderSource::Load(Box::new(|| {
                Ok(Arc::new(FastEmbedder::new()?) as Arc<dyn Embedder>)
            })),
        ),
    };
    // Repair any backlog (concepts never embedded) in the background.
    syncer.request(&cfg.student);

    let tools = Arc::new(Tools::new(
        manager.clone(),
        feed,
        wall_clock(),
        Ids::from_wall_clock(),
        links,
        syncer.clone(),
    ));
    // A signal during startup or while waiting for `initialize` still runs the shutdown below.
    tracing::info!("waiting for the MCP handshake on stdin");
    let served = tokio::select! {
        biased;
        _ = stop.wait_for(|stopped| *stopped) => None,
        served = StudyServer::new(tools.clone(), &cfg.student)
            .serve(rmcp::transport::io::stdio_pipes()) => Some(served),
    };
    let result: Result<(), BoxError> = match served {
        None => {
            tracing::info!("stopped before the MCP handshake");
            Ok(())
        }
        Some(Ok(running)) => {
            tracing::info!(student = %cfg.student, "MCP server ready on stdio");
            let cancel = running.cancellation_token();
            let mut stopped = stop.clone();
            let signals = tokio::spawn(async move {
                if stopped.wait_for(|s| *s).await.is_ok() {
                    cancel.cancel();
                }
            });
            let reason = running.waiting().await;
            signals.abort();
            tracing::info!(?reason, "MCP session ended");
            Ok(())
        }
        // Stdin closed before `initialize`: the client went away, nothing to report as failure.
        Some(Err(ServerInitializeError::ConnectionClosed(why))) => {
            tracing::info!(why, "stdin closed before the MCP handshake");
            Ok(())
        }
        Some(Err(e)) => Err(format!("MCP initialisation failed: {e}").into()),
    };

    if !tools.drain(STAGE_TIMEOUT).await {
        tracing::warn!("tool calls still running after {STAGE_TIMEOUT:?}; shutting down anyway");
    }
    syncer.stop(STAGE_TIMEOUT).await;
    if let Some(tx) = stop_dashboard {
        let _ = tx.send(());
    }
    if let Some(task) = dashboard_task {
        match tokio::time::timeout(STAGE_TIMEOUT, task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => tracing::warn!(error = %e, "dashboard stopped with an error"),
            Ok(Err(e)) => tracing::warn!(error = %e, "dashboard task failed"),
            Err(_) => tracing::warn!("dashboard did not stop within {STAGE_TIMEOUT:?}"),
        }
    }
    manager.shutdown()?;
    tracing::info!("store checkpointed and closed");
    result
}

/// Binds the dashboard. If the port is taken (say, another student's server), falls back to a
/// free port on the same address, so the MCP server still starts; the links carry the real port.
async fn bind(addr: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => Ok(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && addr.port() != 0 => {
            tracing::warn!("{addr} is in use; the dashboard takes a free port instead");
            tokio::net::TcpListener::bind(SocketAddr::new(addr.ip(), 0)).await
        }
        Err(e) => Err(e),
    }
}

/// Installs the Ctrl-C (SIGINT) and, on Unix, SIGTERM handlers now (registered before this
/// returns, so no signal is missed later in startup); the receiver turns `true` on the first one.
pub(crate) fn install_stop() -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    #[cfg(unix)]
    {
        use tokio::signal::unix::{Signal, SignalKind, signal};
        async fn recv(s: &mut Option<Signal>) {
            match s {
                Some(s) => {
                    s.recv().await;
                }
                None => std::future::pending().await,
            }
        }
        let mut term = signal(SignalKind::terminate()).ok();
        let mut int = signal(SignalKind::interrupt()).ok();
        tokio::spawn(async move {
            tokio::select! {
                _ = recv(&mut term) => {}
                _ = recv(&mut int) => {}
            }
            tracing::info!("signal received, shutting down");
            tx.send_replace(true);
        });
    }
    #[cfg(not(unix))]
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            tracing::info!("signal received, shutting down");
            tx.send_replace(true);
        }
    });
    rx
}
