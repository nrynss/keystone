//! MCP over streamable HTTP, one URL per student: `/students/{identity}/mcp[?tz=Zone/Name]`.
//!
//! [`McpHttp`] is an axum router around `rmcp`'s streamable-HTTP service. `keystone serve
//! --http` (`crate::serve`) merges it with the dashboard router, so both share one port, one
//! `StoreManager`, one `ChangeFeed` and one [`Tools`].
//!
//! * **The student comes from each request.** The router maps the URL's `{identity}` segment to
//!   a store id ([`store_id`]) and puts a [`StudentRoute`] in the request's extensions; `rmcp`
//!   hands the request's `Parts` to the tool handler ([`StudyServer::per_request`]), which reads
//!   the route on every call. A session is pinned to the student of its first tool call.
//! * **Writes** go through the shared [`Tools`], so one student's writes are serialised by
//!   `WriterLocks` across every session and transport.
//! * **Guards**, before `rmcp` sees anything: the dashboard's loopback `Host` allowlist (DNS
//!   rebinding) and an `Origin` check (a request that carries `Origin` must come from this
//!   server's own loopback origin), then the identity and the zone. `rmcp`'s own `Host` and
//!   `Origin` checks stay on behind these.
//! * **Sessions** are bounded ([`HttpOptions::max_sessions`]: a new session past it gets 503)
//!   and expire after [`HttpOptions::session_idle`] without traffic (`rmcp`'s keep-alive).
//! * **Shutdown** ([`McpHttp::wait_responses`], [`McpHttp::close`]): after `Tools::drain`, wait
//!   for every POST response to be written, then cancel the sessions.
//!
//! **Public mode** ([`McpHttp::public`], `keystone serve --http --public-host`): the endpoint is
//! `/mcp` and the student comes from the access token ([`crate::mcp::auth::Auth::authenticate`]),
//! never from the URL; `/students/{identity}/mcp` is 404. The guards are the public host and this
//! server's own `https` origin. Everything after the student is known (sessions, bodies,
//! shutdown, the session pin) is shared with the loopback endpoint.
//!
//! See `docs/mcp.md`, "Streamable HTTP" and "Hosted (public mode)".

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use unicode_normalization::UnicodeNormalization;

pub use sessions::BoundedSessions;

use super::auth::{Auth, MCP_PATH};
use super::tools::WriterLocks;
use super::{StudyServer, Tools};
use crate::dashboard::{host_allowed, is_loopback_host};
use crate::store::{MAX_STUDENT_ID_LEN, validate_student_id};

/// The MCP route. `{student}` is the student's identity (see [`store_id`]).
pub const ROUTE: &str = "/students/{student}/mcp";

/// Longest identity in the URL, in characters.
pub const MAX_IDENTITY: usize = 128;

/// Longest `tz` value, in bytes.
pub const MAX_TIMEZONE: usize = 64;

/// Hex digits of the identity hash in a hashed store id (64 bits).
const HASH_HEX: usize = 16;

/// The student a request is for: what the HTTP layer puts in the request's extensions for the
/// tool handler.
#[derive(Clone)]
pub struct StudentRoute {
    /// The store id ([`store_id`] of the URL's identity).
    pub student: String,
    /// The IANA zone from `?tz=`, if any: used only when it creates the student's store.
    pub timezone: Option<String>,
    /// Public mode: the student is a signed-in account, not a URL.
    pub public: bool,
    /// Public-mode auth used again at actual tool dispatch, after transport/body delays.
    pub auth: Option<Arc<crate::mcp::auth::Auth>>,
    /// Public account generation captured before transport admission.
    pub generation: u64,
}

// Identity -> store id ----------------------------------------------------------------------------

/// Maps a student identity (the URL's `{student}` segment, percent-decoded) to a store id
/// (`store::validate_student_id`: 1 to 64 of `a-z 0-9 - _`, starting with a letter or digit, not
/// a Windows device name). Deterministic:
///
/// 0. The identity is NFC-normalised first, so the same visible name typed on systems that
///    compose it differently (macOS file names are NFD) is one student. Case is kept: `Ann` and
///    `ann` are two students.
/// 1. The identity must be 1 to [`MAX_IDENTITY`] characters with no control character
///    (`Err` otherwise, naming why).
/// 2. Its *slug*: ASCII letters lowercased, digits, `-` and `_` kept, every run of other
///    characters replaced by one `-`, leading `-`/`_` and trailing `-` trimmed.
/// 3. If the slug **is** the identity, the identity is a valid store id, and it does not end in
///    `-` plus 16 lowercase hex digits, the id is the identity unchanged (`ann`, `ann-2`).
/// 4. Otherwise the id is the slug cut to 47 characters (trailing `-`/`_` trimmed), `-`, and the
///    first 16 hex digits of the SHA-256 of the identity's UTF-8 bytes; an empty slug gives
///    `h-` and the hash. So `Ann` is `ann-` plus a hash, never `ann`.
///
/// No two identities share an id unless their 64-bit hashes collide: ids from step 3 never end in
/// `-` and 16 hex digits and ids from step 4 always do, step 3 is the identity itself, and two
/// step-4 ids are equal only if their hashes are.
pub fn store_id(identity: &str) -> Result<String, &'static str> {
    let identity: String = identity.nfc().collect();
    let identity = identity.as_str();
    let chars = identity.chars().count();
    if chars == 0 {
        return Err("empty");
    }
    if chars > MAX_IDENTITY {
        return Err("longer than 128 characters");
    }
    if identity.chars().any(char::is_control) {
        return Err("contains a control character");
    }
    let slug = slug(identity);
    if slug == identity && validate_student_id(identity).is_ok() && !looks_hashed(identity) {
        return Ok(slug);
    }
    let hash: String = Sha256::digest(identity.as_bytes())
        .iter()
        .take(HASH_HEX / 2)
        .map(|b| format!("{b:02x}"))
        .collect();
    let keep = MAX_STUDENT_ID_LEN - HASH_HEX - 1;
    let base: String = slug.chars().take(keep).collect();
    let base = base.trim_end_matches(['-', '_']);
    let id = if base.is_empty() {
        format!("h-{hash}")
    } else {
        format!("{base}-{hash}")
    };
    debug_assert!(validate_student_id(&id).is_ok(), "{id}");
    Ok(id)
}

