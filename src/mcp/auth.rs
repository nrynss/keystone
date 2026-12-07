//! Public mode's sign-in: Keystone as an OAuth 2.1 authorization server and protected resource
//! for MCP over HTTP (the MCP authorization spec, revision 2026-07-28), with GitHub as the
//! upstream identity, and the same GitHub sign-in for the dashboard.
//!
//! * [`oauth`]: the authorization server: metadata (RFC 9728, RFC 8414), Dynamic Client
//!   Registration (RFC 7591), Client ID Metadata Documents ([`cimd`]), the authorization code
//!   flow with PKCE S256 and a consent page, the token endpoint (refresh tokens rotate, reuse
//!   revokes the family), revocation (RFC 7009). Tokens are audience-bound (RFC 8707).
//! * [`github`]: the upstream sign-in. The account is the GitHub numeric user id, and its store
//!   id is `gh-<id>`.
//! * [`store`]: where clients, codes, tokens and sessions live: `auth.rl`, a Relate store of
//!   its own, holding only hashes of secrets.
//! * [`session`]: the dashboard's browser sign-in (an `HttpOnly`, `Secure`, `SameSite=Lax`
//!   cookie) and the [`crate::dashboard::SignIn`] the dashboard asks who is looking.
//! * [`Auth::authenticate`]: the bearer check on `/mcp`.
//!
//! `rmcp` (3.12) has OAuth support for clients only (discovery, registration, PKCE, token
//! refresh); it has nothing for the server side beyond `Host`/`Origin` checks, so this is a
//! small axum layer. The tests drive it with `rmcp`'s own client (`AuthorizationManager`).
//!
//! See `docs/mcp.md`, "Hosted (public mode)".

pub mod cimd;
pub mod github;
pub mod limits;
pub mod oauth;
mod pages;
pub mod session;
pub mod store;

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use url::Url;

pub use github::{GithubConfig, GithubEndpoints, GithubUser, Secret};
pub use limits::{ClientIp, ClientKey, Limiter, Rate};
pub use store::{AuthStore, TokenInfo};

use crate::dashboard::is_loopback_host;

/// The one scope: the student's study record through Keystone's tools.
pub const SCOPE: &str = "keystone";

/// Scopes a client may ask for. `offline_access` is accepted (and listed in the authorization
/// server's metadata, so claude.ai asks for it) but changes nothing: refresh tokens are always
/// issued.
pub const SCOPES_ACCEPTED: &[&str] = &[SCOPE, "offline_access"];

/// The MCP endpoint in public mode.
pub const MCP_PATH: &str = "/mcp";

/// The build's commit (`build.rs`: `KEYSTONE_COMMIT` at build time, else `git rev-parse HEAD`,
/// else `unknown`).
pub const COMMIT: &str = env!("KEYSTONE_COMMIT");

/// Cookie of an in-progress sign-in (binds the GitHub callback and the consent form to the
/// browser that started it).
pub const FLOW_COOKIE: &str = "__Host-keystone-flow";
/// Cookie of a dashboard session.
pub const SESSION_COOKIE: &str = "__Host-keystone-session";

/// Unix seconds, injectable for tests.
#[derive(Clone)]
pub struct AuthClock(Arc<dyn Fn() -> i64 + Send + Sync>);

impl AuthClock {
    pub fn system() -> Self {
        Self(Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64)
        }))
    }

    pub fn new(f: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    pub fn now(&self) -> i64 {
        (self.0)()
    }
}

impl Default for AuthClock {
    fn default() -> Self {
        Self::system()
    }
}

impl fmt::Debug for AuthClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthClock")
    }
}

/// Lifetimes, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lifetimes {
    /// An authorization code (single-use).
    pub code: i64,
    /// An access token.
    pub access: i64,
    /// A refresh token (each rotation starts a new one).
    pub refresh: i64,
    /// A token family, from consent: no refresh outlives it (sign in again after it).
    pub grant: i64,
    /// A dashboard session.
    pub session: i64,
    /// A sign-in that has not come back from GitHub yet.
    pub flow_pending: i64,
    /// A sign-in back from GitHub, waiting on the consent page.
    pub flow: i64,
    /// How long the immediately previous refresh token still rotates (a lost response, or two
    /// refreshes at once from one client) instead of counting as reuse.
    pub refresh_grace: i64,
}

impl Default for Lifetimes {
    fn default() -> Self {
        Self {
            code: 60,
            access: 3600,
            refresh: 30 * 86_400,
            grant: 90 * 86_400,
            session: 7 * 86_400,
            flow_pending: 300,
            flow: 600,
            refresh_grace: 10,
        }
    }
}

