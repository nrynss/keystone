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
//! See `docs/mcp.md`, "Streamable HTTP".

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudentRoute {
    /// The store id ([`store_id`] of the URL's identity).
    pub student: String,
    /// The IANA zone from `?tz=`, if any: used only when it creates the student's store.
    pub timezone: Option<String>,
}

// Identity -> store id ----------------------------------------------------------------------------

/// Maps a student identity (the URL's `{student}` segment, percent-decoded) to a store id
/// (`store::validate_student_id`: 1 to 64 of `a-z 0-9 - _`, starting with a letter or digit, not
/// a Windows device name). Deterministic:
///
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

/// Checks a `?tz=` value: 1 to 64 bytes of `A-Z a-z 0-9 / _ + -`, a zone jiff knows (the store
/// re-checks it against Relate's zone data when it is created).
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
    crate::time::check_timezone(tz).map_err(|_| format!("unknown time zone `{tz}`"))
}

// The router --------------------------------------------------------------------------------------

/// Limits on `rmcp`'s sessions.
#[derive(Debug, Clone, Copy)]
pub struct HttpOptions {
    /// Most live sessions; an `initialize` past it gets 503 `too_many_sessions`.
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

type Mcp = StreamableHttpService<StudyServer, LocalSessionManager>;

struct HttpState {
    service: Mcp,
    sessions: Arc<LocalSessionManager>,
    max_sessions: usize,
    port: u16,
    responses: Arc<Semaphore>,
    closing: AtomicBool,
}

/// The MCP HTTP endpoint over shared [`Tools`]. Cheap to clone.
#[derive(Clone)]
pub struct McpHttp {
    state: Arc<HttpState>,
    cancel: CancellationToken,
}

impl McpHttp {
    /// The endpoint for a server listening on loopback port `port` (the `Origin` check needs
    /// it).
    pub fn new(tools: Arc<Tools>, port: u16, opts: HttpOptions) -> Self {
        let cancel = CancellationToken::new();
        let mut sessions = LocalSessionManager::default();
        sessions.session_config.keep_alive = Some(opts.session_idle);
        let sessions = Arc::new(sessions);
        let config = StreamableHttpServerConfig::default()
            .with_cancellation_token(cancel.clone())
            .with_allowed_origins(own_origins(port));
        let service = StreamableHttpService::new(
            move || Ok(StudyServer::per_request(tools.clone())),
            sessions.clone(),
            config,
        );
        Self {
            state: Arc::new(HttpState {
                service,
                sessions,
                max_sessions: opts.max_sessions.max(1),
                port,
                responses: Arc::new(Semaphore::new(RESPONSE_PERMITS as usize)),
                closing: AtomicBool::new(false),
            }),
            cancel,
        }
    }

    /// The router: [`ROUTE`] only, behind the `Host` and `Origin` guard.
    pub fn router(&self) -> Router {
        Router::new()
            .route(ROUTE, any(handle))
            .route_layer(middleware::from_fn_with_state(self.state.clone(), guard))
            .with_state(self.state.clone())
    }

    /// Live MCP sessions.
    pub async fn sessions(&self) -> usize {
        self.state.sessions.sessions.read().await.len()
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
        self.cancel.cancel();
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
    let mut res = if !host_allowed(&req) {
        refuse(StatusCode::FORBIDDEN, "forbidden_host", "host not allowed")
    } else if !origin_allowed(req.headers(), st.port) {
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteQuery {
    tz: Option<String>,
}

async fn handle(
    State(st): State<Arc<HttpState>>,
    identity: Result<Path<String>, PathRejection>,
    query: Result<Query<RouteQuery>, QueryRejection>,
    mut req: Request,
) -> Response {
    if st.closing.load(Ordering::SeqCst) {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutting_down",
            "the server is shutting down",
        );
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
    let timezone = match query {
        Ok(Query(q)) => q.tz,
        Err(_) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "bad_query",
                "the only query parameter is `tz` (an IANA zone such as Asia/Kolkata)",
            );
        }
    };
    if let Some(tz) = &timezone
        && let Err(why) = check_timezone(tz)
    {
        return refuse(StatusCode::BAD_REQUEST, "bad_timezone", why);
    }
    let post = req.method() == Method::POST;
    if post
        && !req.headers().contains_key("mcp-session-id")
        && st.sessions.sessions.read().await.len() >= st.max_sessions
    {
        let mut res = refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "too_many_sessions",
            "too many MCP sessions are open; retry later",
        );
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
        return res;
    }
    // A POST's response carries its tool result: shutdown waits for it to be written.
    let permit = if post {
        match st.responses.clone().try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => {
                return refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "shutting_down",
                    "the server is shutting down",
                );
            }
        }
    } else {
        None
    };
    req.extensions_mut()
        .insert(StudentRoute { student, timezone });
    let res = match st.service.clone().oneshot(req).await {
        Ok(res) => res,
        Err(never) => match never {},
    };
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
