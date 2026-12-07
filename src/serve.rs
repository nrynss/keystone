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
//! [`StoreManager::shutdown`] checkpoints every open store and releases its lock. Each stage
//! waits at most 10 s.
//!
//! **Public mode** ([`HttpConfig::public`], `--public-host`): any listen address, the public
//! host only, OAuth sign-in ([`crate::mcp::auth`]), MCP at `/mcp` with the student from the
//! access token, the dashboard for signed-in students' own data, and `/healthz`. It refuses to
//! start without the upstream sign-in configured. Loopback mode is unchanged.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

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
        Some(public) => match Auth::start(public, &cfg.data, &cfg.timezone) {
            Ok(auth) => Some(auth),
            Err(e) => {
                let _ = manager.shutdown();
                return Err(e.into());
            }
        },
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
    if syncer.enabled() {
        // Repair any backlog (concepts never embedded) in the background.
        for student in manager.students()? {
            syncer.request(&student);
        }
    }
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
            let mcp = McpHttp::public(tools.clone(), auth.clone(), cfg.http);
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
            let read_timeout = auth.limits().read_timeout;
            tokio::spawn(serve_public(listener, app, read_timeout, async move {
                let _ = stopped.await;
            }))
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
    Ok(HttpServer {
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

/// Public mode's accept loop: `axum::serve` with what it lacks for a server on the internet. A
/// request's headers must arrive within `read_timeout` (slowloris: hyper's HTTP/1 header-read
/// timeout, which `axum::serve` leaves off), and each request carries its TCP peer
/// ([`ConnectInfo`]) for the per-client limits. Bodies are timed by the routes that read them.
/// Stops accepting at `shutdown`, then lets open connections finish (the caller bounds the
/// wait).
async fn serve_public(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    read_timeout: Duration,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    use axum::extract::ConnectInfo;
    use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
    use hyper_util::server::conn::auto::Builder;
    use hyper_util::server::graceful::GracefulShutdown;
    use hyper_util::service::TowerToHyperService;

    let graceful = GracefulShutdown::new();
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(read_timeout);
    builder
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(Some(Duration::from_secs(30)));
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(e) => {
                    // Out of file descriptors and the like: back off rather than spin.
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };
        let service = TowerToHyperService::new(tower::ServiceExt::map_request(
            app.clone(),
            move |mut req: axum::http::Request<hyper::body::Incoming>| {
                req.extensions_mut().insert(ConnectInfo(peer));
                req.map(axum::body::Body::new)
            },
        ));
        let conn = builder
            .serve_connection_with_upgrades(TokioIo::new(stream), service)
            .into_owned();
        let conn = graceful.watch(conn);
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                tracing::trace!(error = %e, "connection ended");
            }
        });
    }
    drop(listener);
    graceful.shutdown().await;
    Ok(())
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
        if !self.tools.drain(STAGE_TIMEOUT).await {
            tracing::warn!(
                "tool calls still running after {STAGE_TIMEOUT:?}; shutting down anyway"
            );
        }
        if !self.mcp.wait_responses(STAGE_TIMEOUT).await {
            tracing::warn!("MCP responses still being written after {STAGE_TIMEOUT:?}");
        }
        self.mcp.close();
        self.dashboard.trigger();
        let _ = self.stop_http.send(());
        match tokio::time::timeout(STAGE_TIMEOUT, self.task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => tracing::warn!(error = %e, "HTTP server stopped with an error"),
            Ok(Err(e)) => tracing::warn!(error = %e, "HTTP server task failed"),
            Err(_) => tracing::warn!("HTTP server did not stop within {STAGE_TIMEOUT:?}"),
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