/// Abuse limits on what anyone can reach without signing in (`docs/mcp.md`, "Limits").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// New sign-ins (`/oauth/authorize`, `/auth/login`) per client address.
    pub flows: Rate,
    /// Client registrations per client address.
    pub register: Rate,
    /// Other sign-in calls (callback, consent, token, revoke) per client address.
    pub calls: Rate,
    /// Sign-ins in progress per client address; a new one evicts that address's oldest.
    pub flows_per_client: usize,
    /// Sign-ins in progress in all; a new one evicts the oldest.
    pub max_flows: usize,
    /// Registered clients that hold no grant yet; a new registration evicts the oldest.
    pub max_unused_clients: usize,
    /// A registered client with no grant is removed this long after registering (seconds).
    pub unused_client_s: i64,
    /// Open dashboard event streams per account.
    pub streams_per_account: usize,
    /// How long a request's headers, and an auth or MCP request's body, may take to arrive.
    pub read_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            flows: Rate::new(10, Duration::from_secs(6)),
            // claude.ai registers from a few shared server addresses: 10 a minute after a burst
            // of 20. The unused-client cap, not this rate, bounds what registration can store.
            register: Rate::new(20, Duration::from_secs(6)),
            calls: Rate::new(60, Duration::from_secs(1)),
            flows_per_client: 5,
            max_flows: 10_000,
            max_unused_clients: 500,
            unused_client_s: 3600,
            streams_per_account: 4,
            read_timeout: Duration::from_secs(20),
        }
    }
}

/// Who may sign in. Empty: anyone with a GitHub account (open sign-up).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowlist {
    /// GitHub numeric user ids (stable).
    pub ids: Vec<u64>,
    /// GitHub logins, compared without case. A login can be renamed and then claimed by someone
    /// else, so ids are the safer entry.
    pub logins: Vec<String>,
}

impl Allowlist {
    /// Parses entries (a number is an id, anything else a login), from flags, a comma-separated
    /// environment variable or a file (one per line, `#` starts a comment).
    pub fn add_entries(&mut self, text: &str) -> Result<(), String> {
        for entry in text
            .lines()
            .map(|l| l.split('#').next().unwrap_or(""))
            .flat_map(|l| l.split(','))
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            self.add(entry)?;
        }
        Ok(())
    }

    pub fn add(&mut self, entry: &str) -> Result<(), String> {
        let entry = entry.trim().trim_start_matches('@');
        if let Ok(id) = entry.parse::<u64>() {
            if id == 0 {
                return Err("a GitHub user id is never 0".into());
            }
            self.ids.push(id);
            return Ok(());
        }
        // GitHub logins: 1 to 39 of letters, digits and single hyphens, not at either end.
        let ok = !entry.is_empty()
            && entry.len() <= 39
            && !entry.starts_with('-')
            && !entry.ends_with('-')
            && !entry.contains("--")
            && entry
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !ok {
            return Err(format!("`{entry}` is neither a GitHub user id nor a login"));
        }
        self.logins.push(entry.to_ascii_lowercase());
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.logins.is_empty()
    }

    /// Whether this account may sign in (always, when the list is empty).
    pub fn allows(&self, id: u64, login: Option<&str>) -> bool {
        self.is_empty()
            || self.ids.contains(&id)
            || login.is_some_and(|l| self.logins.iter().any(|a| a.eq_ignore_ascii_case(l)))
    }
}

/// `keystone serve --http --public-host HOST`: the hosted mode.
#[derive(Debug, Clone)]
pub struct PublicConfig {
    /// The public host name (`keystone.nryn.dev`): the only `Host` accepted (any port), apart
    /// from loopback names on `/healthz`.
    pub host: String,
    /// The external base URL. Default `https://{host}` (TLS is terminated by the proxy in
    /// front). Tests set an `http://` URL; its host must be `host`.
    pub base_url: Option<String>,
    /// The upstream GitHub OAuth app. Public mode refuses to start without it.
    pub github: Option<GithubConfig>,
    /// The auth store. Default `{data}/.auth/auth.rl` (a hidden directory, so it is never
    /// listed as a student).
    pub auth_store: Option<PathBuf>,
    /// URL prefixes (an origin and a path ending in `/`, e.g. `https://claude.ai/oauth/`) under
    /// which Client ID Metadata Documents are fetched (none: CIMD off, DCR only).
    pub cimd_origins: Vec<String>,
    /// Who may sign in (empty: anyone with a GitHub account).
    pub allow: Allowlist,
    /// The header a trusted proxy puts the client's address in (`CF-Connecting-IP`); `None`:
    /// the TCP peer ([`limits`]).
    pub client_ip_header: Option<String>,
    pub limits: Limits,
    pub lifetimes: Lifetimes,
    pub clock: AuthClock,
    /// How often expired codes, tokens, sessions and unused clients are removed.
    pub cleanup_every: Duration,
    /// How often an open dashboard event stream checks that its session is still live (a
    /// sign-out ends it at once).
    pub session_recheck: Duration,
}

