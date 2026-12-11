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
//! (unknown student, concept or route), 403 `forbidden_host`, 405 `method_not_allowed`, 409
//! `store_in_use` (another Keystone process holds the student's store; no path is shown), 503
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
//! # Public mode
//!
//! Under `keystone serve --http --public-host` the same routes are served by [`public_router`]:
//! the `Host` must be the public host, and every route needs a signed-in browser ([`SignIn`]): an
//! API request without one is 401 `unauthenticated`, a student's dashboard page is redirected to
//! the sign-in, and static assets (paths with a file extension: they hold no data) are served.
//! The public pages (`/`, `/help`, `/privacy`, `/relate`, [`is_public_page`]) are served signed-out too: the
//! page itself decides, from `/auth/me`, between the landing page and the signed-in dashboard.
//! `/` is the landing page for everyone signed in or out (#74); the signed-in list of everyone
//! lives only at `/operator`, which is indistinguishable from an unknown path for anyone but
//! the configured operator (and, with no operator configured, for everyone): signed-out it is
//! the same JSON 404 as any unknown path; signed-in it is the same SPA shell fallthrough, and
//! the page itself (told apart by `/auth/me`'s operator-only `operator` field) renders the
//! generic not-found view for anyone else. A signed-in viewer otherwise sees only their own
//! student: `/api/students` lists only them (the operator alone sees all), and any other
//! student id is 404 `not_found`, exactly like a student that does not exist. In local mode
//! there is no operator concept and loopback is trusted, so `/operator` serves the same
//! student list as `/`.
//!
//! # Local only
//!
//! There is no sign-in in [`router`], so [`serve`] is meant for a loopback address (`keystone
//! serve` refuses anything else). Requests whose `Host` header is missing, empty, duplicated, has a non-numeric
//! or out-of-range port, or is not a loopback name are refused (403), which stops DNS-rebinding
//! pages from reading a student's data; there is no CORS header, so other origins cannot read
//! responses either. Responses carry `nosniff`, a `Referrer-Policy` ([`referrer_policy`]:
//! `same-origin` for the page, `no-referrer` for the rest), a CSP with `frame-ancestors 'none'`,
//! and API responses are `no-store`.

pub mod feed;
pub mod json;

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Extension;
use axum::Router;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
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

/// Who is looking at the dashboard in public mode: a signed-in student.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    /// The student's store id.
    pub student: String,
    /// A label for the account (the GitHub login), if known.
    pub login: Option<String>,
    /// The person's name to show them (the GitHub profile name, else the login; the address
    /// for an email account), if known (#74). A label only, never an identifier.
    pub name: Option<String>,
    /// The hash of the viewer's session (event streams end with it).
    pub session: Option<String>,
}

/// The sign-in the dashboard asks in public mode (`crate::mcp::auth::Auth` implements it).
pub trait SignIn: Send + Sync + 'static {
    /// Whether the request names the public host.
    fn host_allowed(&self, req: &Request) -> bool;
    /// The signed-in viewer of a request (its session cookie), if any.
    fn viewer<'a>(
        &'a self,
        headers: &'a HeaderMap,
    ) -> Pin<Box<dyn Future<Output = Option<Viewer>> + Send + 'a>>;
    /// Where to send a browser to sign in and come back to `next` (a path).
    fn login_url(&self, next: &str) -> String;
    /// Resolves when the viewer's session ends (signed out, expired, no longer allowed): their
    /// open event streams end then.
    fn session_ended(self: Arc<Self>, viewer: Viewer) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// Whether this account is the server's operator: the one signed-in account that may open
    /// `/operator` and see every student there (#74). No operator configured: nobody.
    fn is_operator(&self, _account: &str) -> bool {
        false
    }
    /// Takes an authenticated request from this account’s shared budget.
    fn check_request(&self, _account: &str) -> std::result::Result<(), u64> {
        Ok(())
    }
    /// Revalidates a request's session under the account deletion lease. Implementations that
    /// do not expose account deletion may keep the default open admission.
    fn account_admission<'a>(
        &'a self,
        _account: &'a str,
        _headers: &'a HeaderMap,
    ) -> Pin<Box<dyn Future<Output = Option<std::fs::File>> + Send + 'a>> {
        Box::pin(async { None })
    }
    /// Most event streams one account may hold open.
    fn streams_per_account(&self) -> usize;
}

