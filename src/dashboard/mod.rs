//! The read-only dashboard: JSON from the named queries, live updates over SSE, and the page
//! (a SvelteKit single-page app built from `web/`, embedded in the binary). It runs inside the
//! `serve` process and shares its [`StoreManager`], because a `.rl` file is locked whole by
//! whichever `Database` has it open.
//!
//! # Routes (all `GET` / `HEAD`, nothing writes)
//!
//! | route | body |
//! |---|---|
//! | `/api/students` | `{"students": [id, ...]}`, from the regular `.rl` files in the data directory |
//! | `/api/students/{id}/concepts` | `{"student", "concepts": [...], "edges": [{from, to}]}` |
//! | `/api/students/{id}/concepts/{cid}` | the concept, its history, and its transitive prerequisites and dependents |
//! | `/api/students/{id}/answers?limit=N` | the evidence log, newest first (default 200, at most 1000) |
//! | `/api/students/{id}/events` | SSE, see below |
//! | anything else | the embedded page (`index.html` is the SPA fallback for paths without a file extension) |
//!
//! Errors are JSON `{"code": "...", "error": "..."}`: 400 `bad_student_id`, 404 `not_found`
//! (unknown student, concept or route), 403 `forbidden_host`, 405 `method_not_allowed`, 503
//! `shutting_down`, 500 `internal` (the cause goes to the log, not the response).
//!
//! # SSE
//!
//! A comment frame (`: ready`) is written first, so the response is flushed as soon as the
//! subscription exists. Then `event: change` with `data: {"student_id","kind"}` for each published
//! change of that student, and `event: resync` if the client fell behind the feed. A keep-alive
//! comment goes out every 20 seconds. Frames carry **no `id:` line**: the server keeps no replay
//! buffer, so there is nothing for `Last-Event-ID` to resume from, and ids that restart with the
//! process would be dropped as replays by a client holding the old cursor. A client recovers by
//! refetching the JSON each time the stream opens (Chaaya's `catchUp`). On shutdown, [`serve`]
//! triggers [`Shutdown`] so every open SSE stream ends promptly and new ones receive 503
//! `shutting_down`, letting graceful shutdown finish and release the `StoreManager`.
//!
//! # Unknown students
//!
//! `StoreManager::store` creates a missing store, which a read-only GET must never do. Each
//! handler checks that `path_for(id)` is an existing regular file first and uses
//! [`StoreManager::existing_store`] (which re-checks under the slot lock) instead of `store`,
//! answering 404 otherwise so probing ids or symlinks creates no files. (Relate has no
//! open-without-create flag, so a file deleted in the microsecond between that check and
//! `Database::open` would still create an empty store.)
//!
//! # Never exposed
//!
//! Only read queries that return no `AnswerKey` data are used; `read_question_key` is not reachable
//! from here. Answers include what the student typed, which is the student's own data; the page
//! renders it as text only.
//!
//! # Live updates
//!
//! Writers publish to the [`ChangeFeed`] after a commit (see [`feed`]); each SSE stream forwards
//! the events for its student and the page refetches the JSON.
//!
//! # The embedded page
//!
//! `web/build/` (the output of `npm run build` in `web/`) is embedded with `rust-embed`. `build.rs`
//! points the embed at a one-file stub when that directory has no `index.html`, so `cargo build`
//! and `cargo test` work without Node. See `docs/dashboard.md`.
//!
//! # Local only
//!
//! There is no sign-in, so [`serve`] is meant for a loopback address (`keystone serve` refuses
//! anything else). Requests whose `Host` header is missing, empty, duplicated, has a non-numeric
//! or out-of-range port, or is not a loopback name are refused (403), which stops DNS-rebinding
//! pages from reading a student's data; there is no CORS header, so other origins cannot read
//! responses either. Responses carry `nosniff`, `no-referrer`, a CSP with
//! `frame-ancestors 'none'`, and API responses are `no-store`.

pub mod feed;
pub mod json;

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rust_embed::RustEmbed;
use serde_json::{Value as Json, json};
use tokio::sync::watch;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;

pub use feed::{Change, ChangeFeed, ChangeKind};

use crate::graph_walk::{self, Reached};
use crate::queries::{self, params, s};
use crate::store::StoreManager;
use crate::{Error, Result};

/// The built page. `KEYSTONE_WEB_DIR` is set by `build.rs`.
#[derive(RustEmbed)]
#[folder = "$KEYSTONE_WEB_DIR"]
struct Page;

/// Default and largest page of `/answers`.
const DEFAULT_ANSWERS: usize = 200;
const MAX_ANSWERS: usize = 1000;