impl PublicConfig {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            base_url: None,
            github: None,
            auth_store: None,
            cimd_origins: Vec::new(),
            allow: Allowlist::default(),
            client_ip_header: None,
            limits: Limits::default(),
            lifetimes: Lifetimes::default(),
            clock: AuthClock::system(),
            cleanup_every: Duration::from_secs(600),
            session_recheck: Duration::from_secs(30),
        }
    }
}

/// Checks a public host name: a lowercase DNS name (letters, digits, `-`, dots), no port.
pub fn check_public_host(host: &str) -> Result<String, String> {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if h.is_empty() || h.len() > 253 || !h.split('.').all(label_ok) {
        return Err(format!(
            "--public-host `{host}` must be a DNS name such as keystone.nryn.dev (no scheme, port \
             or path)"
        ));
    }
    if is_loopback_host(&h) {
        return Err(format!(
            "--public-host `{host}` is a loopback name: public mode is for a public host"
        ));
    }
    Ok(h)
}

/// The checked public-mode settings.
#[derive(Debug, Clone)]
pub struct Settings {
    pub host: String,
    /// The external origin, no trailing slash (`https://keystone.nryn.dev`). Also the issuer.
    pub base: String,
    base_url: Url,
    /// The MCP endpoint's canonical URL (`https://keystone.nryn.dev/mcp`): the audience of every
    /// token.
    pub resource: String,
    pub lifetimes: Lifetimes,
}

impl Settings {
    fn new(cfg: &PublicConfig) -> Result<Self, String> {
        let host = check_public_host(&cfg.host)?;
        let base = cfg
            .base_url
            .clone()
            .unwrap_or_else(|| format!("https://{host}"));
        let base_url =
            Url::parse(&base).map_err(|e| format!("bad public base URL `{base}`: {e}"))?;
        if !matches!(base_url.scheme(), "https" | "http")
            || base_url.host_str() != Some(host.as_str())
            || base_url.path() != "/"
            || Url::query(&base_url).is_some()
            || base_url.fragment().is_some()
        {
            return Err(format!(
                "the public base URL `{base}` must be an origin on the public host {host}"
            ));
        }
        let base = base_url.as_str().trim_end_matches('/').to_string();
        Ok(Self {
            resource: format!("{base}{MCP_PATH}"),
            host,
            base,
            base_url,
            lifetimes: cfg.lifetimes,
        })
    }

    /// The URL of the Protected Resource Metadata for the MCP endpoint (in every 401).
    pub fn resource_metadata(&self) -> String {
        format!(
            "{}/.well-known/oauth-protected-resource{MCP_PATH}",
            self.base
        )
    }

    /// Whether `resource` names this server: the MCP endpoint's URL or the origin (with or
    /// without a trailing slash; scheme and host compared without case, RFC 8707).
    pub fn is_own_resource(&self, resource: &str) -> bool {
        let Ok(u) = Url::parse(resource) else {
            return false;
        };
        u.origin() == self.base_url.origin()
            && Url::query(&u).is_none()
            && u.fragment().is_none()
            && u.username().is_empty()
            && matches!(u.path(), "/" | "" | MCP_PATH)
    }

    /// A browser `Origin` that is this server's own (or none at all).
    pub fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        let origins: Vec<_> = headers.get_all(header::ORIGIN).iter().collect();
        match origins.as_slice() {
            [] => true,
            [o] => o
                .to_str()
                .ok()
                .and_then(|o| Url::parse(o).ok())
                .is_some_and(|u| u.origin() == self.base_url.origin() && u.path() == "/"),
            _ => false,
        }
    }

    /// The request names the public host (exactly one `Host`, any port).
    pub fn host_allowed<B>(&self, req: &axum::http::Request<B>) -> bool {
        request_host(req).is_some_and(|h| hostname(&h).is_some_and(|n| n == self.host))
    }
}

/// The single `Host` of a request (or the target's authority when there is none).
fn request_host<B>(req: &axum::http::Request<B>) -> Option<String> {
    let hosts: Vec<_> = req.headers().get_all(header::HOST).iter().collect();
    match hosts.as_slice() {
        [h] => h.to_str().ok().map(str::to_string),
        [] => req.uri().authority().map(|a| a.as_str().to_string()),
        _ => None,
    }
}

/// The lowercase host name of a `Host` value (port dropped); `None` if it does not parse, has
/// user info, or has a port that is not a number.
fn hostname(host: &str) -> Option<String> {
    let a: axum::http::uri::Authority = host.parse().ok()?;
    if a.as_str().contains('@') {
        return None;
    }
    if a.as_str().len() > a.host().len() && a.port_u16().is_none() {
        return None;
    }
    Some(a.host().trim_end_matches('.').to_ascii_lowercase())
}

