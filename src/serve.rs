//! `keystone serve --http`: MCP over streamable HTTP for any number of students, and the
//! dashboard, in one process on one loopback port.
//!
//! One [`StoreManager`], one [`ChangeFeed`] and one [`Tools`] serve every student: the MCP
//! endpoint (`/students/{identity}/mcp`, [`crate::mcp::http`]) and the dashboard routes share the
//! router, so tool links point at the same port.
//!
//! Shutdown, on SIGTERM or Ctrl-C ([`run`]) or [`HttpServer::shutdown`]: new tool calls are
//! refused (`shutting_down`) and running ones finish their store work ([`Tools::drain`]), their
//! responses are written ([`McpHttp::wait_responses`]), the MCP sessions end, the dashboard ends
//! its SSE streams, the HTTP server stops, the background embedding sync stops, and
//! [`StoreManager::shutdown`] checkpoints every open store and releases its lock. Snapshot work
//! is cancelled before request draining; copy and connection-gate waits cooperate. A Relate
//! checkpoint or filesystem sync already in progress cannot be interrupted, so shutdown joins
//! that worker before closing stores rather than detaching a blocking capture.
//!
//! **Public mode** ([`HttpConfig::public`], `--public-host`): any listen address, the public
//! host only, OAuth sign-in ([`crate::mcp::auth`]), MCP at `/mcp` with the student from the
//! access token, the dashboard for signed-in students' own data, and `/healthz`. It refuses to
//! start without the upstream sign-in configured. Loopback mode is unchanged.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::dashboard::{self, ChangeFeed};
use crate::embed::{Embedder, FastEmbedder, HashEmbedder};
use crate::mcp::auth::{Auth, PublicConfig};
use crate::mcp::http::{HttpOptions, McpHttp};
use crate::mcp::stdio::{EmbedderChoice, HASH_DIM, STAGE_TIMEOUT, install_stop};
use crate::mcp::{EmbedderSource, Ids, Links, Syncer, Tools, wall_clock};
use crate::schema::StoreConfig;
use crate::store::StoreManager;

mod public;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// `keystone serve --http` options.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub data: PathBuf,
    /// Where to listen: a loopback address (anything else is refused) unless `public` is set
    /// (then any address, e.g. `0.0.0.0` in a container). Port 0 takes a free one.
    pub addr: SocketAddr,
    pub capacity: usize,
    pub embedder: EmbedderChoice,
    /// The IANA zone of a new student's store when the URL names none (`?tz=`).
    pub timezone: String,
    pub http: HttpOptions,
    /// Public mode (off by default): see the module docs.
    pub public: Option<PublicConfig>,
    pub backup_dir: Option<PathBuf>,
    pub backup_every: std::time::Duration,
    pub backup_keep: usize,
}

impl HttpConfig {
    /// Defaults: `127.0.0.1:7878`, 64 open stores, no embedder, UTC.
    pub fn new(data: impl Into<PathBuf>) -> Self {
        Self {
            data: data.into(),
            addr: SocketAddr::from(([127, 0, 0, 1], 7878)),
            capacity: 64,
            embedder: EmbedderChoice::None,
            timezone: "UTC".into(),
            http: HttpOptions::default(),
            public: None,
            backup_dir: None,
            backup_every: std::time::Duration::from_secs(86400),
            backup_keep: 14,
        }
    }
}

/// A running server. Stop it with [`HttpServer::shutdown`].
pub struct HttpServer {
    addr: SocketAddr,
    manager: Arc<StoreManager>,
    tools: Arc<Tools>,
    mcp: McpHttp,
    syncer: Syncer,
    dashboard: dashboard::Shutdown,
    stop_http: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
    auth: Option<Arc<Auth>>,
    backup: Option<crate::backup::Scheduler>,
}

/// Runs until SIGTERM or Ctrl-C, then shuts down cleanly (module docs).
pub async fn run(cfg: HttpConfig) -> Result<(), BoxError> {
    let mut stop = install_stop();
    let server = start(cfg).await?;
    let _ = stop.wait_for(|stopped| *stopped).await;
    server.shutdown().await
}