tokio::task_local! {
    static ACCOUNT_ADMISSION: Option<Arc<std::fs::File>>;
}

/// Per-request stage timings (#87): set by [`guard`] around every request, filled in as the
/// request passes the sign-in viewer lookup, the request-budget check, the account-admission
/// lease and the store open/connect + query inside [`read`]. When the whole request took
/// longer than [`SLOW_REQUEST`] the guard logs the stages at `info`, so a slow burst can be
/// attributed to a stage from the log alone. Recording is a few `Instant::now`s and a mutex
/// store per stage, and the slow log borrows the path in place: nothing is copied or logged
/// on the fast path.
#[derive(Debug, Default)]
struct Stages {
    viewer: Duration,
    admission: Duration,
    check: Duration,
    open: Duration,
    query: Duration,
}

#[derive(Debug)]
struct ReqTimings {
    start: std::time::Instant,
    stages: std::sync::Mutex<Stages>,
}

impl ReqTimings {
    fn new() -> Self {
        Self {
            start: std::time::Instant::now(),
            stages: std::sync::Mutex::new(Stages::default()),
        }
    }

    fn record(&self, f: impl FnOnce(&mut Stages)) {
        let mut stages = self
            .stages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut stages);
    }

    /// Logs the stages at `info` when the request has taken longer than [`SLOW_REQUEST`].
    fn log_slow(&self, path: &str, status: StatusCode) {
        let total = self.start.elapsed();
        if total <= SLOW_REQUEST {
            return;
        }
        let stages = self
            .stages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        tracing::info!(
            path,
            status = status.as_u16(),
            total_ms = ms(total),
            viewer_ms = ms(stages.viewer),
            admission_ms = ms(stages.admission),
            check_ms = ms(stages.check),
            open_ms = ms(stages.open),
            query_ms = ms(stages.query),
            "slow dashboard request"
        );
    }
}

/// A request slower than this logs its stage timings (#87).
const SLOW_REQUEST: Duration = Duration::from_millis(500);

tokio::task_local! {
    static REQ_TIMINGS: Arc<ReqTimings>;
}

/// Open event streams per student (public mode's cap).
#[derive(Clone, Default)]
struct StreamCounts(Arc<std::sync::Mutex<HashMap<String, usize>>>);

/// One open stream; gives its place back when the stream is dropped.
struct StreamSlot {
    counts: StreamCounts,
    student: String,
}

impl StreamCounts {
    fn take(&self, student: &str, max: usize) -> Option<StreamSlot> {
        let mut m = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = m.entry(student.to_string()).or_insert(0);
        if *n >= max {
            return None;
        }
        *n += 1;
        Some(StreamSlot {
            counts: self.clone(),
            student: student.to_string(),
        })
    }
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut m = self
            .counts
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(n) = m.get_mut(&self.student) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.student);
            }
        }
    }
}

#[derive(Clone)]
struct AppState {
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    shutdown: Shutdown,
    /// `None`: local mode, everything visible. `Some`: public mode, own data only.
    sign_in: Option<Arc<dyn SignIn>>,
    streams: StreamCounts,
}

impl AppState {
    /// In public mode, a student is visible only to themselves: anything else is the same 404
    /// as a student that does not exist.
    fn check_viewer(
        &self,
        viewer: Option<&Extension<Viewer>>,
        id: &str,
    ) -> std::result::Result<(), ApiError> {
        if self.sign_in.is_none() {
            return Ok(());
        }
        match viewer {
            Some(Extension(v)) if v.student == id => Ok(()),
            _ => Err(ApiError::NotFound(format!("no student `{id}`"))),
        }
    }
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
    build(AppState {
        manager,
        feed,
        shutdown,
        sign_in: None,
        streams: StreamCounts::default(),
    })
}