// Secrets ---------------------------------------------------------------------------------------

/// A fresh secret: `prefix` and 256 random bits, base64url.
pub(crate) fn random_token(prefix: &str) -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("the operating system's random source failed");
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(b))
}

/// SHA-256 of a secret, hex: what the auth store keeps.
pub(crate) fn hash(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Constant-time equality (the length is not secret).
pub(crate) fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

/// The PKCE S256 challenge of a verifier (RFC 7636): base64url(SHA-256(verifier)).
pub fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

// Sign-ins in progress ------------------------------------------------------------------------

/// What a sign-in is for.
#[derive(Debug, Clone)]
enum FlowKind {
    /// An MCP client's authorization request, waiting for GitHub and then consent.
    Mcp(oauth::AuthzRequest),
    /// The dashboard: start a session, then go to `next`.
    Dashboard { next: String },
}

#[derive(Debug, Clone)]
struct Flow {
    kind: FlowKind,
    /// The `state` sent to GitHub.
    upstream_state: String,
    /// The PKCE verifier for GitHub.
    verifier: String,
    expires_s: i64,
    /// Set once GitHub has said who it is.
    user: Option<GithubUser>,
    /// GitHub's code is being exchanged right now (a second callback must not exchange again).
    exchanging: bool,
    /// The consent form's CSRF token.
    csrf: String,
    /// Who started it (the per-client cap).
    client: ClientKey,
    /// Insertion order (eviction takes the oldest).
    seq: u64,
}

/// What a GitHub callback finds.
enum Callback {
    /// Go ahead and exchange GitHub's code (the flow is now marked as exchanging).
    Exchange(Flow),
    /// Already back from GitHub (a reload of the callback): show the consent page again.
    Done(Flow),
    /// Another callback for this flow is exchanging the code right now.
    Busy,
    /// No such live flow.
    Gone,
}

#[derive(Default)]
struct FlowTable {
    map: HashMap<String, Flow>,
    seq: u64,
}

/// Sign-ins in progress, keyed by the hash of their cookie value. In memory: a restart only
/// makes a sign-in under way start again. Bounded per client address and in all, by evicting
/// the oldest, so a flood can push out its own flows but never refuses anyone a new one.
#[derive(Default)]
struct Flows(Mutex<FlowTable>);

impl Flows {
    fn lock(&self) -> std::sync::MutexGuard<'_, FlowTable> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores a flow; returns its cookie value.
    fn insert(&self, mut flow: Flow, now_s: i64, limits: &Limits) -> String {
        let mut t = self.lock();
        t.seq += 1;
        flow.seq = t.seq;
        let mut mine: Vec<(u64, String)> = t
            .map
            .iter()
            .filter(|(_, f)| f.client == flow.client)
            .map(|(k, f)| (f.seq, k.clone()))
            .collect();
        if mine.len() >= limits.flows_per_client.max(1) {
            mine.sort();
            let extra = mine.len() + 1 - limits.flows_per_client.max(1);
            for (_, k) in mine.into_iter().take(extra) {
                t.map.remove(&k);
            }
        }
        if t.map.len() >= limits.max_flows.max(1) {
            t.map.retain(|_, f| f.expires_s > now_s);
            while t.map.len() >= limits.max_flows.max(1) {
                let oldest = t
                    .map
                    .iter()
                    .min_by_key(|(_, f)| f.seq)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => t.map.remove(&k),
                    None => break,
                };
            }
        }
        let id = random_token("ksf_");
        t.map.insert(hash(&id), flow);
        id
    }

    fn get(&self, id: &str, now_s: i64) -> Option<Flow> {
        self.lock()
            .map
            .get(&hash(id))
            .filter(|f| f.expires_s > now_s)
            .cloned()
    }

    /// Claims a flow for its GitHub callback.
    fn begin_callback(&self, id: &str, now_s: i64) -> Callback {
        let mut t = self.lock();
        let Some(f) = t.map.get_mut(&hash(id)).filter(|f| f.expires_s > now_s) else {
            return Callback::Gone;
        };
        if f.user.is_some() {
            return Callback::Done(f.clone());
        }
        if f.exchanging {
            return Callback::Busy;
        }
        f.exchanging = true;
        Callback::Exchange(f.clone())
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Flow)) {
        if let Some(flow) = self.lock().map.get_mut(&hash(id)) {
            f(flow);
        }
    }

    fn remove(&self, id: &str) -> Option<Flow> {
        self.lock().map.remove(&hash(id))
    }

    fn purge(&self, now_s: i64) {
        self.lock().map.retain(|_, f| f.expires_s > now_s);
    }

    fn len(&self) -> usize {
        self.lock().map.len()
    }
}