/// Binds and starts serving; returns at once.
pub async fn start(cfg: HttpConfig) -> Result<HttpServer, BoxError> {
    if cfg.public.is_none() {
        dashboard::check_listen_addr(cfg.addr)?;
    }
    if cfg.backup_dir.is_some() && (cfg.backup_every.is_zero() || cfg.backup_keep == 0) {
        return Err("backup interval and retention must be positive".into());
    }
    if cfg.backup_dir.is_some() {
        if let Some(path) = cfg.public.as_ref().and_then(|p| p.auth_store.as_ref()) {
            if path.extension().is_none_or(|ext| ext != "rl") {
                return Err("backups require a single-file .rl auth store; directory auth stores cannot be backed up".into());
            }
            match std::fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_file() => {}
                Ok(_) => return Err("backups require the configured .rl auth store to be a regular file, not a directory or symlink".into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("cannot inspect configured auth store {}: {error}", path.display()).into()),
            }
        }
    }
    if cfg.http.max_sessions == 0 {
        return Err("--max-sessions must be at least 1".into());
    }
    // The exact check store creation makes, so a zone that would fail every new store is
    // refused here rather than on each student's first call.
    crate::schema::check_timezone(&cfg.timezone).map_err(|_| {
        format!(
            "unknown time zone `{}` (IANA names are case-sensitive, e.g. Asia/Kolkata)",
            cfg.timezone
        )
    })?;
    let config = StoreConfig {
        embedding: cfg.embedder.contract(),
        timezone: cfg.timezone.clone(),
    };
    let manager = Arc::new(StoreManager::new(&cfg.data, cfg.capacity, config)?);
    // Public mode checks its sign-in before anything listens: it never serves unauthenticated.
    let auth = match &cfg.public {
        Some(public) => {
            let mut public = public.clone();
            public.local_backup_keep = cfg.backup_dir.as_ref().map(|_| cfg.backup_keep);
            match Auth::start(&public, &cfg.data, &cfg.timezone) {
                Ok(auth) => {
                    auth.configure_deletions(manager.clone())?;
                    Some(auth)
                }
                Err(e) => {
                    let _ = manager.shutdown();
                    return Err(e.into());
                }
            }
        }
        None => None,
    };
    if cfg.embedder == EmbedderChoice::Hash {
        tracing::warn!(
            "--embedder hash: new stores are bound to the hashed-words test embedder for good \
             and will refuse the bge model"
        );
    }
    let listener = match tokio::net::TcpListener::bind(cfg.addr).await {
        Ok(l) => l,
        Err(e) => {
            if let Some(auth) = &auth {
                auth.shutdown().await;
            }
            let _ = manager.shutdown();
            return Err(format!("cannot listen on {}: {e}", cfg.addr).into());
        }
    };
    let local = listener.local_addr()?;

    let feed = ChangeFeed::new();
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
    let tools = Arc::new(Tools::new(
        manager.clone(),
        feed.clone(),
        wall_clock(),
        Ids::from_wall_clock(),
        Some(match &auth {
            Some(auth) => Links::with_base(auth.settings().base.clone()),
            None => Links::new(local),
        }),
        syncer.clone(),
    ));
    let dashboard = dashboard::Shutdown::new();
    let (mcp, app) = match &auth {
        None => {
            let mcp = McpHttp::new(tools.clone(), local.port(), cfg.http);
            let app = mcp.router().merge(dashboard::router_with_shutdown(
                manager.clone(),
                feed,
                dashboard.clone(),
            ));
            (mcp, app)
        }
        Some(auth) => {
            let mcp = McpHttp::public(tools.clone(), auth.clone(), cfg.http)?;
            let app = mcp
                .router()
                .merge(auth.router())
                .merge(dashboard::public_router(
                    manager.clone(),
                    feed,
                    dashboard.clone(),
                    auth.clone(),
                ));
            (mcp, app)
        }
    };
    if syncer.enabled() {
        // Repair any backlog (concepts never embedded) in the background.
        for student in manager.students()? {
            syncer.request(&student);
        }
    }
    let (stop_http, stopped) = oneshot::channel::<()>();
    let task = match &auth {
        None => tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await
        }),
        Some(auth) => {
            let limits = public::ConnLimits {
                read_timeout: auth.limits().read_timeout,
                max_connections: auth.limits().max_connections,
            };
            tokio::spawn(public::serve_public(
                listener,
                app,
                limits,
                auth.closing(),
                async move {
                    let _ = stopped.await;
                },
            ))
        }
    };
    match &auth {
        None => tracing::info!(
            "MCP on http://{local}/students/{{student}}/mcp, dashboard on http://{local}/ (data: {})",
            cfg.data.display()
        ),
        Some(auth) => tracing::info!(
            "public mode on {local}: MCP at {}, dashboard at {}/, sign-in with GitHub (data: {}, \
             auth store: {})",
            auth.settings().resource,
            auth.settings().base,
            cfg.data.display(),
            auth.store().path().display()
        ),
    }
    let backup = cfg.backup_dir.map(|root| {
        let status = auth
            .as_ref()
            .map_or_else(Default::default, |auth| auth.backup_status());
        crate::backup::Scheduler::start(
            manager.clone(),
            auth.clone(),
            root,
            cfg.backup_every,
            cfg.backup_keep,
            status,
        )
    });
    Ok(HttpServer {
        backup,
        addr: local,
        manager,
        tools,
        mcp,
        syncer,
        dashboard,
        stop_http,
        task,
        auth,
    })
}