fn slug(identity: &str) -> String {
    let mut out = String::with_capacity(identity.len());
    let mut replaced = false;
    for c in identity.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
            out.push(c);
            replaced = false;
        } else if !replaced {
            out.push('-');
            replaced = true;
        }
    }
    out.trim_start_matches(['-', '_'])
        .trim_end_matches('-')
        .to_string()
}

/// Ends in `-` and 16 lowercase hex digits, with something before: the shape of a hashed id.
fn looks_hashed(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() > HASH_HEX + 1
        && b[b.len() - HASH_HEX - 1] == b'-'
        && b[b.len() - HASH_HEX..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

/// Checks a `?tz=` value: 1 to 64 bytes of `A-Z a-z 0-9 / _ + -`, and a zone a store can be
/// created in (`schema::check_timezone`: exactly the check store creation makes, so exact case
/// and Relate's zone set; `asia/kolkata`, `posixrules` and `Factory` are refused). Nothing
/// touches the disk.
pub fn check_timezone(tz: &str) -> Result<(), String> {
    if tz.is_empty() || tz.len() > MAX_TIMEZONE {
        return Err("`tz` must be 1 to 64 characters".into());
    }
    if !tz
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
    {
        return Err("`tz` must be an IANA zone name such as Asia/Kolkata".into());
    }
    crate::schema::check_timezone(tz).map_err(|_| {
        format!("unknown time zone `{tz}` (IANA names are case-sensitive, e.g. Asia/Kolkata)")
    })
}

/// The `tz` parameter of a raw query string. A literal `+` stays `+` (zone names such as
/// `Etc/GMT+5` have one and none has a space); `%XX` is decoded. Any other parameter, a repeated
/// `tz`, a bad escape or non-UTF-8 is an error.
pub fn parse_query(query: Option<&str>) -> Result<Option<String>, &'static str> {
    let mut tz = None;
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key != "tz" {
            return Err("the only query parameter is `tz` (an IANA zone such as Asia/Kolkata)");
        }
        if tz.is_some() {
            return Err("`tz` is given twice");
        }
        tz = Some(percent_decode(value).ok_or("`tz` is not valid percent-encoded UTF-8")?);
    }
    Ok(tz)
}

fn percent_decode(v: &str) -> Option<String> {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

// The router --------------------------------------------------------------------------------------

/// Limits on `rmcp`'s sessions.
#[derive(Debug, Clone, Copy)]
pub struct HttpOptions {
    /// Most live sessions (at least 1); an `initialize` past it gets 503 `too_many_sessions`.
    /// A hard cap ([`BoundedSessions`]).
    pub max_sessions: usize,
    /// A session with no traffic for this long is closed (the client then starts a new one).
    pub session_idle: Duration,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            max_sessions: 1024,
            session_idle: Duration::from_secs(30 * 60),
        }
    }
}

/// Permits for in-flight POST responses (far above any real load; the semaphore's maximum is
/// much higher).
const RESPONSE_PERMITS: u32 = 1 << 16;

/// Largest POST body, as `rmcp`'s own default.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// The streamable-HTTP session header.
const SESSION_HEADER: &str = "mcp-session-id";

type Mcp = StreamableHttpService<StudyServer, BoundedSessions>;

/// Where requests come from and how the student is found.
enum Mode {
    /// Loopback: the student is in the URL; `Host` and `Origin` are loopback (`port` is the
    /// listening port).
    Loopback { port: u16 },
    /// Public: the student is in the access token; `Host` and `Origin` are the public host's.
    Public(Arc<Auth>),
}

struct HttpState {
    service: Mcp,
    sessions: Arc<BoundedSessions>,
    mode: Mode,
    responses: Arc<Semaphore>,
    closing: AtomicBool,
    cancel: CancellationToken,
    deletion_listener: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Public mode: one lock per account, held by an `initialize` from making room through
    /// recording the new session's owner, so one account's `initialize`s run one at a time and
    /// cannot close each other's sessions part-way through creation. Bounded as
    /// [`WriterLocks`] is: idle entries are pruned past [`WriterLocks::PRUNE_AT`].
    init_locks: WriterLocks,
}

/// The MCP HTTP endpoint over shared [`Tools`]. Cheap to clone.
#[derive(Clone)]
pub struct McpHttp {
    state: Arc<HttpState>,
}

impl McpHttp {
    /// The endpoint for a server listening on loopback port `port` (the `Origin` check needs
    /// it). Panics if `opts.max_sessions` is 0 (`serve::start` refuses it first).
    pub fn new(tools: Arc<Tools>, port: u16, opts: HttpOptions) -> Self {
        let config = StreamableHttpServerConfig::default().with_allowed_origins(own_origins(port));
        Self::build(tools, opts, config, Mode::Loopback { port })
    }