// The authorization server ----------------------------------------------------------------------

/// Public mode's sign-in state, shared by the routes. Start it with [`Auth::start`].
pub struct Auth {
    settings: Settings,
    store: Arc<AuthStore>,
    github: github::Github,
    cimd: cimd::Cimd,
    flows: Flows,
    clock: AuthClock,
    /// The server default zone (for the consent page's zone field).
    default_tz: String,
    allow: Allowlist,
    limits: Limits,
    client_ip: ClientIp,
    flow_limit: Limiter,
    register_limit: Limiter,
    call_limit: Limiter,
    /// Hashes of dashboard sessions just signed out (open event streams end on them).
    logouts: tokio::sync::broadcast::Sender<String>,
    session_recheck: Duration,
    stop: CancellationToken,
    cleaner: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Auth {
    /// Checks the configuration, opens the auth store and starts the cleanup task. Refuses a
    /// configuration without the upstream sign-in: public mode never runs unauthenticated.
    pub fn start(cfg: &PublicConfig, data: &Path, default_tz: &str) -> Result<Arc<Self>, String> {
        let Some(gh) = &cfg.github else {
            return Err(format!(
                "public mode needs sign-in configured: set {} and {} (or {}) to a GitHub OAuth \
                 app's client id and secret; refusing to serve without authentication",
                github::ENV_CLIENT_ID,
                github::ENV_CLIENT_SECRET,
                github::ENV_CLIENT_SECRET_FILE
            ));
        };
        let settings = Settings::new(cfg)?;
        let origins = cfg
            .cimd_origins
            .iter()
            .map(|o| cimd::parse_prefix(o))
            .collect::<Result<Vec<_>, _>>()?;
        let client_ip = ClientIp::new(cfg.client_ip_header.as_deref())?;
        if cfg.allow.is_empty() {
            tracing::warn!(
                "public mode with open sign-up: any GitHub account can sign in and create a \
                 study record (set --allow-github-id or --allow-github-login to restrict it)"
            );
        }
        let github = github::Github::new(gh, &format!("{}/oauth/github/callback", settings.base))?;
        let path = cfg
            .auth_store
            .clone()
            .unwrap_or_else(|| data.join(".auth").join("auth.rl"));
        let store = AuthStore::open(&path, cfg.clock.now())
            .map_err(|e| format!("cannot open the auth store {}: {e}", path.display()))?;
        let auth = Arc::new(Self {
            settings,
            store: Arc::new(store),
            github,
            cimd: cimd::Cimd::new(origins)?,
            flows: Flows::default(),
            clock: cfg.clock.clone(),
            default_tz: default_tz.to_string(),
            allow: cfg.allow.clone(),
            limits: cfg.limits,
            client_ip,
            flow_limit: Limiter::new(cfg.limits.flows),
            register_limit: Limiter::new(cfg.limits.register),
            call_limit: Limiter::new(cfg.limits.calls),
            logouts: tokio::sync::broadcast::channel(1024).0,
            session_recheck: cfg.session_recheck,
            stop: CancellationToken::new(),
            cleaner: Mutex::new(None),
        });
        let task = tokio::spawn(cleanup_loop(auth.clone(), cfg.cleanup_every));
        *auth.cleaner.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        Ok(auth)
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn store(&self) -> &Arc<AuthStore> {
        &self.store
    }

    fn now(&self) -> i64 {
        self.clock.now()
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Sign-ins in progress (for tests and the log).
    pub fn flows_in_progress(&self) -> usize {
        self.flows.len()
    }

    /// Whether a GitHub account may sign in (the allowlist; everyone when it is empty).
    pub fn allows(&self, user: &GithubUser) -> bool {
        self.allow.allows(user.id, Some(&user.login))
    }

    /// Whether an account (`gh-<id>`) that signed in earlier is still allowed: an allowlist
    /// changed by a restart applies to tokens and sessions issued before it.
    fn account_allowed(&self, account: &str, login: Option<&str>) -> bool {
        if self.allow.is_empty() {
            return true;
        }
        account
            .strip_prefix("gh-")
            .and_then(|id| id.parse::<u64>().ok())
            .is_some_and(|id| self.allow.allows(id, login))
    }

    /// Runs one cleanup now (the task runs it every `cleanup_every`).
    pub async fn cleanup(&self) -> Result<store::Cleaned, String> {
        let now = self.now();
        self.flows.purge(now);
        let store = self.store.clone();
        let keep = self.limits.unused_client_s;
        tokio::task::spawn_blocking(move || store.cleanup(now, keep))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }

    /// Stops the cleanup task and checkpoints the auth store.
    pub async fn shutdown(&self) {
        self.stop.cancel();
        let task = self
            .cleaner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
        }
        let store = self.store.clone();
        match tokio::task::spawn_blocking(move || store.checkpoint()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "auth store checkpoint failed"),
            Err(e) => tracing::warn!(error = %e, "auth store checkpoint task failed"),
        }
    }

    /// The routes of public mode other than `/mcp` and the dashboard: `/healthz`, the metadata
    /// documents, `/oauth/*` and `/auth/*`, behind the public `Host` check (loopback names are
    /// accepted on `/healthz` only, for the container's health check).
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/healthz", get(healthz))
            .route(
                "/.well-known/oauth-protected-resource",
                get(oauth::resource_metadata_root),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(oauth::resource_metadata),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(oauth::server_metadata),
            )
            .route("/oauth/register", post(oauth::register))
            .route("/oauth/authorize", get(oauth::authorize))
            .route("/oauth/github/callback", get(oauth::github_callback))
            .route("/oauth/consent", post(oauth::consent))
            .route("/oauth/token", post(oauth::token))
            .route("/oauth/revoke", post(oauth::revoke))
            .route("/auth/login", get(session::login))
            .route(
                "/auth/logout",
                get(session::logout_page).post(session::logout),
            )
            .route("/auth/me", get(session::me))
            .route_layer(middleware::from_fn_with_state(self.clone(), guard))
            .with_state(self.clone())
    }