/// Tells every open SSE stream to end and makes new ones refuse with 503. [`serve`] triggers it
/// when its shutdown future completes; without this an open stream would keep the server (and so
/// the caller's `StoreManager::shutdown`) waiting forever.
#[derive(Debug, Clone)]
pub struct Shutdown {
    tx: Arc<watch::Sender<bool>>,
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl Shutdown {
    pub fn new() -> Self {
        Self {
            tx: Arc::new(watch::channel(false).0),
        }
    }

    /// Ends every open event stream; later ones are refused. Idempotent.
    pub fn trigger(&self) {
        self.tx.send_replace(true);
    }

    fn is_triggered(&self) -> bool {
        *self.tx.borrow()
    }

    /// Completes once triggered.
    async fn triggered(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|done| *done).await;
    }
}

#[derive(Clone)]
struct AppState {
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    shutdown: Shutdown,
}

/// The dashboard router over `manager`, subscribed to `feed`. Its event streams end only when the
/// connection closes; use [`router_with_shutdown`] to be able to end them.
pub fn router(manager: Arc<StoreManager>, feed: ChangeFeed) -> Router {
    router_with_shutdown(manager, feed, Shutdown::new())
}

/// Like [`router`], with a [`Shutdown`] that ends the event streams.
pub fn router_with_shutdown(
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    shutdown: Shutdown,
) -> Router {
    Router::new()
        .route("/api/students", get(students))
        .route("/api/students/{id}/concepts", get(concepts))
        .route("/api/students/{id}/concepts/{cid}", get(concept))
        .route("/api/students/{id}/answers", get(answers))
        .route("/api/students/{id}/events", get(events))
        .fallback(page)
        .layer(middleware::from_fn(guard))
        .with_state(AppState {
            manager,
            feed,
            shutdown,
        })
}

/// Serves the dashboard on `listener` until `shutdown` completes, then ends every open event
/// stream (and refuses new ones with 503 `shutting_down`) so the server can finish. It does not
/// shut the `StoreManager` down: the caller does that once this returns.
pub async fn serve(
    listener: tokio::net::TcpListener,
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let stop = Shutdown::new();
    let trigger = stop.clone();
    axum::serve(listener, router_with_shutdown(manager, feed, stop))
        .with_graceful_shutdown(async move {
            shutdown.await;
            trigger.trigger();
        })
        .await
}

/// Serves the embedded page: a file if there is one, `index.html` for a path with no extension
/// (a client-side route), 404 otherwise. Unknown `/api/` paths are JSON 404s. Only `GET` and
/// `HEAD` are allowed.
async fn page(method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return ApiError::MethodNotAllowed.into_response();
    }
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return ApiError::NotFound("no such route".into()).into_response();
    }
    let path = if path.is_empty() { "index.html" } else { path };
    let (file, name) = match Page::get(path) {
        Some(f) => (f, path),
        None if !path.rsplit('/').next().unwrap_or("").contains('.') => {
            match Page::get("index.html") {
                Some(f) => (f, "index.html"),
                None => return ApiError::NotFound("no page".into()).into_response(),
            }
        }
        None => return ApiError::NotFound("no such file".into()).into_response(),
    };
    let cache = if name.starts_with("_app/immutable/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let bytes = file.data.into_owned();
    let headers = [
        (
            header::CONTENT_TYPE,
            mime_guess::from_path(name)
                .first_or_octet_stream()
                .to_string(),
        ),
        (header::CACHE_CONTROL, cache.to_string()),
        (header::CONTENT_LENGTH, bytes.len().to_string()),
    ];
    if method == Method::HEAD {
        (headers, ()).into_response()
    } else {
        (headers, bytes).into_response()
    }
}

