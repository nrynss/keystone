//! The read-only dashboard: JSON from the named queries, live updates over SSE, and the page
//! (a SvelteKit single-page app built from `web/`, embedded in the binary). It runs inside the
//! `serve` process and shares its [`StoreManager`], because a `.rl` file is locked whole by
//! whichever `Database` has it open.
//!
//! # Routes (all `GET`, nothing writes)
//!
//! | route | body |
//! |---|---|
//! | `/api/students` | `{"students": [id, ...]}`, from the `.rl` files in the data directory |
//! | `/api/students/{id}/concepts` | `{"student", "concepts": [...], "edges": [{from, to}]}` |
//! | `/api/students/{id}/concepts/{cid}` | the concept, its history, and its transitive prerequisites and dependents |
//! | `/api/students/{id}/answers?limit=N` | the evidence log, newest first (default 200, at most 1000) |
//! | `/api/students/{id}/events` | SSE, see below |
//! | anything else | the embedded page (`index.html` is the SPA fallback for paths without a file extension) |
//!
//! Errors are JSON `{"code": "...", "error": "..."}`: 400 `bad_student_id`, 404 `not_found`
//! (unknown student, concept or route), 403 `forbidden_host`, 503 `shutting_down`, 500
//! `internal` (the cause goes to the log, not the response).
//!
//! # SSE
//!
//! A comment frame (`: ready`) is written first, so the response is flushed as soon as the
//! subscription exists. Then `event: change` with `data: {"student_id","kind"}` for each published
//! change of that student, and `event: resync` if the client fell behind the feed. A keep-alive
//! comment goes out every 20 seconds. Frames carry **no `id:` line**: the server keeps no replay
//! buffer, so there is nothing for `Last-Event-ID` to resume from, and ids that restart with the
//! process would be dropped as replays by a client holding the old cursor. A client recovers by
//! refetching the JSON each time the stream opens (Chaaya's `catchUp`).
//!
//! # Unknown students
//!
//! `StoreManager::store` creates a missing store, which a read-only GET must never do. Each
//! handler checks that `path_for(id)` is an existing file first and answers 404 otherwise, so
//! probing ids creates no files. (A student whose first write races a GET may 404 once.)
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
//! anything else). Requests whose `Host` header is not a loopback name are refused (403), which
//! stops DNS-rebinding pages from reading a student's data; there is no CORS header, so other
//! origins cannot read responses either. Responses carry `nosniff`, `no-referrer`, a CSP with
//! `frame-ancestors 'none'`, and API responses are `no-store`.

pub mod feed;
pub mod json;

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rust_embed::RustEmbed;
use serde_json::{Value as Json, json};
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

#[derive(Clone)]
struct AppState {
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
}

/// The dashboard router over `manager`, subscribed to `feed`.
pub fn router(manager: Arc<StoreManager>, feed: ChangeFeed) -> Router {
    Router::new()
        .route("/api/students", get(students))
        .route("/api/students/{id}/concepts", get(concepts))
        .route("/api/students/{id}/concepts/{cid}", get(concept))
        .route("/api/students/{id}/answers", get(answers))
        .route("/api/students/{id}/events", get(events))
        .fallback(page)
        .layer(middleware::from_fn(guard))
        .with_state(AppState { manager, feed })
}

/// Serves the dashboard on `listener` until `shutdown` completes.
pub async fn serve(
    listener: tokio::net::TcpListener,
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, router(manager, feed))
        .with_graceful_shutdown(shutdown)
        .await
}

/// Serves the embedded page: a file if there is one, `index.html` for a path with no extension
/// (a client-side route), 404 otherwise. Unknown `/api/` paths are JSON 404s.
async fn page(uri: Uri) -> Response {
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
    (
        [
            (
                header::CONTENT_TYPE,
                mime_guess::from_path(name)
                    .first_or_octet_stream()
                    .to_string(),
            ),
            (header::CACHE_CONTROL, cache.to_string()),
        ],
        file.data.into_owned(),
    )
        .into_response()
}

/// Host check (DNS rebinding) and security headers.
async fn guard(req: Request, next: Next) -> Response {
    if let Some(host) = req.headers().get(header::HOST)
        && !host.to_str().is_ok_and(is_loopback_host)
    {
        return ApiError::Forbidden.into_response();
    }
    let is_api = req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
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

/// `localhost`, `127.0.0.1` or `[::1]`, with an optional port.
fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ip, port)) if port.is_empty() || port.starts_with(':') => ip,
            _ => return false,
        }
    } else {
        host.rsplit_once(':').map_or(host, |(n, _)| n)
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1")
}

enum ApiError {
    BadId(String),
    NotFound(String),
    Forbidden,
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

/// Validates the id and checks the student exists, without creating anything.
fn require_student(manager: &StoreManager, id: &str) -> std::result::Result<(), ApiError> {
    let path = manager.path_for(id)?;
    if path.is_file() {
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
    tokio::task::spawn_blocking(move || manager.with_connection(&id, f))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "dashboard task failed");
            ApiError::Internal
        })?
        .map_err(ApiError::from)
}

async fn students(State(st): State<AppState>) -> ApiResult {
    let manager = st.manager.clone();
    let list = tokio::task::spawn_blocking(move || manager.students())
        .await
        .map_err(|_| ApiError::Internal)??;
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

async fn events(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> std::result::Result<Response, ApiError> {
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
    Ok(Sse::new(ready.chain(live))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
        .into_response())
}