    /// The bearer check for `/mcp` (OAuth 2.1 section 5.2, RFC 6750): exactly one
    /// `Authorization: Bearer` header with a live access token whose audience is this server's
    /// MCP endpoint and whose scope includes `keystone`. Refusals carry the `WWW-Authenticate`
    /// challenge with `resource_metadata` (RFC 9728): 401 without a token or with an invalid,
    /// expired, revoked or foreign one; 400 for a malformed header; 403 for a missing scope.
    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<TokenInfo, Response> {
        let values: Vec<_> = headers.get_all(header::AUTHORIZATION).iter().collect();
        let token = match values.as_slice() {
            [] => return Err(self.challenge(StatusCode::UNAUTHORIZED, None, "no access token")),
            [v] => {
                let v = v.to_str().unwrap_or("");
                match v.split_once(' ') {
                    Some((scheme, t)) if scheme.eq_ignore_ascii_case("bearer") => {
                        let t = t.trim();
                        if t.is_empty() || t.len() > 512 || !t.bytes().all(is_token68) {
                            return Err(self.challenge(
                                StatusCode::BAD_REQUEST,
                                Some("invalid_request"),
                                "malformed bearer token",
                            ));
                        }
                        t.to_string()
                    }
                    _ => {
                        return Err(self.challenge(
                            StatusCode::UNAUTHORIZED,
                            None,
                            "only Bearer access tokens are accepted",
                        ));
                    }
                }
            }
            _ => {
                return Err(self.challenge(
                    StatusCode::BAD_REQUEST,
                    Some("invalid_request"),
                    "more than one Authorization header",
                ));
            }
        };
        let store = self.store.clone();
        let now = self.now();
        let found = tokio::task::spawn_blocking(move || store.access(&token, now))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "token check task failed");
                internal()
            })?
            .map_err(|e| {
                tracing::error!(error = %e, "token check failed");
                internal()
            })?;
        let Some(info) = found else {
            return Err(self.challenge(
                StatusCode::UNAUTHORIZED,
                Some("invalid_token"),
                "the access token is invalid, expired or revoked",
            ));
        };
        if info.resource != self.settings.resource {
            return Err(self.challenge(
                StatusCode::UNAUTHORIZED,
                Some("invalid_token"),
                "the access token was not issued for this resource",
            ));
        }
        if !self.account_allowed(&info.account, info.login.as_deref()) {
            return Err(self.challenge(
                StatusCode::UNAUTHORIZED,
                Some("invalid_token"),
                "this account may no longer sign in to this server",
            ));
        }
        if !info.scope.split(' ').any(|s| s == SCOPE) {
            return Err(self.challenge(
                StatusCode::FORBIDDEN,
                Some("insufficient_scope"),
                "the access token lacks the keystone scope",
            ));
        }
        Ok(info)
    }

    /// A refusal with the `WWW-Authenticate: Bearer` challenge.
    fn challenge(&self, status: StatusCode, error: Option<&str>, why: &str) -> Response {
        let mut value = format!(
            "Bearer resource_metadata=\"{}\", scope=\"{SCOPE}\"",
            self.settings.resource_metadata()
        );
        if let Some(e) = error {
            value.push_str(&format!(", error=\"{e}\", error_description=\"{why}\""));
        }
        let code = match status {
            StatusCode::FORBIDDEN => "insufficient_scope",
            StatusCode::BAD_REQUEST => "invalid_request",
            _ => "unauthorized",
        };
        let mut res = (status, axum::Json(json!({ "code": code, "error": why }))).into_response();
        if let Ok(v) = HeaderValue::from_str(&value) {
            res.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        res
    }

    /// `/healthz` may be asked for on a loopback name (the container's health check).
    fn host_ok(&self, req: &Request) -> bool {
        if self.settings.host_allowed(req) {
            return true;
        }
        req.uri().path() == "/healthz" && request_host(req).is_some_and(|h| is_loopback_host(&h))
    }
}