    /// The endpoint for public mode: `/mcp`, the student from the access token that `auth`
    /// checks. `rmcp`'s own `Host` and `Origin` checks are set to the public host and origin.
    /// Configure this before opening any stores, including background embedding work. Existing
    /// disk stores are supported, but already opened handles cannot acquire a logical byte cap.
    /// Repeating the same configuration is harmless; conflicting or late setup returns an error.
    /// Panics if `opts.max_sessions` is 0.
    pub fn public(tools: Arc<Tools>, auth: Arc<Auth>, opts: HttpOptions) -> Result<Self, String> {
        let limits = auth.limits();
        tools
            .manager()
            .set_quotas(limits.max_stores, limits.store_bytes)?;
        tools.set_quotas(
            limits.store_concepts,
            limits.store_questions,
            limits.store_answers,
        )?;
        let s = auth.settings();
        // rmcp matches an origin entry without a port on any port: give it the explicit one.
        let origin = match url::Url::parse(&s.base) {
            Ok(u) if u.port().is_none() => {
                format!("{}:{}", s.base, u.port_or_known_default().unwrap_or(443))
            }
            _ => s.base.clone(),
        };
        let config = StreamableHttpServerConfig::default()
            .with_allowed_hosts([s.host.clone()])
            .with_allowed_origins([origin]);
        Ok(Self::build(tools, opts, config, Mode::Public(auth)))
    }