/// Host check (DNS rebinding) and security headers.
async fn guard(req: Request, next: Next) -> Response {
    let host_ok = host_allowed(&req);
    let trimmed = req.uri().path().trim_start_matches('/');
    let is_api = trimmed == "api" || trimmed.starts_with("api/");
    let mut res = if host_ok {
        next.run(req).await
    } else {
        ApiError::Forbidden.into_response()
    };
    if res.status() == StatusCode::METHOD_NOT_ALLOWED
        && !res.headers().contains_key(header::CONTENT_TYPE)
    {
        // The router's own 405 (a known route, the wrong method) has no body: give it ours.
        let allow = res.headers().get(header::ALLOW).cloned();
        res = ApiError::MethodNotAllowed.into_response();
        if let Some(allow) = allow {
            res.headers_mut().insert(header::ALLOW, allow);
        }
    }
    let h = res.headers_mut();
    // The page's own script policy is a <meta> CSP that SvelteKit writes with script hashes;
    // the header adds what a <meta> cannot (frame-ancestors) and locks the JSON down entirely.
    let csp = if is_api {
        "default-src 'none'; frame-ancestors 'none'"
    } else {
        "frame-ancestors 'none'; object-src 'none'; base-uri 'none'"
    };
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    if is_api {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

/// Checks an address to listen on: only `127.0.0.1` or `::1`. There is no sign-in, so nothing
/// but loopback, and the `Host` allowlist ([`host_allowed`]) accepts only `localhost`,
/// `127.0.0.1` and `[::1]`, so another loopback address such as `127.0.0.2` would refuse every
/// request.
pub fn check_listen_addr(addr: std::net::SocketAddr) -> std::result::Result<(), String> {
    let ip = addr.ip();
    if ip == std::net::Ipv4Addr::LOCALHOST || ip == std::net::Ipv6Addr::LOCALHOST {
        return Ok(());
    }
    if ip.is_loopback() {
        return Err(format!(
            "{addr}: listen on 127.0.0.1 or [::1]; requests to other loopback addresses fail the \
             Host check (localhost, 127.0.0.1 and [::1] only)"
        ));
    }
    Err(format!(
        "{addr} is not a loopback address: the MCP endpoint and the dashboard have no sign-in"
    ))
}

/// The host allowlist (DNS rebinding): exactly one `Host` header (or, with none, the request
/// target's authority) naming a loopback host ([`is_loopback_host`]). Shared with the MCP HTTP
/// transport.
pub(crate) fn host_allowed<B>(req: &axum::http::Request<B>) -> bool {
    let hosts: Vec<_> = req.headers().get_all(header::HOST).iter().collect();
    match hosts.as_slice() {
        [h] => h.to_str().is_ok_and(is_loopback_host),
        [] => req
            .uri()
            .authority()
            .is_some_and(|a| is_loopback_host(a.as_str())),
        _ => false,
    }
}

/// `localhost`, `127.0.0.1` or `[::1]` (any letter case), with an optional valid port (1..=65535).
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let valid_port = |p: &str| {
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|n| n > 0)
    };
    if let Some(rest) = host.strip_prefix('[') {
        let Some((ip, port)) = rest.split_once(']') else {
            return false;
        };
        if ip != "::1" {
            return false;
        }
        return port.is_empty() || port.strip_prefix(':').is_some_and(valid_port);
    }
    let name = match host.rsplit_once(':') {
        Some((n, port)) if valid_port(port) => n,
        Some(_) => return false,
        None => host,
    };
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1"
}

enum ApiError {
    BadId(String),
    NotFound(String),
    Forbidden,
    MethodNotAllowed,
    Closed,
    Internal,
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        match e {
            Error::BadStudentId { .. } => Self::BadId(e.to_string()),
            Error::StoreManagerClosed => Self::Closed,
            e => {
                tracing::error!(error = %e, "dashboard query failed");
                Self::Internal
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, msg) = match self {
            Self::BadId(m) => (StatusCode::BAD_REQUEST, "bad_student_id", m),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, "not_found", m),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden_host",
                "host not allowed".into(),
            ),
            Self::MethodNotAllowed => {
                let body = axum::Json(json!({
                    "code": "method_not_allowed",
                    "error": "only GET and HEAD are allowed"
                }));
                return (
                    StatusCode::METHOD_NOT_ALLOWED,
                    [(header::ALLOW, "GET, HEAD")],
                    body,
                )
                    .into_response();
            }
            Self::Closed => (
                StatusCode::SERVICE_UNAVAILABLE,
                "shutting_down",
                "shutting down".into(),
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "internal error".into(),
            ),
        };
        (status, axum::Json(json!({ "code": code, "error": msg }))).into_response()
    }
}

type ApiResult = std::result::Result<axum::Json<Json>, ApiError>;

/// Validates the id and checks the student exists as a regular file, without creating anything.
fn require_student(manager: &StoreManager, id: &str) -> std::result::Result<(), ApiError> {
    let path = manager.path_for(id)?;
    if crate::store::is_regular_file(&path) {
        Ok(())
    } else {
        Err(ApiError::NotFound(format!("no student `{id}`")))
    }
}

/// Runs `f` on a blocking thread with a fresh connection (Relate is synchronous). The
/// connection never crosses an `.await`.
async fn read<T: Send + 'static>(
    st: &AppState,
    id: String,
    f: impl FnOnce(&mut relate::Connection) -> Result<T> + Send + 'static,
) -> std::result::Result<T, ApiError> {
    require_student(&st.manager, &id)?;
    let manager = st.manager.clone();
    let missing = format!("no student `{id}`");
    let found = tokio::task::spawn_blocking(move || -> Result<Option<T>> {
        // `existing_store` never creates: a file removed since the check above is a 404, not a
        // fresh empty store.
        let Some(store) = manager.existing_store(&id)? else {
            return Ok(None);
        };
        let mut conn = store.connect()?;
        f(&mut conn).map(Some)
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "dashboard task failed");
        ApiError::Internal
    })??;
    found.ok_or(ApiError::NotFound(missing))
}