fn is_token68(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
}

fn internal() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(json!({ "code": "internal", "error": "internal error" })),
    )
        .into_response()
}

async fn cleanup_loop(auth: Arc<Auth>, every: Duration) {
    loop {
        match auth.cleanup().await {
            Ok(c) if c != store::Cleaned::default() => tracing::info!(?c, "auth store cleaned"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "auth store cleanup failed"),
        }
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = auth.stop.cancelled() => return,
        }
    }
}

/// Largest body of an auth request (registration, token, revocation and the forms).
const MAX_AUTH_BODY: usize = 16 * 1024;

/// `Host` check, the client's address and its rate limits, a bounded and timed body read, then
/// security headers, for the auth routes.
async fn guard(State(auth): State<Arc<Auth>>, req: Request, next: Next) -> Response {
    let mut res = if auth.host_ok(&req) {
        limited(&auth, req, next).await
    } else {
        (
            StatusCode::FORBIDDEN,
            axum::Json(json!({ "code": "forbidden_host", "error": "host not allowed" })),
        )
            .into_response()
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
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
        );
    }
    res
}

async fn limited(auth: &Auth, mut req: Request, next: Next) -> Response {
    let key = auth.client_ip.key(
        req.headers(),
        req.extensions().get::<ConnectInfo<SocketAddr>>(),
    );
    req.extensions_mut().insert(key);
    let path = req.uri().path();
    let method = req.method().clone();
    let starts_flow = matches!(path, "/oauth/authorize" | "/auth/login");
    if starts_flow && method != Method::GET {
        // HEAD (which axum routes to GET handlers) and the rest start nothing.
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, HeaderValue::from_static("GET"))],
        )
            .into_response();
    }
    let limiter = match path {
        _ if starts_flow => Some((&auth.flow_limit, false)),
        "/oauth/register" => Some((&auth.register_limit, true)),
        "/oauth/token" | "/oauth/revoke" => Some((&auth.call_limit, true)),
        "/oauth/github/callback" | "/oauth/consent" => Some((&auth.call_limit, false)),
        _ => None,
    };
    if let Some((limiter, oauth)) = limiter
        && let Err(wait) = limiter.check(key)
    {
        tracing::debug!(client = %key.ip(), path, "rate limited");
        return limits::too_many(wait, oauth);
    }
    if method == Method::POST {
        let (parts, body) = req.into_parts();
        let read = tokio::time::timeout(
            auth.limits.read_timeout,
            axum::body::to_bytes(body, MAX_AUTH_BODY),
        )
        .await;
        let bytes = match read {
            Ok(Ok(b)) => b,
            Ok(Err(_)) => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    axum::Json(json!({ "error": "invalid_request",
                                       "error_description": "the body is over 16 KiB" })),
                )
                    .into_response();
            }
            Err(_) => {
                return (
                    StatusCode::REQUEST_TIMEOUT,
                    axum::Json(json!({ "error": "invalid_request",
                                       "error_description": "the body took too long" })),
                )
                    .into_response();
            }
        };
        req = Request::from_parts(parts, axum::body::Body::from(bytes));
    }
    next.run(req).await
}

/// `GET /healthz`: `{"status": "ok", "version", "commit"}`.
async fn healthz() -> Response {
    axum::Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "commit": COMMIT,
    }))
    .into_response()
}

// Cookies -----------------------------------------------------------------------------------------

/// A cookie's value from the `Cookie` headers (the first one of that name).
pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == name).then(|| v.trim().to_string())
        })
}