    fn build(
        tools: Arc<Tools>,
        opts: HttpOptions,
        config: StreamableHttpServerConfig,
        mode: Mode,
    ) -> Self {
        assert!(opts.max_sessions > 0, "max_sessions must be at least 1");
        let cancel = CancellationToken::new();
        let sessions = Arc::new(BoundedSessions::new(opts.max_sessions, opts.session_idle));
        let (deletions, deletion_auth) = match &mode {
            Mode::Public(auth) => (
                Some(auth.subscribe_account_deletions()),
                Some(Arc::downgrade(auth)),
            ),
            Mode::Loopback { .. } => (None, None),
        };
        let service = StreamableHttpService::new(
            move || Ok(StudyServer::per_request(tools.clone())),
            sessions.clone(),
            // No SSE priming event (an empty `data:` before the answer). Keystone keeps no event
            // store, so a client could never resume from it anyway, and Gemini's connector gave
            // up after the primed reply to `initialize` (2026-12-10). (`json_response` would be
            // plainer still, but rmcp honours it only for stateless servers.)
            config
                .with_sse_retry(None)
                .with_cancellation_token(cancel.clone()),
        );
        let http = Self {
            state: Arc::new(HttpState {
                service,
                sessions,
                mode,
                responses: Arc::new(Semaphore::new(RESPONSE_PERMITS as usize)),
                closing: AtomicBool::new(false),
                cancel,
                init_locks: WriterLocks::default(),
                deletion_listener: Mutex::new(None),
            }),
        };
        if let (Some(mut deletions), Some(deletion_auth)) = (deletions, deletion_auth)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let sessions = http.state.sessions.clone();
            let cancel = http.state.cancel.clone();
            let listener = runtime.spawn(async move {
                loop {
                    let received = tokio::select! {
                        _ = cancel.cancelled() => break,
                        received = deletions.recv() => received,
                    };
                    match received {
                        Ok((account, generation)) => {
                            sessions.close_account_before(&account, generation).await
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            // Reconcile against current per-account generations so a lost event
                            // never closes a session established after a deletion completed.
                            let Some(auth) = deletion_auth.upgrade() else {
                                break;
                            };
                            sessions.close_stale_generations(&auth).await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            *http
                .state
                .deletion_listener
                .lock()
                .expect("listener mutex poisoned") = Some(listener);
        }
        http
    }

    /// The router: [`ROUTE`] only (loopback), or `/mcp` with [`ROUTE`] answering 404 (public),
    /// behind the `Host` and `Origin` guard.
    pub fn router(&self) -> Router {
        let router = match self.state.mode {
            Mode::Loopback { .. } => Router::new().route(ROUTE, any(handle)),
            Mode::Public(_) => Router::new()
                .route(MCP_PATH, any(handle_public))
                .route(ROUTE, any(not_in_public_mode)),
        };
        router
            .route_layer(middleware::from_fn_with_state(self.state.clone(), guard))
            .with_state(self.state.clone())
    }

    /// Live MCP sessions.
    pub async fn sessions(&self) -> usize {
        self.state.sessions.count()
    }

    /// Waits up to `timeout` for every POST response under way to be written (call after
    /// `Tools::drain`, so the last tool results reach their clients). Returns whether they all
    /// were.
    pub async fn wait_responses(&self, timeout: Duration) -> bool {
        tokio::time::timeout(timeout, self.state.responses.acquire_many(RESPONSE_PERMITS))
            .await
            .is_ok_and(|p| p.is_ok())
    }

    /// Refuses new requests (503 `shutting_down`) and ends every session and its streams.
    pub fn close(&self) {
        self.state.closing.store(true, Ordering::SeqCst);
        self.state.cancel.cancel();
    }

    /// Wait for the public account-deletion listener to release its receiver on shutdown.
    pub async fn wait_deletion_listener(&self) {
        let listener = self
            .state
            .deletion_listener
            .lock()
            .expect("listener mutex poisoned")
            .take();
        if let Some(listener) = listener {
            let _ = listener.await;
        }
    }
}

/// This server's own origins: `http://` and a loopback name with the listening port.
fn own_origins(port: u16) -> Vec<String> {
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .map(|h| format!("http://{h}:{port}"))
        .collect()
}

/// A browser `Origin` that is this server's own: `http://` plus a loopback host and exactly the
/// listening port (80 when the origin names none). `null`, `https`, other hosts or ports, a path
/// and duplicates are refused. A request with no `Origin` (every non-browser client) passes.
fn origin_allowed(headers: &HeaderMap, port: u16) -> bool {
    let origins: Vec<_> = headers.get_all(header::ORIGIN).iter().collect();
    let origin = match origins.as_slice() {
        [] => return true,
        [o] => match o.to_str() {
            Ok(o) => o,
            Err(_) => return false,
        },
        _ => return false,
    };
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    if !is_loopback_host(authority) {
        return false;
    }
    let explicit = match authority.strip_prefix('[') {
        Some(rest) => rest.split_once("]:").map(|(_, p)| p),
        None => authority.split_once(':').map(|(_, p)| p),
    };
    match explicit {
        Some(p) => p.parse::<u16>().is_ok_and(|p| p == port),
        None => port == 80,
    }
}

fn refuse(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        axum::Json(json!({ "code": code, "error": message.into() })),
    )
        .into_response()
}

/// `Host` and `Origin` checks, then security headers.
async fn guard(State(st): State<Arc<HttpState>>, req: Request, next: Next) -> Response {
    let (host_ok, origin_ok) = match &st.mode {
        Mode::Loopback { port } => (host_allowed(&req), origin_allowed(req.headers(), *port)),
        Mode::Public(auth) => (
            auth.settings().host_allowed(&req),
            auth.settings().mcp_origin_allowed(req.headers()),
        ),
    };
    let mut res = if !host_ok {
        refuse(StatusCode::FORBIDDEN, "forbidden_host", "host not allowed")
    } else if !origin_ok {
        refuse(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "origin not allowed",
        )
    } else {
        next.run(req).await
    };
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn handle(
    State(st): State<Arc<HttpState>>,
    identity: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
    req: Request,
) -> Response {
    if st.closing.load(Ordering::SeqCst) {
        return shutting_down();
    }
    let student = match identity
        .map_err(|_| "not valid UTF-8")
        .and_then(|Path(i)| store_id(&i))
    {
        Ok(id) => id,
        Err(why) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "bad_student_id",
                format!("bad student identity in the URL: {why}"),
            );
        }
    };
    let timezone = match parse_query(query.as_deref()) {
        Ok(tz) => tz,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, "bad_query", why),
    };
    if let Some(tz) = &timezone
        && let Err(why) = check_timezone(tz)
    {
        return refuse(StatusCode::BAD_REQUEST, "bad_timezone", why);
    }
    dispatch(
        &st,
        StudentRoute {
            student,
            timezone,
            public: false,
            auth: None,
            generation: 0,
        },
        req,
    )
    .await
}

/// Public mode's `/mcp`: the bearer token says who the student is (`gh-<GitHub user id>`). A
/// new student's store is created in the zone of `?tz=` if given, else the zone chosen at
/// sign-in, else the server's default.
async fn handle_public(
    State(st): State<Arc<HttpState>>,
    RawQuery(query): RawQuery,
    req: Request,
) -> Response {
    if st.closing.load(Ordering::SeqCst) {
        return shutting_down();
    }
    let Mode::Public(auth) = &st.mode else {
        return not_in_public_mode().await;
    };
    // A DELETE with the session header but no `Authorization` header ends the session as its
    // owner. Gemini's connector ends each session this way; a 401 made it give up. This needs
    // no secret beyond the session id: the id is a random, unguessable value that only the
    // client which opened the session holds, so it is itself the proof of ownership, and
    // ending a session reveals and changes no study data. Anything else still needs a token.
    if req.method() == Method::DELETE
        && !req.headers().contains_key(header::AUTHORIZATION)
        && let Some(id) = req
            .headers()
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    {
        let Some(owner) = st.sessions.owner(&id) else {
            return unknown_session();
        };
        return dispatch(
            &st,
            StudentRoute {
                student: owner,
                timezone: None,
                public: true,
                auth: None,
                generation: 0,
            },
            req,
        )
        .await;
    }
    let token = match auth.authenticate(req.headers()).await {
        Ok(t) => t,
        Err(res) => return res,
    };
    if let Err(wait) = auth.check_account_request(&token.account) {
        return crate::mcp::auth::limits::too_many(wait, false);
    }
    let admission = match auth.account_admission(&token.account) {
        Ok(Some(lease)) => lease,
        _ => {
            return refuse(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "this account may no longer sign in to this server",
            );
        }
    };
    // The first bearer check happens before waiting for account admission. A deletion may have
    // completed in that gap, so recheck the same header under the lease before initialize can
    // register a transport or an existing session can dispatch.
    let token = match auth.authenticate(req.headers()).await {
        Ok(current) if current.account == token.account => current,
        Ok(_) => {
            return refuse(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "the access token is no longer valid",
            );
        }
        Err(response) => return response,
    };
    if let Some(id) = req
        .headers()
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        && st.sessions.generation(id) != Some(auth.session_generation(&token.account))
    {
        return unknown_session();
    }
    let query_tz = match parse_query(query.as_deref()) {
        Ok(tz) => tz,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, "bad_query", why),
    };
    if let Some(tz) = &query_tz
        && let Err(why) = check_timezone(tz)
    {
        return refuse(StatusCode::BAD_REQUEST, "bad_timezone", why);
    }
    let timezone = query_tz.or(token.tz);
    let generation = auth.session_generation(&token.account);
    let response = dispatch(
        &st,
        StudentRoute {
            student: token.account,
            timezone,
            public: true,
            auth: Some(auth.clone()),
            generation,
        },
        req,
    )
    .await;
    drop(admission);
    response
}

/// The 404 for an MCP session that is unknown, or that belongs to another account.
fn unknown_session() -> Response {
    refuse(
        StatusCode::NOT_FOUND,
        "session_not_found",
        "no such MCP session: start a new one",
    )
}

async fn not_in_public_mode() -> Response {
    refuse(
        StatusCode::NOT_FOUND,
        "not_found",
        "per-student URLs are for loopback mode; this server's MCP endpoint is /mcp",
    )
}