async fn students(State(st): State<AppState>) -> ApiResult {
    let manager = st.manager.clone();
    let list = tokio::task::spawn_blocking(move || manager.students())
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "dashboard task failed");
            ApiError::Internal
        })??;
    Ok(axum::Json(json!({ "students": list })))
}

async fn concepts(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let student = id.clone();
    let (concepts, edges) = read(&st, id, |conn| {
        let c = queries::LIST_CONCEPTS.run(conn, Default::default())?;
        let e = queries::LIST_REQUIRES.run(conn, Default::default())?;
        Ok((json::rows(&c), json::rows(&e)))
    })
    .await?;
    Ok(axum::Json(
        json!({ "student": student, "concepts": concepts, "edges": edges }),
    ))
}

fn reached(list: Vec<Reached>) -> Json {
    list.into_iter()
        .map(|r| {
            json!({ "id": r.id, "name": r.name, "status": r.status, "depth": r.depth, "via": r.via })
        })
        .collect()
}

async fn concept(State(st): State<AppState>, Path((id, cid)): Path<(String, String)>) -> ApiResult {
    let student = id.clone();
    let want = cid.clone();
    let found = read(&st, id, move |conn| {
        let p = || params([("id", s(&want))]);
        let r = queries::READ_CONCEPT.run(conn, p())?;
        let Some(concept) = json::rows(&r).into_iter().next() else {
            return Ok(None);
        };
        let history = json::rows(&queries::CONCEPT_HISTORY.run(conn, p())?);
        let prereqs = graph_walk::concept_prerequisites(conn, &want)?;
        let deps = graph_walk::concept_dependents(conn, &want)?;
        Ok(Some(json!({
            "concept": concept,
            "history": history,
            "prerequisites": reached(prereqs),
            "dependents": reached(deps),
        })))
    })
    .await?;
    match found {
        Some(mut body) => {
            body["student"] = json!(student);
            Ok(axum::Json(body))
        }
        None => Err(ApiError::NotFound(format!("no concept `{cid}`"))),
    }
}

async fn answers(
    State(st): State<AppState>,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> ApiResult {
    let limit = q
        .as_deref()
        .unwrap_or("")
        .split('&')
        .find_map(|kv| kv.strip_prefix("limit="))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_ANSWERS)
        .clamp(1, MAX_ANSWERS);
    let student = id.clone();
    let (rows, total) = read(&st, id, move |conn| {
        let mut rows = json::rows(&queries::LIST_ANSWERS.run(conn, Default::default())?);
        let total = rows.len();
        rows.truncate(limit);
        Ok((rows, total))
    })
    .await?;
    Ok(axum::Json(
        json!({ "student": student, "total": total, "answers": rows }),
    ))
}

struct UntilShutdown<S> {
    stream: Pin<Box<S>>,
    stop: Pin<Box<dyn Future<Output = ()> + Send>>,
    done: bool,
}

impl<S: tokio_stream::Stream> tokio_stream::Stream for UntilShutdown<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        if self.stop.as_mut().poll(cx).is_ready() {
            self.done = true;
            return Poll::Ready(None);
        }
        self.stream.as_mut().poll_next(cx)
    }
}

async fn events(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> std::result::Result<Response, ApiError> {
    if st.shutdown.is_triggered() {
        return Err(ApiError::Closed);
    }
    require_student(&st.manager, &id)?;
    // Subscribe before replying, so nothing published after the response head is missed.
    let rx = st.feed.subscribe();
    let ready = tokio_stream::once(Ok::<_, Infallible>(Event::default().comment("ready")));
    let live = BroadcastStream::new(rx).filter_map(move |msg| {
        let event = match msg {
            Ok(c) if c.student_id == id => Event::default()
                .event("change")
                .json_data(json!({ "student_id": c.student_id, "kind": c.kind.as_str() })),
            Ok(_) => return None,
            // Fell behind: tell the page to refetch everything.
            Err(BroadcastStreamRecvError::Lagged(_)) => {
                Ok(Event::default().event("resync").data(""))
            }
        };
        Some(Ok::<_, Infallible>(event.unwrap_or_default()))
    });
    let stop = st.shutdown.clone();
    let stream = UntilShutdown {
        stream: Box::pin(ready.chain(live)),
        stop: Box::pin(async move { stop.triggered().await }),
        done: false,
    };
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
        .into_response())
}