/// `Set-Cookie` for a host-only, `HttpOnly`, `Secure`, `SameSite=Lax` cookie on `/`
/// (`max_age` 0 clears it).
pub(crate) fn set_cookie(name: &str, value: &str, max_age: i64) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; Max-Age={max_age}; HttpOnly; Secure; SameSite=Lax"
    ))
    .expect("cookie values are base64url")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(base: Option<&str>) -> Settings {
        let mut c = PublicConfig::new("keystone.example");
        c.base_url = base.map(str::to_string);
        Settings::new(&c).unwrap()
    }

    #[test]
    fn hosts_and_bases() {
        assert_eq!(
            check_public_host("Keystone.NRYN.dev").unwrap(),
            "keystone.nryn.dev"
        );
        for bad in [
            "",
            "https://x.dev",
            "x.dev:443",
            "x.dev/a",
            "localhost",
            "127.0.0.1",
            "-a.dev",
            "a b",
        ] {
            assert!(check_public_host(bad).is_err(), "{bad}");
        }
        let s = settings(None);
        assert_eq!(s.base, "https://keystone.example");
        assert_eq!(s.resource, "https://keystone.example/mcp");
        assert_eq!(
            s.resource_metadata(),
            "https://keystone.example/.well-known/oauth-protected-resource/mcp"
        );
        let mut c = PublicConfig::new("keystone.example");
        c.base_url = Some("https://other.example".into());
        assert!(Settings::new(&c).is_err());
        c.base_url = Some("https://keystone.example/x".into());
        assert!(Settings::new(&c).is_err());
        assert_eq!(
            settings(Some("http://keystone.example:8080/")).base,
            "http://keystone.example:8080"
        );
    }

    #[test]
    fn resources_and_origins() {
        let s = settings(None);
        for ok in [
            "https://keystone.example/mcp",
            "https://keystone.example",
            "https://keystone.example/",
            "HTTPS://KEYSTONE.example/mcp",
            "https://keystone.example:443/mcp",
        ] {
            assert!(s.is_own_resource(ok), "{ok}");
        }
        for bad in [
            "https://other.example/mcp",
            "http://keystone.example/mcp",
            "https://keystone.example/mcp?x=1",
            "https://keystone.example/mcp#f",
            "https://keystone.example/other",
            "https://keystone.example:8443/mcp",
            "keystone.example/mcp",
        ] {
            assert!(!s.is_own_resource(bad), "{bad}");
        }
        let h = |o: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
            m
        };
        assert!(s.origin_allowed(&HeaderMap::new()));
        assert!(s.origin_allowed(&h("https://keystone.example")));
        assert!(s.origin_allowed(&h("https://keystone.example:443")));
        for bad in [
            "http://keystone.example",
            "https://evil.example",
            "null",
            "https://keystone.example.evil.example",
        ] {
            assert!(!s.origin_allowed(&h(bad)), "{bad}");
        }
    }

    #[test]
    fn host_header_names_the_public_host_with_any_port() {
        let s = settings(None);
        let req = |host: &str| {
            axum::http::Request::builder()
                .uri("/mcp")
                .header(header::HOST, host)
                .body(())
                .unwrap()
        };
        assert!(s.host_allowed(&req("keystone.example")));
        assert!(s.host_allowed(&req("KEYSTONE.example:443")));
        assert!(!s.host_allowed(&req("keystone.example.evil.example")));
        assert!(!s.host_allowed(&req("127.0.0.1:7878")));
        assert!(!s.host_allowed(&req("user@keystone.example")));
        assert!(!s.host_allowed(&req("keystone.example:http")));
        assert!(!s.host_allowed(&req("keystone.example:")));
        assert!(!s.host_allowed(&req("keystone.example:99999")));
        assert_eq!(
            hostname("keystone.example:8443").as_deref(),
            Some("keystone.example")
        );
    }

    #[test]
    fn allowlists() {
        let mut a = Allowlist::default();
        assert!(a.is_empty());
        a.add_entries("12345, @Alice\n# a comment line\nbob-smith  # trailing\n\n")
            .unwrap();
        assert_eq!(a.ids, [12345]);
        assert_eq!(a.logins, ["alice", "bob-smith"]);
        assert!(a.allows(12345, None));
        assert!(a.allows(1, Some("ALICE")));
        assert!(!a.allows(2, Some("carol")));
        for bad in ["0", "-x", "x-", "a--b", "a b", "a_b", &"x".repeat(40), "é"] {
            assert!(Allowlist::default().add(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn secrets() {
        let a = random_token("ksa_");
        assert!(a.starts_with("ksa_") && a.len() == 4 + 43, "{a}");
        assert_ne!(a, random_token("ksa_"));
        assert_eq!(hash("x").len(), 64);
        assert!(ct_eq("abc", "abc") && !ct_eq("abc", "abd") && !ct_eq("abc", "ab"));
        // RFC 7636 appendix B.
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn cookies() {
        let mut m = HeaderMap::new();
        m.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; __Host-keystone-session=xyz"),
        );
        assert_eq!(cookie(&m, SESSION_COOKIE).as_deref(), Some("xyz"));
        assert_eq!(cookie(&m, FLOW_COOKIE), None);
    }
}