/// Everything after the student is known: the session cap, the body, the response permit, and
/// `rmcp`.
async fn dispatch(st: &HttpState, route: StudentRoute, req: Request) -> Response {
    let post = req.method() == Method::POST;
    let session = req
        .headers()
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let opens_session = post && session.is_none();
    // Public mode: the account whose `initialize` this is, and its per-session cap.
    let account_init = match &st.mode {
        Mode::Public(auth) if opens_session && route.public => {
            // Per account: a rate on new sessions (checked first, without waiting) ...
            if let Err(wait) = auth.check_mcp_init(&route.student) {
                return crate::mcp::auth::limits::too_many(wait, false);
            }
            Some(auth.limits().mcp_sessions_per_account)
        }
        _ => None,
    };
    // ... and a cap on live ones, applied below under the account's lock: an account at its cap
    // closes its oldest to make room, so the server-wide check waits until then.
    if opens_session && account_init.is_none() && st.sessions.is_full() {
        return too_many_sessions();
    }
    // Public mode: a session belongs to the account that opened it, for every verb (POST, the
    // GET event stream, DELETE). Another account's request is told it does not exist.
    if route.public
        && let Some(id) = &session
        && st
            .sessions
            .owner(id)
            .is_none_or(|owner| owner != route.student)
    {
        return unknown_session();
    }
    let body_timeout = match &st.mode {
        Mode::Public(auth) => Some(auth.limits().read_timeout),
        Mode::Loopback { .. } => None,
    };
    // Read a POST's body first, racing shutdown, so a client that never finishes its upload holds
    // no response permit and cannot delay shutdown.
    let mut req = if post {
        let (parts, body) = req.into_parts();
        let declared = parts
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
        if declared.is_some_and(|n| n > MAX_BODY) {
            return refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "the request body is over 4 MiB",
            );
        }
        let read = async {
            match body_timeout {
                Some(t) => tokio::time::timeout(t, axum::body::to_bytes(body, MAX_BODY))
                    .await
                    .map_err(|_| ()),
                None => Ok(axum::body::to_bytes(body, MAX_BODY).await),
            }
        };
        let bytes = tokio::select! {
            read = read => match read {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(_)) => return refuse(
                    StatusCode::BAD_REQUEST,
                    "bad_body",
                    "the request body could not be read or is over 4 MiB",
                ),
                Err(()) => return refuse(
                    StatusCode::REQUEST_TIMEOUT,
                    "body_timeout",
                    "the request body took too long to arrive",
                ),
            },
            _ = st.cancel.cancelled() => return shutting_down(),
        };
        Request::from_parts(parts, Body::from(bytes))
    } else {
        req
    };
    // A POST's response carries its tool result: shutdown waits for it to be written.
    let permit = if post {
        match st.responses.clone().try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => return shutting_down(),
        }
    } else {
        None
    };
    // One account's `initialize`s run one at a time from here until the new session's owner is
    // recorded: otherwise two could both pass the cap, and the second's room-making would close
    // the first's session while `rmcp` is still creating it (a 500). Other accounts do not wait.
    let account_lock = match account_init {
        Some(cap) => {
            let guard = tokio::select! {
                g = st.init_locks.lock(&route.student) => g,
                _ = st.cancel.cancelled() => return shutting_down(),
            };
            st.sessions
                .close_excess(&route.student, cap.saturating_sub(1))
                .await;
            if st.sessions.is_full() {
                return too_many_sessions();
            }
            Some(guard)
        }
        None => None,
    };
    let owner = route.public.then(|| route.student.clone());
    let owner_generation = route.generation;
    req.extensions_mut().insert(route);
    let res = match st.service.clone().oneshot(req).await {
        Ok(res) => res,
        Err(never) => match never {},
    };
    if opens_session
        && let Some(owner) = owner
        && let Some(id) = res
            .headers()
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
        && let Mode::Public(auth) = &st.mode
    {
        st.sessions.set_owner(
            id,
            owner,
            owner_generation,
            auth.limits().mcp_initialize_timeout,
            st.cancel.clone(),
        );
    }
    drop(account_lock);
    // Lost the race for the server's last place to another account (or, in loopback mode, to
    // any other `initialize`): `BoundedSessions` refused the session and `rmcp` answered 500.
    if opens_session && res.status() == StatusCode::INTERNAL_SERVER_ERROR && st.sessions.is_full() {
        return too_many_sessions();
    }
    res.map(|body| {
        let body = Body::new(body);
        match permit {
            Some(permit) => Body::from_stream(body.into_data_stream().map(move |chunk| {
                let _held = &permit;
                chunk
            })),
            None => body,
        }
    })
}

fn shutting_down() -> Response {
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "shutting_down",
        "the server is shutting down",
    )
}

fn too_many_sessions() -> Response {
    let mut res = refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "too_many_sessions",
        "too many MCP sessions are open; retry later",
    );
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
    res
}

mod sessions {
    //! `rmcp`'s in-memory session manager with a hard cap on live sessions.

    use super::Auth;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    use rmcp::model::{
        ClientJsonRpcMessage, ClientNotification, JsonRpcNotification, ServerJsonRpcMessage,
    };
    use rmcp::transport::streamable_http_server::session::local::{
        LocalSessionManager, LocalSessionManagerError,
    };
    use rmcp::transport::streamable_http_server::session::{EventStore, ServerSseMessage};
    use rmcp::transport::streamable_http_server::{SessionId, SessionManager};
    use tokio_stream::Stream;

    /// Why a session operation failed.
    #[derive(Debug, thiserror::Error)]
    pub enum SessionsError {
        #[error("too many MCP sessions")]
        Full,
        #[error(transparent)]
        Local(#[from] LocalSessionManagerError),
    }