impl HttpServer {
    /// The address it listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The MCP URL for a student identity (not escaped: pass a URL-safe one).
    pub fn mcp_url(&self, identity: &str) -> String {
        format!("http://{}/students/{identity}/mcp", self.addr)
    }

    pub fn tools(&self) -> &Arc<Tools> {
        &self.tools
    }

    pub fn manager(&self) -> &Arc<StoreManager> {
        &self.manager
    }

    pub fn mcp(&self) -> &McpHttp {
        &self.mcp
    }

    /// Public mode's sign-in (`None` in loopback mode).
    pub fn auth(&self) -> Option<&Arc<Auth>> {
        self.auth.as_ref()
    }

    /// Drains and stops everything, then checkpoints and closes the stores (module docs).
    pub async fn shutdown(self) -> Result<(), BoxError> {
        if let Some(backup) = &self.backup {
            // Free snapshot/deletion ordering and connection gates before draining requests.
            backup.request_stop();
        }
        if let Some(auth) = &self.auth {
            // Requests still sending their head or an auth body are abandoned now, not waited on.
            auth.begin_shutdown();
        }
        if !self.tools.drain(STAGE_TIMEOUT).await {
            tracing::warn!(
                "tool calls still running after {STAGE_TIMEOUT:?}; shutting down anyway"
            );
        }
        if !self.mcp.wait_responses(STAGE_TIMEOUT).await {
            tracing::warn!("MCP responses still being written after {STAGE_TIMEOUT:?}");
        }
        self.mcp.close();
        self.mcp.wait_deletion_listener().await;
        self.dashboard.trigger();
        let _ = self.stop_http.send(());
        match tokio::time::timeout(STAGE_TIMEOUT, self.task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => tracing::warn!(error = %e, "HTTP server stopped with an error"),
            Ok(Err(e)) => tracing::warn!(error = %e, "HTTP server task failed"),
            Err(_) => tracing::warn!("HTTP server did not stop within {STAGE_TIMEOUT:?}"),
        }
        if let Some(backup) = self.backup {
            backup.stop().await;
        }
        self.syncer.stop(STAGE_TIMEOUT).await;
        if let Some(auth) = &self.auth {
            auth.shutdown().await;
        }
        self.manager.shutdown()?;
        tracing::info!("stores checkpointed and closed");
        Ok(())
    }
}