/// The dashboard in public mode: the same routes, for signed-in students, each seeing only
/// their own data (module docs, "Public mode").
pub fn public_router(
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    shutdown: Shutdown,
    sign_in: Arc<dyn SignIn>,
) -> Router {
    build(AppState {
        manager,
        feed,
        shutdown,
        sign_in: Some(sign_in),
        streams: StreamCounts::default(),
    })
}

fn build(state: AppState) -> Router {
    Router::new()
        .route("/api/students", get(students))
        .route("/api/students/{id}/concepts", get(concepts))
        .route("/api/students/{id}/concepts/{cid}", get(concept))
        .route("/api/students/{id}/answers", get(answers))
        .route("/api/students/{id}/panels", get(panels))
        .route("/api/students/{id}/events", get(events))
        .fallback(page)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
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

/// Host check (DNS rebinding), in public mode the sign-in, and security headers.
async fn guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let trimmed = req.uri().path().trim_start_matches('/');
    let is_api = trimmed == "api" || trimmed.starts_with("api/");
    let timings = Arc::new(ReqTimings::new());
    // Cloning the Uri shares its buffer (no copy), so the slow log inside the scope can
    // borrow the path in place; the fast path allocates no path string (#87 review).
    let uri = req.uri().clone();
    let mut res = REQ_TIMINGS
        .scope(timings.clone(), async move {
            let res = match &st.sign_in {
                None if host_allowed(&req) => next.run(req).await,
                Some(sign_in) if sign_in.host_allowed(&req) => {
                    signed_in(sign_in.as_ref(), is_api, req, next).await
                }
                _ => ApiError::Forbidden.into_response(),
            };
            timings.log_slow(uri.path(), res.status());
            res
        })
        .await;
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
    h.insert(header::REFERRER_POLICY, referrer_policy(h));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    if is_api {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

/// Whether `path` is a public page: the landing page at `/` and the static `/help`,
/// `/privacy` (#46) and `/relate` (#75) pages. These are served signed-out in public mode
/// (the page itself decides between the landing page and the signed-in dashboard from
/// `/auth/me`), and they reveal nothing about accounts. A trailing slash is the same page.
fn is_public_page(path: &str) -> bool {
    matches!(
        path,
        "/" | "/help" | "/help/" | "/privacy" | "/privacy/" | "/relate" | "/relate/"
    )
}

/// Whether `path` is the operator page (`/operator`, #74): the all-students list, linked from
/// nowhere. A trailing slash is the same page, so the slash variant cannot reveal it either.
/// Signed-in it needs no special case (the shell fallthrough is the cover); signed-out it is
/// named here only so its plain 404 reads as deliberate.
fn is_operator_path(path: &str) -> bool {
    matches!(path, "/operator" | "/operator/")
}

/// Whether `path` is a student's dashboard page (`/students/{id}`): the page routes that hold
/// study data. Only these send a signed-out browser to sign in; anything else that is neither a
/// public page nor a static file is a 404, so a stray or probing URL starts no sign-in.
fn is_page_route(path: &str) -> bool {
    match path.strip_prefix("/students/") {
        Some(id) => !id.is_empty() && !id.contains('/') && !id.contains('.'),
        None => false,
    }
}

/// Public mode: attaches the signed-in [`Viewer`], or refuses (API: 401) or redirects to the
/// sign-in (a student's dashboard page, on `GET`). Public pages ([`is_public_page`]) and static
/// files (a path whose last segment has an extension) hold no student data and are served to
/// anyone; any other path is a 404.
async fn signed_in(sign_in: &dyn SignIn, is_api: bool, mut req: Request, next: Next) -> Response {
    let viewer_started = std::time::Instant::now();
    let viewer = sign_in.viewer(req.headers()).await;
    if let Ok(timings) = REQ_TIMINGS.try_with(Clone::clone) {
        let elapsed = viewer_started.elapsed();
        timings.record(|s| s.viewer = elapsed);
    }
    if let Some(viewer) = viewer {
        // Signed in, `/operator` is indistinguishable at the HTTP layer (#74): like any other
        // unknown path it falls through to the SPA shell, for the operator and for everyone
        // else alike. The operator is told apart client-side (`/auth/me`'s `operator` field,
        // present only for them) and by `/api/students`; the page itself renders the generic
        // not-found view for anyone else. Signed-out, `/operator` is the plain 404 below,
        // exactly like any other unknown path (never a sign-in redirect: it is not a page
        // route).
        req.extensions_mut().insert(viewer.clone());
        if is_api {
            let check_started = std::time::Instant::now();
            let check = sign_in.check_request(&viewer.student);
            if let Ok(timings) = REQ_TIMINGS.try_with(Clone::clone) {
                let elapsed = check_started.elapsed();
                timings.record(|s| s.check = elapsed);
            }
            if let Err(wait) = check {
                return crate::mcp::auth::limits::too_many(wait, false);
            }
            let admission_started = std::time::Instant::now();
            let admission = sign_in
                .account_admission(&viewer.student, req.headers())
                .await;
            if let Ok(timings) = REQ_TIMINGS.try_with(Clone::clone) {
                let elapsed = admission_started.elapsed();
                timings.record(|s| s.admission = elapsed);
            }
            let Some(admission) = admission else {
                return ApiError::Unauthenticated.into_response();
            };
            return ACCOUNT_ADMISSION
                .scope(Some(Arc::new(admission)), next.run(req))
                .await;
        }
        return next.run(req).await;
    }
    if is_api {
        return ApiError::Unauthenticated.into_response();
    }
    let path = req.uri().path();
    if is_public_page(path) {
        // The landing, help, privacy and relate pages hold no student data and are served
        // signed-out; at `/` the page shows the landing page or the signed-in dashboard
        // from `/auth/me`.
        return next.run(req).await;
    }
    if path.rsplit('/').next().unwrap_or("").contains('.') && !path.starts_with("/.well-known/") {
        return next.run(req).await;
    }
    // The operator page signed-out is a plain 404 like any unknown path (above), so its
    // existence is not revealed by a redirect or a different answer.
    if is_operator_path(path) || !is_page_route(path) {
        return ApiError::NotFound("no such page".into()).into_response();
    }
    if req.method() != Method::GET {
        // HEAD included: only a real page load starts a sign-in.
        return ApiError::MethodNotAllowed.into_response();
    }
    let next_path = req
        .uri()
        .path_and_query()
        .map_or("/".to_string(), |p| p.as_str().to_string());
    match HeaderValue::from_str(&sign_in.login_url(&next_path)) {
        Ok(v) => (StatusCode::FOUND, [(header::LOCATION, v)]).into_response(),
        Err(_) => ApiError::Internal.into_response(),
    }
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

/// The `Referrer-Policy` for a response, by its type. Shared with the auth routes.
///
/// HTML is `same-origin`: a form a page posts back to Keystone then carries the page's real
/// `Origin`. Under `no-referrer` a browser serializes the origin of a non-CORS request (a form
/// POST) as `null`, even a same-origin one, which the forms' `Origin` check refused. Cross-origin
/// requests from the page (links, the redirect back to an OAuth client) still send no referrer.
/// Everything else (JSON, redirects, event streams, static files) stays `no-referrer`: none of it
/// is a page that submits anything, and a redirect's policy applies to the request it starts.
pub(crate) fn referrer_policy(headers: &HeaderMap) -> HeaderValue {
    let html = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/html"))
        });
    HeaderValue::from_static(if html { "same-origin" } else { "no-referrer" })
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
    Unauthenticated,
    MethodNotAllowed,
    TooManyStreams,
    StoreInUse,
    Closed,
    Internal,
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        match e {
            Error::BadStudentId { .. } => Self::BadId(e.to_string()),
            Error::StoreManagerClosed => Self::Closed,
            Error::StoreInUse => Self::StoreInUse,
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
            Self::Unauthenticated => (
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "sign in at /auth/login".into(),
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
            Self::TooManyStreams => (
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_streams",
                "too many open event streams for this account; close a dashboard tab".into(),
            ),
            // 409, not 503: the conflict is with another process's session, which lasts as long
            // as the student studies. Nothing about this server is unavailable, and a
            // Retry-After would only invite clients to poll. The page explains it and keeps its
            // minute refresh, which recovers once the other session closes.
            Self::StoreInUse => (
                StatusCode::CONFLICT,
                "store_in_use",
                Error::StoreInUse.to_string(),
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
    let admission = ACCOUNT_ADMISSION.try_with(Clone::clone).ok().flatten();
    let timings = REQ_TIMINGS.try_with(Clone::clone).ok();
    let found = tokio::task::spawn_blocking(move || -> Result<Option<T>> {
        let _admission = admission;
        let opened = std::time::Instant::now();
        // Recorded on every path out of the open/connect step, errors included, so a slow
        // failure still shows its open_ms in the slow log (#87 review).
        let record_open = |timings: &Option<Arc<ReqTimings>>| {
            if let Some(timings) = timings {
                let elapsed = opened.elapsed();
                timings.record(|s| s.open = elapsed);
            }
        };
        // `existing_store` never creates: a file removed since the check above is a 404, not a
        // fresh empty store.
        let store = match manager.existing_store(&id) {
            Ok(Some(store)) => store,
            Ok(None) => {
                record_open(&timings);
                return Ok(None);
            }
            Err(e) => {
                record_open(&timings);
                return Err(e);
            }
        };
        let mut conn = match store.connect() {
            Ok(conn) => conn,
            Err(e) => {
                record_open(&timings);
                return Err(e);
            }
        };
        record_open(&timings);
        let queried = std::time::Instant::now();
        let found = f(&mut conn).map(Some);
        if let Some(timings) = &timings {
            let elapsed = queried.elapsed();
            timings.record(|s| s.query = elapsed);
        }
        found
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "dashboard task failed");
        ApiError::Internal
    })??;
    found.ok_or(ApiError::NotFound(missing))
}

async fn students(State(st): State<AppState>, viewer: Option<Extension<Viewer>>) -> ApiResult {
    let manager = st.manager.clone();
    let admission = ACCOUNT_ADMISSION.try_with(Clone::clone).ok().flatten();
    // Public mode: only the viewer, once their store exists — except the operator (#74), who
    // alone sees every student here (the `/operator` list). `None` below is the all-students
    // list, shared with local mode.
    let only = match &st.sign_in {
        None => None,
        Some(sign_in) => match &viewer {
            Some(Extension(v)) if sign_in.is_operator(&v.student) => None,
            Some(Extension(v)) => Some(v.student.clone()),
            None => Some(String::new()),
        },
    };
    let list = tokio::task::spawn_blocking(move || {
        let _admission = admission;
        match only {
            // Public mode, not the operator: only the viewer, and only once their store exists.
            Some(only) => Ok(manager
                .path_for(&only)
                .is_ok_and(|p| crate::store::is_regular_file(&p))
                .then_some(only)
                .into_iter()
                .collect()),
            None => manager.students(),
        }
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "dashboard task failed");
        ApiError::Internal
    })??;
    Ok(axum::Json(json!({ "students": list })))
}

async fn concepts(
    State(st): State<AppState>,
    viewer: Option<Extension<Viewer>>,
    Path(id): Path<String>,
) -> ApiResult {
    st.check_viewer(viewer.as_ref(), &id)?;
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

async fn concept(
    State(st): State<AppState>,
    viewer: Option<Extension<Viewer>>,
    Path((id, cid)): Path<(String, String)>,
) -> ApiResult {
    st.check_viewer(viewer.as_ref(), &id)?;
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
    viewer: Option<Extension<Viewer>>,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> ApiResult {
    st.check_viewer(viewer.as_ref(), &id)?;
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

// Only these named reads are exposed; the registry remains the source of query text.
fn dashboard_queries() -> Json {
    let allowed = [
        queries::LIST_CONCEPTS,
        queries::LIST_SUBJECTS,
        queries::CONCEPT_SUBJECT,
        queries::LIST_REQUIRES,
        queries::READ_CONCEPT,
        queries::CONCEPT_HISTORY,
        queries::PREREQUISITE_LAYER,
        queries::DEPENDENT_LAYER,
        queries::LIST_ANSWERS,
        queries::LIST_QUESTIONS,
        queries::MASTERY_TIMELINE,
        queries::DUE_FOR_REVIEW,
        queries::NEXT_TO_STUDY,
        queries::NEXT_TO_STUDY_PROJECTED,
        queries::LIST_DEPENDENTS,
        queries::LOAD_BEARING,
        queries::WHY,
        queries::QUESTIONS_EVIDENCE,
        queries::MASTERY_SUBJECT_START,
        queries::META_READ,
    ];
    allowed
        .into_iter()
        .map(|q| (q.name.to_owned(), json!(q.text)))
        .collect()
}

// Read all panels at one timestamp. Pending reviews are projected, never applied here.
async fn panels(
    State(st): State<AppState>,
    viewer: Option<Extension<Viewer>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> ApiResult {
    st.check_viewer(viewer.as_ref(), &id)?;
    let selected = q.get("concept").cloned();
    let student = id.clone();
    let body = read(&st, id, move |conn| {
        let now = crate::time::now_utc();
        let pending = crate::mastery::list_due_for_review(conn, &now)?;
        let ids: Vec<String> = pending.iter().map(|d| d.id.clone()).collect();
        let items = crate::study::next_to_study_projected(conn, &now, 5, &ids)?;
        let items: Vec<Json> = items
            .iter()
            .map(|i| {
                json!({"concept_id": i.id,
                    "name": i.name,
                    "status": i.status.as_str(),
                    "dependents": i.dependents,
                    "evidence_count": i.evidence_count,
                    "last_practiced_at": i.last_practiced_at,
                    "days_since_last_practice": i.days_since_last_practice,
                    "rests_on_path": i.rests_on_path,
                    "subject_id": i.subject_id,
                    "subject_name": i.subject_name,
                    "explanation": i.explanation})
            })
            .collect();
        let risk = crate::study::at_risk(conn)?;
        let total_risk = risk.len();
        let risk_ids: Vec<&str> = risk.iter().map(|c| c.id.as_str()).collect();
        let risk: Vec<Json> = risk
            .iter()
            .take(20)
            .map(|c| {
                json!({"concept_id": c.id,
                    "name": c.name,
                    "dependents": c.dependents,
                    "slipped_prerequisites": c.slipped_prerequisites.iter()
            .map(|s| json!({"id":s.id,
                    "name":s.name,
                    "path":s.path,
                    "slipped_at":s.slipped_at})).collect::<Vec<_>>()})
            })
            .collect();
        let warnings = crate::study::load_bearing_warnings(conn)?;
        let total_load_bearing = warnings.len();
        let warnings: Vec<Json> = warnings
            .iter()
            .take(20)
            .map(|w| {
                json!({"concept_id":w.id,
                    "name":w.name,
                    "status":w.status.as_str(),
                    "dependents":w.dependents,
                    "message":w.message})
            })
            .collect();
        let concepts = json::rows(&queries::LIST_CONCEPTS.run(conn, Default::default())?);
        let mut due = Vec::new();
        let timezone = crate::schema::meta(conn)?.timezone;
        let mut history = json::rows(&queries::MASTERY_TIMELINE.run(conn, Default::default())?);
        for change in &mut history {
            let at = change["at"].as_str().unwrap_or_default();
            change["day"] = json!(crate::time::local_day(at, &timezone)?);
        }
        // Reports already computed for stored-due concepts below, reused by the checklists
        // loop so a due concept is evaluated once per panels snapshot, not twice. Both loops
        // share one SubjectStarts cache (#87): each subject's start scan runs once per
        // snapshot, not once per concept.
        let mut subject_starts = crate::mastery::SubjectStarts::new();
        let mut due_reports: HashMap<String, crate::mastery::LadderReport> = HashMap::new();
        for c in &concepts {
            let cid = c["id"].as_str().unwrap_or_default();
            if c["status"] == "due" {
                let r = subject_starts.evaluate(conn, cid, &now)?;
                due_reports.insert(cid.to_string(), r.clone());
                due.push(json!({"concept_id":cid,
                    "name":c["name"],
                    "dependents":c["dependents"],
                    "review_interval_days":r.review_interval_days,
                    "due_at":r.due_at,
                    "subject_id":c["subject_id"],
                    "subject_name":c["subject_name"]}));
            }
        }
        for d in &pending {
            due.push(json!({"concept_id":d.id,
                    "name":d.name,
                    "dependents":d.dependents,
                    "review_interval_days":d.review_interval_days,
                    "due_at":d.due_at,
                    "subject_id":d.subject_id,
                    "subject_name":d.subject_name}));
        }
        due.sort_by(|a, b| {
            b["dependents"]
                .as_i64()
                .cmp(&a["dependents"].as_i64())
                .then_with(|| a["concept_id"].as_str().cmp(&b["concept_id"].as_str()))
        });
        let total_due = due.len();
        due.truncate(20);
        // The per-topic mastery checklist ("score 5/8 · days 1/3 · questions 2/2") for every
        // concept, evaluated at the same snapshot time as the rest of the panels. `why` below
        // still gives the selected concept's gates in full; this exposes the same gate numbers
        // for all topics so the page need not refetch (or guess from the newest 100 answers).
        let mut checklists = Vec::with_capacity(concepts.len());
        for c in &concepts {
            let cid = c["id"].as_str().unwrap_or_default();
            let r = match due_reports.get(cid) {
                Some(r) => r.clone(),
                None => subject_starts.evaluate(conn, cid, &now)?,
            };
            checklists.push(json!({"concept_id": cid,
                "distinct_days": {"current": r.distinct_days,
                    "required": crate::mastery::MIN_DISTINCT_DAYS,
                    "met": r.distinct_days >= crate::mastery::MIN_DISTINCT_DAYS},
                "distinct_questions": {"current": r.distinct_questions,
                    "required": crate::mastery::MIN_DISTINCT_QUESTIONS,
                    "met": r.distinct_questions >= crate::mastery::MIN_DISTINCT_QUESTIONS},
                "spread": {"current_secs": r.concept_span_secs,
                    "required_secs": r.required_span_secs,
                    "met": r.spread_met},
                "score": {"current": r.score,
                    "required_practising": crate::mastery::PRACTISING_SCORE,
                    "required_mastered": crate::mastery::MASTERED_SCORE,
                    "practising_met": r.score >= crate::mastery::PRACTISING_SCORE,
                    "mastered_met": r.score >= crate::mastery::MASTERED_SCORE,
                    "slips": r.slips},
                "cooldown": {"in_cooldown": r.in_cooldown,
                    "cooldown_until": r.cooldown_until,
                    "required_hours": crate::mastery::COOLDOWN_HOURS}}));
        }
        let why = if let Some(cid) = selected {
            match crate::study::why(conn, &cid, &now) {
                Ok(r) => {
                    let g = r.gates;
                    Some(json!({"concept_id":r.id,
                    "gates":{"distinct_days":{"current":g.distinct_days.current,
                    "required":g.distinct_days.required,
                    "met":g.distinct_days.met},
                    "distinct_questions":{"current":g.distinct_questions.current,
                    "required":g.distinct_questions.required,
                    "met":g.distinct_questions.met},
                    "spread":{"current_secs":g.spread.current_secs,
                    "required_secs":g.spread.required_secs,
                    "met":g.spread.met},
                    "score":{"current":g.score.current,
                    "required_practising":g.score.required_practising,
                    "required_mastered":g.score.required_mastered,
                    "practising_met":g.score.practising_met,
                    "mastered_met":g.score.mastered_met,
                    "slips":g.score.slips},
                    "cooldown":{"in_cooldown":g.cooldown.in_cooldown,
                    "cooldown_until":g.cooldown.cooldown_until,
                    "required_hours":g.cooldown.required_hours}},
                    "blocking_chains":r.blocking_chains}))
                }
                Err(crate::Error::UnknownConcept(_)) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let questions = json::rows(&queries::LIST_QUESTIONS.run(conn, Default::default())?);
        let subjects: Vec<Json> = crate::graph::list_subjects(conn)?
            .iter()
            .map(|s| {
                json!({"id": s.id,
                "name": s.name,
                "created_at": s.created_at,
                "concepts": s.concepts,
                "mastered": s.mastered})
            })
            .collect();
        Ok(json!({"student":student,
                    "at":now,
                    "projected_due_ids":ids,
                    "queries": dashboard_queries(),
                    "study":items,
                    "risk":risk,
                    "risk_ids":risk_ids,
                    "total_risk":total_risk,
                    "warnings":warnings,
                    "total_load_bearing":total_load_bearing,
                    "due":due,
                    "total_due":total_due,
                    "history":history,
                    "timezone":timezone,
                    "checklists":checklists,
                    "subjects":subjects,
                    "why":why,
                    "questions":questions}))
    })
    .await?;
    Ok(axum::Json(body))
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
    viewer: Option<Extension<Viewer>>,
    Path(id): Path<String>,
) -> std::result::Result<Response, ApiError> {
    if st.shutdown.is_triggered() {
        return Err(ApiError::Closed);
    }
    st.check_viewer(viewer.as_ref(), &id)?;
    require_student(&st.manager, &id)?;
    // Public mode: a few streams per account, each ending with its session.
    let (slot, ended) = match (&st.sign_in, viewer) {
        (Some(sign_in), Some(Extension(v))) => {
            let Some(slot) = st.streams.take(&v.student, sign_in.streams_per_account()) else {
                return Err(ApiError::TooManyStreams);
            };
            (Some(slot), Some(sign_in.clone().session_ended(v)))
        }
        _ => (None, None),
    };
    // Subscribe before replying, so nothing published after the response head is missed. In
    // public mode, to this student's changes only: falling behind (`resync`) then says nothing
    // about other students' activity.
    let rx = if st.sign_in.is_some() {
        st.feed.subscribe_student(&id)
    } else {
        st.feed.subscribe()
    };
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
        stream: Box::pin(ready.chain(live).map(move |e| {
            let _slot = &slot;
            e
        })),
        stop: Box::pin(async move {
            match ended {
                Some(ended) => tokio::select! {
                    _ = stop.triggered() => {}
                    _ = ended => {}
                },
                None => stop.triggered().await,
            }
        }),
        done: false,
    };
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::{is_operator_path, is_page_route, is_public_page};

    #[test]
    fn public_pages_are_the_landing_help_privacy_and_relate_routes() {
        for path in [
            "/",
            "/help",
            "/help/",
            "/privacy",
            "/privacy/",
            "/relate",
            "/relate/",
        ] {
            assert!(is_public_page(path), "{path} should be public");
            assert!(!is_page_route(path), "{path} must not require sign-in");
        }
        for path in [
            "/students/ann",
            "/foo",
            "/help/extra",
            "/privacy/x",
            "/relate/x",
            "/HELP",
            "",
        ] {
            assert!(!is_public_page(path), "{path} must not be public");
        }
    }

    #[test]
    fn the_operator_page_and_its_slash_variant_are_one_page() {
        assert!(is_operator_path("/operator"));
        assert!(is_operator_path("/operator/"));
        for path in ["/", "/operatorx", "/operator/x", "/Operator", ""] {
            assert!(!is_operator_path(path), "{path}");
            assert!(!is_page_route(path), "{path} must not redirect to sign-in");
        }
    }

    #[test]
    fn only_a_students_dashboard_page_requires_sign_in() {
        assert!(is_page_route("/students/ann"));
        assert!(is_page_route("/students/gh-1001"));
        for path in [
            "/",
            "/help",
            "/students/",
            "/students",
            "/students/ann/extra",
            "/students/ann.rl",
            "/foo",
            "",
        ] {
            assert!(!is_page_route(path), "{path} must not redirect to sign-in");
        }
    }
}