    #[derive(Debug, Default)]
    struct Slots {
        /// Sessions being created right now.
        reserved: usize,
        /// Sessions created and not yet closed.
        live: HashSet<SessionId>,
    }

    /// [`LocalSessionManager`] with at most `max` sessions. A place is reserved atomically
    /// before a session is created and released when it closes: by `DELETE`, or when its worker
    /// ends (idle expiry, a failed or missing `initialize`, shutdown), or when its creation fails
    /// or is abandoned. `rmcp` calls [`SessionManager::close_session`] in every one of the
    /// closing cases.
    #[derive(Debug)]
    pub struct BoundedSessions {
        inner: LocalSessionManager,
        max: usize,
        slots: Mutex<Slots>,
        /// Public mode: the account that opened each session, and when (an increasing number:
        /// the per-account cap closes the oldest).
        owners: Mutex<Owners>,
    }

    #[derive(Debug, Default)]
    struct Owners {
        map: HashMap<SessionId, (String, u64, u64, Option<CancellationToken>)>,
        seq: u64,
    }

    /// Releases a reservation, also when the create future is dropped part-way.
    struct Reservation<'a>(&'a Mutex<Slots>);

    impl Drop for Reservation<'_> {
        fn drop(&mut self) {
            lock(self.0).reserved -= 1;
        }
    }

    fn lock(m: &Mutex<Slots>) -> MutexGuard<'_, Slots> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    impl BoundedSessions {
        pub fn new(max: usize, idle: Duration) -> Self {
            let mut inner = LocalSessionManager::default();
            inner.session_config.keep_alive = Some(idle);
            Self {
                inner,
                max,
                slots: Mutex::default(),
                owners: Mutex::default(),
            }
        }

        fn owners(&self) -> MutexGuard<'_, Owners> {
            self.owners.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// The account that opened a session (public mode), if it is recorded.
        pub fn owner(&self, id: &str) -> Option<String> {
            self.owners().map.get(id).map(|(a, _, _, _)| a.clone())
        }

        pub fn generation(&self, id: &str) -> Option<u64> {
            self.owners()
                .map
                .get(id)
                .map(|(_, generation, _, _)| *generation)
        }

        /// Record ownership and arm a cancellable deadline only for a still-live session.
        pub fn set_owner(
            self: &Arc<Self>,
            id: &str,
            account: String,
            generation: u64,
            timeout: Duration,
            shutdown: CancellationToken,
        ) {
            let id: SessionId = id.into();
            let slots = lock(&self.slots);
            if slots.live.contains(&id) {
                let mut o = self.owners();
                o.seq += 1;
                let seq = o.seq;
                let pending = CancellationToken::new();
                o.map.insert(
                    id.clone(),
                    (account, generation, seq, Some(pending.clone())),
                );
                let sessions = Arc::downgrade(self);
                tokio::spawn(async move {
                    tokio::select! {
                        _ = pending.cancelled() => {},
                        _ = shutdown.cancelled() => {},
                        _ = tokio::time::sleep(timeout) => {
                            if let Some(sessions) = sessions.upgrade() { sessions.expire_uninitialized(&id).await; }
                        }
                    }
                });
            }
        }

        pub fn mark_initialized(&self, id: &str) {
            if let Some((_, _, _, pending)) = self.owners().map.get_mut(id)
                && let Some(pending) = pending.take()
            {
                pending.cancel();
            }
        }

        pub async fn expire_uninitialized(&self, id: &str) {
            let should_close = {
                let mut owners = self.owners();
                if owners
                    .map
                    .get(id)
                    .is_some_and(|(_, _, _, pending)| pending.is_some())
                {
                    owners.map.remove(id);
                    true
                } else {
                    false
                }
            };
            if should_close {
                let _ = SessionManager::close_session(self, &id.into()).await;
            }
        }

        /// Closes `account`'s oldest sessions until it owns at most `keep`: each ends its
        /// streams and frees its place, as a `DELETE` would.
        pub async fn close_excess(&self, account: &str, keep: usize) {
            let excess: Vec<SessionId> = {
                let o = self.owners();
                let mut mine: Vec<(u64, SessionId)> = o
                    .map
                    .iter()
                    .filter(|(_, (a, _, _, _))| a == account)
                    .map(|(id, (_, _, seq, _))| (*seq, id.clone()))
                    .collect();
                mine.sort();
                let n = mine.len().saturating_sub(keep);
                mine.into_iter().take(n).map(|(_, id)| id).collect()
            };
            for id in excess {
                tracing::debug!(account, session = %id, "closing the account's oldest MCP session");
                if let Err(e) = SessionManager::close_session(self, &id).await {
                    tracing::debug!(error = %e, "closing an MCP session");
                }
            }
        }

        /// Ends transports older than the deletion generation; fresh sessions can survive if
        /// they registered before this asynchronous cleanup event is handled.
        pub async fn close_account_before(&self, account: &str, generation: u64) {
            let ids: Vec<SessionId> = self
                .owners()
                .map
                .iter()
                .filter(|(_, (owner, session_generation, _, _))| {
                    owner == account && *session_generation < generation
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                let _ = SessionManager::close_session(self, &id).await;
            }
        }

        pub async fn close_stale_generations(&self, auth: &Auth) {
            let ids: Vec<SessionId> = self
                .owners()
                .map
                .iter()
                .filter(|(_, (account, generation, _, _))| {
                    *generation < auth.session_generation(account)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                let _ = SessionManager::close_session(self, &id).await;
            }
        }

        /// Sessions live or being created.
        pub fn count(&self) -> usize {
            let s = lock(&self.slots);
            s.reserved + s.live.len()
        }

        pub fn is_full(&self) -> bool {
            self.count() >= self.max
        }
    }

    impl SessionManager for BoundedSessions {
        type Error = SessionsError;
        type Transport = <LocalSessionManager as SessionManager>::Transport;

        async fn create_session(&self) -> Result<(SessionId, Self::Transport), Self::Error> {
            let reservation = {
                let mut s = lock(&self.slots);
                if s.reserved + s.live.len() >= self.max {
                    return Err(SessionsError::Full);
                }
                s.reserved += 1;
                Reservation(&self.slots)
            };
            let (id, transport) = self.inner.create_session().await?;
            lock(&self.slots).live.insert(id.clone());
            drop(reservation);
            Ok((id, transport))
        }

        async fn initialize_session(
            &self,
            id: &SessionId,
            message: ClientJsonRpcMessage,
        ) -> Result<ServerJsonRpcMessage, Self::Error> {
            Ok(self.inner.initialize_session(id, message).await?)
        }

        async fn has_session(&self, id: &SessionId) -> Result<bool, Self::Error> {
            Ok(self.inner.has_session(id).await?)
        }

        async fn close_session(&self, id: &SessionId) -> Result<(), Self::Error> {
            let closed = self.inner.close_session(id).await;
            lock(&self.slots).live.remove(id);
            if let Some((_, _, _, Some(pending))) = self.owners().map.remove(id) {
                pending.cancel();
            }
            Ok(closed?)
        }

        async fn create_stream(
            &self,
            id: &SessionId,
            message: ClientJsonRpcMessage,
        ) -> Result<impl Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error>
        {
            Ok(self.inner.create_stream(id, message).await?)
        }

        async fn accept_message(
            &self,
            id: &SessionId,
            message: ClientJsonRpcMessage,
        ) -> Result<(), Self::Error> {
            let initialized = matches!(
                &message,
                ClientJsonRpcMessage::Notification(JsonRpcNotification {
                    notification: ClientNotification::InitializedNotification(_),
                    ..
                })
            );
            self.inner.accept_message(id, message).await?;
            if initialized {
                self.mark_initialized(id);
            }
            Ok(())
        }

        async fn create_standalone_stream(
            &self,
            id: &SessionId,
        ) -> Result<impl Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error>
        {
            Ok(self.inner.create_standalone_stream(id).await?)
        }

        async fn resume(
            &self,
            id: &SessionId,
            last_event_id: String,
        ) -> Result<impl Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error>
        {
            Ok(self.inner.resume(id, last_event_id).await?)
        }

        fn event_store(&self) -> Option<Arc<dyn EventStore>> {
            self.inner.event_store()
        }
    }

    #[cfg(test)]
    mod quota_tests {
        use super::*;

        #[tokio::test]
        async fn pending_deadlines_cancel_on_completion_close_eviction_and_shutdown() {
            let shutdown = CancellationToken::new();
            let sessions = Arc::new(BoundedSessions::new(4, Duration::from_secs(3600)));
            let ids: Vec<SessionId> = ["initialized", "deleted", "evicted", "shutdown"]
                .into_iter()
                .map(Into::into)
                .collect();
            for id in &ids {
                lock(&sessions.slots).live.insert(id.clone());
            }
            for id in &ids {
                sessions.set_owner(
                    id,
                    "a".into(),
                    0,
                    Duration::from_secs(3600),
                    shutdown.clone(),
                );
            }
            let tokens: Vec<_> = ids
                .iter()
                .map(|id| sessions.owners().map.get(id).unwrap().3.clone().unwrap())
                .collect();
            sessions.mark_initialized(&ids[0]);
            assert!(tokens[0].is_cancelled());
            let _ = SessionManager::close_session(&*sessions, &ids[1]).await;
            assert!(tokens[1].is_cancelled());
            sessions.close_excess("a", 1).await;
            assert!(tokens[2].is_cancelled());
            shutdown.cancel();
            let weak = Arc::downgrade(&sessions);
            drop(sessions);
            tokio::task::yield_now().await;
            assert!(
                weak.upgrade().is_none(),
                "pending timers must not retain the session manager"
            );
        }

        #[tokio::test]
        async fn expiry_releases_slot_and_owner() {
            let sessions = Arc::new(BoundedSessions::new(1, Duration::from_secs(3600)));
            let id: SessionId = "expired".into();
            lock(&sessions.slots).live.insert(id.clone());
            sessions.set_owner(
                &id,
                "a".into(),
                0,
                Duration::from_millis(10),
                CancellationToken::new(),
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
            assert_eq!(sessions.count(), 0);
            assert!(sessions.owner(&id).is_none());
        }

        #[tokio::test]
        async fn delayed_deletion_cleanup_keeps_fresh_generation() {
            let sessions = Arc::new(BoundedSessions::new(3, Duration::from_secs(3600)));
            let shutdown = CancellationToken::new();
            for (id, generation) in [("old", 0), ("fresh", 1)] {
                let id: SessionId = id.into();
                lock(&sessions.slots).live.insert(id.clone());
                sessions.set_owner(
                    &id,
                    "gh-1".into(),
                    generation,
                    Duration::from_secs(3600),
                    shutdown.clone(),
                );
            }
            sessions.close_account_before("gh-1", 1).await;
            assert!(sessions.owner("old").is_none());
            assert_eq!(sessions.generation("fresh"), Some(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_ids_pass_through_and_everything_else_is_hashed() {
        assert_eq!(store_id("ann").unwrap(), "ann");
        assert_eq!(store_id("ann-2_b").unwrap(), "ann-2_b");
        let upper = store_id("Ann").unwrap();
        assert!(
            upper.starts_with("ann-") && upper.len() == 4 + 16,
            "{upper}"
        );
        assert_ne!(store_id("Ann").unwrap(), store_id("ANN").unwrap());
        assert_eq!(store_id("Ann").unwrap(), store_id("Ann").unwrap());
        // Reserved, leading punctuation, dots, spaces, non-ASCII: all hashed, all valid.
        for i in [
            "con",
            "_ann",
            "a.b",
            "ann smith",
            "ann@example.com",
            "Zoë",
            "日本",
            "../../etc",
            "-",
        ] {
            let id = store_id(i).unwrap();
            assert!(validate_student_id(&id).is_ok(), "{i} -> {id}");
            assert!(looks_hashed(&id), "{i} -> {id}");
            assert_ne!(id, i);
        }
        assert!(store_id("日本").unwrap().starts_with("h-"));
        // An identity shaped like a hashed id is hashed too, so it cannot take another's id.
        let hashed = store_id("Ann").unwrap();
        assert_ne!(store_id(&hashed).unwrap(), hashed);
        // Long identities are cut and hashed; 64 characters at most.
        let long = "a".repeat(100);
        let id = store_id(&long).unwrap();
        assert_eq!(id.len(), 64);
        assert_ne!(store_id(&"a".repeat(101)).unwrap(), id);
    }

    #[test]
    fn many_distinct_identities_get_distinct_ids_and_nfc_nfd_agree() {
        use std::collections::HashMap;
        // Identities built to collide on their slugs: case, punctuation, accents, scripts,
        // hash-shaped suffixes, reserved names, lengths around the cut.
        let parts = [
            "ann",
            "Ann",
            "ANN",
            "a.nn",
            "a nn",
            "a-nn",
            "a_nn",
            "an-n",
            "ånn",
            "Zoë",
            "日本",
            "",
            "con",
            "-",
            "_",
            "x-0123456789abcdef",
            "ann-0123456789abcdef",
        ];
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut check = |identity: String| {
            let Ok(id) = store_id(&identity) else { return };
            assert!(validate_student_id(&id).is_ok(), "{identity:?} -> {id}");
            let nfc: String = identity.nfc().collect();
            if let Some(other) = seen.insert(id.clone(), nfc.clone()) {
                assert_eq!(other, nfc, "{other:?} and {nfc:?} share {id}");
            }
        };
        for a in parts {
            for b in parts {
                for sep in ["", "-", " ", ".", "@", "/"] {
                    check(format!("{a}{sep}{b}"));
                }
            }
        }
        for n in 1..=130 {
            check("a".repeat(n));
            check(format!("{}!", "b".repeat(n)));
        }
        for i in 0..20_000 {
            check(format!("student-{i}"));
            check(format!("Student {i}"));
        }
        assert!(seen.len() > 40_000, "{}", seen.len());
        // The same name composed (NFC) and decomposed (NFD) is one student.
        let nfc = "Zo\u{e9}";
        let nfd = "Zoe\u{301}";
        assert_ne!(nfc, nfd);
        assert_eq!(store_id(nfc).unwrap(), store_id(nfd).unwrap());
    }

    #[test]
    fn the_query_keeps_a_literal_plus() {
        assert_eq!(parse_query(None), Ok(None));
        assert_eq!(parse_query(Some("")), Ok(None));
        assert_eq!(
            parse_query(Some("tz=Etc/GMT+5")),
            Ok(Some("Etc/GMT+5".into()))
        );
        assert_eq!(
            parse_query(Some("tz=Etc%2FGMT%2B5")),
            Ok(Some("Etc/GMT+5".into()))
        );
        assert!(parse_query(Some("tz=a&tz=b")).is_err());
        assert!(parse_query(Some("zone=UTC")).is_err());
        assert!(parse_query(Some("tz=%G1")).is_err());
        assert!(parse_query(Some("tz=%2")).is_err());
        assert!(parse_query(Some("tz=%FF")).is_err());
        assert!(check_timezone("Etc/GMT+5").is_ok());
    }

    #[test]
    fn bad_identities_are_refused() {
        assert!(store_id("").is_err());
        assert!(store_id(&"a".repeat(129)).is_err());
        assert!(store_id("a\u{0}b").is_err());
        assert!(store_id("a\nb").is_err());
        assert!(store_id(&"é".repeat(128)).is_ok());
    }

    #[test]
    fn zones_are_checked() {
        assert!(check_timezone("Asia/Kolkata").is_ok());
        assert!(check_timezone("UTC").is_ok());
        assert!(check_timezone("America/Argentina/Buenos_Aires").is_ok());
        assert!(check_timezone("Mars/Olympus_Mons").is_err());
        assert!(check_timezone("").is_err());
        assert!(check_timezone("Asia/Kolkata\n").is_err());
        assert!(check_timezone(&"A".repeat(65)).is_err());
    }

    #[test]
    fn origins_must_be_this_servers_own() {
        let h = |o: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
            m
        };
        assert!(origin_allowed(&HeaderMap::new(), 7878));
        for ok in [
            "http://127.0.0.1:7878",
            "http://localhost:7878",
            "http://[::1]:7878",
        ] {
            assert!(origin_allowed(&h(ok), 7878), "{ok}");
        }
        for bad in [
            "http://127.0.0.1:7879",
            "http://127.0.0.1",
            "https://127.0.0.1:7878",
            "http://evil.example:7878",
            "http://127.0.0.1.evil.example:7878",
            "http://localhost:7878/x",
            "null",
            "http://[::1]",
        ] {
            assert!(!origin_allowed(&h(bad), 7878), "{bad}");
        }
        assert!(origin_allowed(&h("http://localhost"), 80));
        let mut two = h("http://127.0.0.1:7878");
        two.append(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:7878"),
        );
        assert!(!origin_allowed(&two, 7878));
    }
}
