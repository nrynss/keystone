//! Public mode's sign-in: Keystone as an OAuth 2.1 authorization server and protected resource
//! for MCP over HTTP (the MCP authorization spec, revision 2026-07-28), with GitHub or an
//! emailed one-time code as the upstream identity, and the same sign-in for the dashboard.
//!
//! * [`oauth`]: the authorization server: metadata (RFC 9728, RFC 8414), Dynamic Client
//!   Registration (RFC 7591), Client ID Metadata Documents ([`cimd`]), the authorization code
//!   flow with PKCE S256 and a consent page, the token endpoint (refresh tokens rotate, reuse
//!   revokes the family), revocation (RFC 7009). Tokens are audience-bound (RFC 8707).
//! * [`github`]: the upstream sign-in. The account is the GitHub numeric user id, and its store
//!   id is `gh-<id>`.
//! * [`email`]: the other upstream sign-in, a 6-digit code sent through Resend. The account is
//!   the normalised address, and its store id is `em-<hash>`. Never linked to a GitHub account.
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
pub mod email;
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

pub use email::{EmailConfig, EmailUser};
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
    /// An emailed sign-in code.
    pub email_code: i64,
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
            email_code: 600,
        }
    }
}

/// Abuse limits (`docs/mcp.md`, "Abuse limits"). The operator can change any of them without a
/// rebuild: `--limit NAME=VALUE` or `KEYSTONE_LIMITS` ([`Limits::set`]).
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
    /// Completed GitHub sign-ins per account (MCP and dashboard), checked once GitHub has said
    /// who it is.
    pub account_signins: Rate,
    /// Live token families (MCP sign-ins) per account; a new one revokes the oldest. claude.ai
    /// registers a new client for every new connection, so each connection is a grant.
    pub grants_per_account: usize,
    /// Live MCP sessions per account; a new one closes the account's oldest.
    pub mcp_sessions_per_account: usize,
    /// New MCP sessions (`initialize`) per account.
    pub mcp_inits: Rate,
    /// Authenticated MCP HTTP requests per account.
    pub account_requests: Rate,
    pub mcp_initialize_timeout: Duration,
    pub max_stores: usize,
    pub store_bytes: usize,
    pub store_concepts: usize,
    pub store_questions: usize,
    pub store_answers: usize,
    /// Dashboard sessions per account; a new one ends the oldest.
    pub sessions_per_account: usize,
    /// How long a connection may wait before its first byte, a request's headers may take,
    /// and an auth or MCP request's body may take to arrive.
    pub read_timeout: Duration,
    /// Open connections in all; past it, new ones wait in the listen backlog.
    pub max_connections: usize,
    /// Sign-in codes emailed to one address, compared lower-cased (a send past it is silently
    /// skipped, so the page does not tell which addresses are in use).
    pub email_sends_per_address: Rate,
    /// Sign-in codes asked for in one sign-in flow (then the student starts again).
    pub email_sends_per_flow: usize,
    /// Sign-in codes requested per client address (429).
    pub email_sends_per_ip: Rate,
    /// Sign-in codes emailed per UTC day, server-wide (protects the sending domain's
    /// reputation and the Resend plan's quota).
    pub email_sends_per_day: usize,
    /// Code entries per client address.
    pub email_checks: Rate,
    /// Code entries per sign-in flow.
    pub email_checks_per_flow: Rate,
    /// Wrong guesses one code survives; the last one burns it.
    pub email_code_attempts: usize,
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
            account_signins: Rate::new(10, Duration::from_secs(120)),
            grants_per_account: 20,
            mcp_sessions_per_account: 8,
            // 20 at once, then 20 a minute.
            mcp_inits: Rate::new(20, Duration::from_secs(3)),
            account_requests: Rate::new(120, Duration::from_millis(500)),
            mcp_initialize_timeout: Duration::from_secs(15),
            max_stores: 10000,
            store_bytes: 64 * 1024 * 1024,
            store_concepts: 10000,
            store_questions: 50000,
            store_answers: 100000,
            sessions_per_account: 10,
            read_timeout: Duration::from_secs(20),
            max_connections: 4096,
            // 5 at once, then one every 12 minutes (5 an hour).
            email_sends_per_address: Rate::new(5, Duration::from_secs(720)),
            email_sends_per_flow: 3,
            // 10 at once, then one every 6 minutes (10 an hour).
            email_sends_per_ip: Rate::new(10, Duration::from_secs(360)),
            // Resend's free plan sends 100 a day.
            email_sends_per_day: 100,
            email_checks: Rate::new(30, Duration::from_secs(2)),
            email_checks_per_flow: Rate::new(10, Duration::from_secs(30)),
            email_code_attempts: 5,
        }
    }
}

/// The settable limits, for `--limit` and its error message.
pub const LIMIT_NAMES: &str = "flows, register, calls, account_signins, mcp_inits, account_requests, \
     email_sends_per_address, email_sends_per_ip, email_checks, email_checks_per_flow \
     (BURST/PERIOD, such as 10/6s), flows_per_client, max_flows, max_unused_clients, \
     unused_client_s, streams_per_account, grants_per_account, mcp_sessions_per_account, \
     sessions_per_account, max_stores, store_bytes, store_concepts, store_questions, \
     store_answers, max_connections, email_sends_per_day, email_sends_per_flow, \
     email_code_attempts (counts), \
     read_timeout, mcp_initialize_timeout (durations, such as 20s)";

/// The largest `max_connections` (a semaphore's permits; tokio's own maximum is far above).
pub const MAX_CONNECTIONS: usize = 65_536;
/// The longest duration a limit may name (a rate's period, `read_timeout`), so no deadline can
/// overflow.
pub const MAX_LIMIT_DURATION: Duration = Duration::from_secs(3600);
/// The longest `unused_client_s` (30 days).
pub const MAX_UNUSED_CLIENT_S: i64 = 30 * 86_400;

impl Limits {
    /// Sets one limit from `NAME=VALUE`: a rate is `BURST/PERIOD` (`10/6s`: ten at once, then
    /// one every 6 s), a count a whole number, a duration a number with `ms`, `s` or `m`.
    pub fn set(&mut self, spec: &str) -> Result<(), String> {
        let (name, value) = spec
            .split_once('=')
            .map(|(n, v)| (n.trim(), v.trim()))
            .ok_or_else(|| format!("--limit `{spec}` is not NAME=VALUE"))?;
        let bad = |what: &str| format!("--limit {name}=`{value}`: {what}");
        let count = || {
            value
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| bad("expected a whole number above 0"))
        };
        let rate = || {
            let (burst, per) = value
                .split_once('/')
                .ok_or_else(|| bad("expected BURST/PERIOD, such as 10/6s"))?;
            let burst = burst
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| bad("the burst must be a whole number above 0"))?;
            Ok::<_, String>(Rate::new(
                burst,
                parse_duration(per).ok_or_else(|| bad("bad period"))?,
            ))
        };
        match name {
            "flows" => self.flows = rate()?,
            "register" => self.register = rate()?,
            "calls" => self.calls = rate()?,
            "account_signins" => self.account_signins = rate()?,
            "mcp_inits" => self.mcp_inits = rate()?,
            "account_requests" => self.account_requests = rate()?,
            "email_sends_per_address" => self.email_sends_per_address = rate()?,
            "email_sends_per_ip" => self.email_sends_per_ip = rate()?,
            "email_checks" => self.email_checks = rate()?,
            "email_checks_per_flow" => self.email_checks_per_flow = rate()?,
            "email_sends_per_day" => self.email_sends_per_day = count()?,
            "email_sends_per_flow" => self.email_sends_per_flow = count()?,
            "email_code_attempts" => self.email_code_attempts = count()?,
            "max_stores" => self.max_stores = count()?,
            "store_bytes" => self.store_bytes = count()?,
            "store_concepts" => self.store_concepts = count()?,
            "store_questions" => self.store_questions = count()?,
            "store_answers" => self.store_answers = count()?,
            "mcp_sessions_per_account" => self.mcp_sessions_per_account = count()?,
            "flows_per_client" => self.flows_per_client = count()?,
            "max_flows" => self.max_flows = count()?,
            "max_unused_clients" => self.max_unused_clients = count()?,
            "unused_client_s" => {
                self.unused_client_s = i64::try_from(count()?).unwrap_or(i64::MAX);
            }
            "streams_per_account" => self.streams_per_account = count()?,
            "grants_per_account" => self.grants_per_account = count()?,
            "sessions_per_account" => self.sessions_per_account = count()?,
            "max_connections" => self.max_connections = count()?,
            "mcp_initialize_timeout" => {
                self.mcp_initialize_timeout =
                    parse_duration(value).ok_or_else(|| bad("bad duration"))?
            }
            "read_timeout" => {
                self.read_timeout = parse_duration(value).ok_or_else(|| bad("bad duration"))?;
            }
            _ => {
                return Err(format!(
                    "--limit: unknown limit `{name}` (known: {LIMIT_NAMES})"
                ));
            }
        }
        *self = self.clamped();
        Ok(())
    }

    /// Brings every limit within range: counts at least 1, `max_connections` at most
    /// [`MAX_CONNECTIONS`], durations between 1 ms and [`MAX_LIMIT_DURATION`],
    /// `unused_client_s` between 1 s and [`MAX_UNUSED_CLIENT_S`]. Applied by [`Limits::set`] and
    /// when public mode starts, so no setting can panic a semaphore or overflow a deadline.
    pub fn clamped(mut self) -> Self {
        let d = |v: Duration| v.clamp(Duration::from_millis(1), MAX_LIMIT_DURATION);
        let r = |mut v: Rate| {
            v.burst = v.burst.max(1);
            v.per = d(v.per);
            v
        };
        self.flows = r(self.flows);
        self.register = r(self.register);
        self.calls = r(self.calls);
        self.account_signins = r(self.account_signins);
        self.mcp_inits = r(self.mcp_inits);
        self.account_requests = r(self.account_requests);
        self.email_sends_per_address = r(self.email_sends_per_address);
        self.email_sends_per_ip = r(self.email_sends_per_ip);
        self.email_checks = r(self.email_checks);
        self.email_checks_per_flow = r(self.email_checks_per_flow);
        for n in [
            &mut self.max_stores,
            &mut self.store_bytes,
            &mut self.store_concepts,
            &mut self.store_questions,
            &mut self.store_answers,
            &mut self.flows_per_client,
            &mut self.max_flows,
            &mut self.max_unused_clients,
            &mut self.streams_per_account,
            &mut self.grants_per_account,
            &mut self.mcp_sessions_per_account,
            &mut self.sessions_per_account,
            &mut self.email_sends_per_day,
            &mut self.email_sends_per_flow,
            &mut self.email_code_attempts,
        ] {
            *n = (*n).max(1);
        }
        self.max_connections = self.max_connections.clamp(1, MAX_CONNECTIONS);
        self.read_timeout = d(self.read_timeout);
        self.mcp_initialize_timeout = d(self.mcp_initialize_timeout);
        self.unused_client_s = self.unused_client_s.clamp(1, MAX_UNUSED_CLIENT_S);
        self
    }

    /// Sets several, comma separated (`KEYSTONE_LIMITS`).
    pub fn set_all(&mut self, specs: &str) -> Result<(), String> {
        for spec in specs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            self.set(spec)?;
        }
        Ok(())
    }
}

/// `250ms`, `6s`, `2m`, or plain seconds; above zero.
fn parse_duration(v: &str) -> Option<Duration> {
    let v = v.trim();
    let (n, unit) = match v.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => (&v[..i], &v[i..]),
        None => (v, "s"),
    };
    let n: u64 = n.parse().ok().filter(|n| *n > 0)?;
    match unit {
        "ms" => Some(Duration::from_millis(n)),
        "s" => Some(Duration::from_secs(n)),
        "m" => Some(Duration::from_secs(n.checked_mul(60)?)),
        _ => None,
    }
}

/// Where a request's client address comes from, for the per-address limits. Public mode
/// refuses to start until this is chosen: behind a proxy the TCP peer is the proxy, and every
/// client would share one budget.
pub const CLIENT_IP_NONE: &str = "none";

/// Who may sign in. Empty: anyone with a GitHub account or an email address (open sign-up).
/// Not empty: only the listed GitHub accounts, addresses and address domains.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowlist {
    /// GitHub numeric user ids (stable).
    pub ids: Vec<u64>,
    /// GitHub logins, compared without case. A login can be renamed and then claimed by someone
    /// else, so ids are the safer entry.
    pub logins: Vec<String>,
    /// Email addresses, normalised and lower-cased (`--allow-email ann@school.edu`).
    pub emails: Vec<String>,
    /// Lower-case address domains (`--allow-email @school.edu`): any address at exactly that
    /// domain (not its subdomains).
    pub domains: Vec<String>,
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
        self.ids.is_empty()
            && self.logins.is_empty()
            && self.emails.is_empty()
            && self.domains.is_empty()
    }

    /// Adds email entries (`--allow-email`, `KEYSTONE_ALLOW_EMAIL`): comma separated, each an
    /// address or `@domain`.
    pub fn add_emails(&mut self, text: &str) -> Result<(), String> {
        for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            self.add_email(entry)?;
        }
        Ok(())
    }

    /// One email entry: an address (normalised as at sign-in, compared lower-cased) or
    /// `@domain`.
    pub fn add_email(&mut self, entry: &str) -> Result<(), String> {
        let entry = entry.trim();
        if let Some(domain) = entry.strip_prefix('@') {
            let probe = email::normalize(&format!("x@{domain}"))
                .map_err(|_| format!("`{entry}` is not an email domain such as @school.edu"))?;
            self.domains.push(email::domain_of(&probe).to_string());
        } else {
            let a = email::normalize(entry)
                .map_err(|_| format!("`{entry}` is not an email address or @domain"))?;
            self.emails.push(email::canonical(&a));
        }
        Ok(())
    }

    /// Whether this normalised address may sign in (always, when the list is empty). Compared
    /// lower-cased, like the account id.
    pub fn allows_email(&self, address: &str) -> bool {
        let address = email::canonical(address);
        let domain = email::domain_of(&address);
        self.is_empty()
            || self.emails.contains(&address)
            || self.domains.iter().any(|d| d == domain)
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
    /// The upstream GitHub OAuth app.
    pub github: Option<GithubConfig>,
    /// Email sign-in through Resend. Public mode refuses to start with neither this nor GitHub.
    pub email: Option<EmailConfig>,
    /// The auth store. Default `{data}/.auth/auth.rl` (a hidden directory, so it is never
    /// listed as a student).
    pub auth_store: Option<PathBuf>,
    /// URL prefixes (an origin and a path ending in `/`, e.g. `https://claude.ai/oauth/`) under
    /// which Client ID Metadata Documents are fetched (none: CIMD off, DCR only).
    pub cimd_origins: Vec<String>,
    /// Who may sign in (empty: anyone with a GitHub account).
    pub allow: Allowlist,
    /// The operator's student id (`gh-<id>` or `em-<hash>`; `--operator` or
    /// [`ENV_OPERATOR`]): the one signed-in account that may open `/operator`, the all-students
    /// list (#74). `None`: nobody may, and `/operator` is a 404 like any unknown path.
    pub operator: Option<String>,
    /// The header a trusted proxy puts the client's address in (`CF-Connecting-IP`), or
    /// [`CLIENT_IP_NONE`] for the TCP peer (direct exposure only). Required: `None` refuses to
    /// start ([`limits`]).
    pub client_ip_header: Option<String>,
    pub limits: Limits,
    pub lifetimes: Lifetimes,
    pub clock: AuthClock,
    /// How often expired codes, tokens, sessions and unused clients are removed.
    pub cleanup_every: Duration,
    /// Number of UTC dates of complete local snapshots retained when local backups are enabled.
    pub local_backup_keep: Option<usize>,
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
            email: None,
            auth_store: None,
            cimd_origins: Vec::new(),
            allow: Allowlist::default(),
            operator: None,
            client_ip_header: None,
            limits: Limits::default(),
            lifetimes: Lifetimes::default(),
            clock: AuthClock::system(),
            cleanup_every: Duration::from_secs(600),
            local_backup_keep: None,
            session_recheck: Duration::from_secs(30),
        }
    }
}

/// Environment variable naming the operator's student id (`--operator` wins over it).
pub const ENV_OPERATOR: &str = "KEYSTONE_OPERATOR";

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
    /// The operator's student id, if one is configured (#74): only that signed-in account may
    /// open `/operator`.
    pub operator: Option<String>,
    pub lifetimes: Lifetimes,
    /// Local snapshot retention passed by the hosting server, if enabled.
    pub local_backup_keep: Option<usize>,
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
        // An empty operator is no operator; anything else must be a student id of the shape a
        // sign-in produces (`gh-<id>` or `em-<hash>`), checked exactly as store creation is.
        let operator = cfg
            .operator
            .as_deref()
            .map(str::trim)
            .filter(|o| !o.is_empty())
            .map(|o| {
                crate::store::validate_student_id(o).map_err(|e| {
                    format!("--operator `{o}` is not a student id such as gh-9533376: {e}")
                })?;
                Ok::<_, String>(o.to_string())
            })
            .transpose()?;
        Ok(Self {
            resource: format!("{base}{MCP_PATH}"),
            host,
            base,
            base_url,
            operator,
            lifetimes: cfg.lifetimes,
            local_backup_keep: cfg.local_backup_keep,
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

    /// A browser `Origin` that is this server's own (or none at all), or `null` on a request
    /// the browser itself marks `Sec-Fetch-Site: same-origin`.
    ///
    /// Why `null` can be ours: under the Fetch spec a non-CORS request (a form POST) whose
    /// referrer policy is `no-referrer` serializes its origin as `null`, even same-origin, so a
    /// form on a `no-referrer` page arrives with `Origin: null` (Chromium does exactly this).
    /// Keystone's own form pages are `same-origin` now, but a cached page, an extension or a
    /// user policy can still force `no-referrer`. `Sec-Fetch-Site` is a forbidden header name
    /// that only the browser sets, so a page cannot forge `same-origin` on a request it starts
    /// from another site. Every other `null` is refused: no `Sec-Fetch-Site` (an old browser, or
    /// not a browser: we cannot tell where it came from), `cross-site`, `same-site` (a sibling
    /// subdomain is another origin) and `none` (typed or bookmarked, which never POSTs a form).
    /// Exactly one of each header, or refused. The CSRF token and the flow cookie are checked
    /// as well, by the forms themselves.
    ///
    /// For Keystone's own forms. `/mcp` uses [`Settings::mcp_origin_allowed`].
    pub fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        self.origin_check(headers, true)
    }

    /// The `/mcp` endpoint's check: no `Origin` (claude.ai's servers, Claude Code: every
    /// supported client) or exactly this server's own. Unlike the forms', `null` is always
    /// refused, even `same-origin`: no Keystone page calls `/mcp` and MCP clients in a browser
    /// are not supported, so nothing legitimate sends it, and the endpoint keeps its behaviour.
    pub fn mcp_origin_allowed(&self, headers: &HeaderMap) -> bool {
        self.origin_check(headers, false)
    }

    fn origin_check(&self, headers: &HeaderMap, same_origin_null: bool) -> bool {
        let origins: Vec<_> = headers.get_all(header::ORIGIN).iter().collect();
        match origins.as_slice() {
            [] => true,
            [o] if o.as_bytes() == b"null" => {
                if !same_origin_null {
                    return false;
                }
                let sites: Vec<_> = headers.get_all("sec-fetch-site").iter().collect();
                matches!(sites.as_slice(), [s] if s.as_bytes() == b"same-origin")
            }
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

/// Who an upstream sign-in (GitHub or an emailed code) said the student is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Github(GithubUser),
    Email(EmailUser),
}

impl Identity {
    /// The store id: `gh-<id>` or `em-<hash>`.
    pub fn store_id(&self) -> String {
        match self {
            Identity::Github(u) => u.store_id(),
            Identity::Email(u) => u.store_id(),
        }
    }

    /// The label shown on pages: `@login`, or the address.
    pub fn label(&self) -> String {
        match self {
            Identity::Github(u) => format!("@{}", u.login),
            Identity::Email(u) => u.address.clone(),
        }
    }
}

#[derive(Debug, Clone)]
struct Flow {
    kind: FlowKind,
    /// The `state` sent to GitHub (empty until the GitHub leg starts).
    upstream_state: String,
    /// The PKCE verifier for GitHub.
    verifier: String,
    expires_s: i64,
    /// Set once the upstream (GitHub, or a correct emailed code) has said who it is.
    user: Option<Identity>,
    /// The normalised address a code was asked for (the email leg).
    email: Option<String>,
    /// Codes asked for in this flow ([`Limits::email_sends_per_flow`]).
    email_sends: usize,
    /// GitHub's code is being exchanged right now (a second callback must not exchange again).
    exchanging: bool,
    /// The consent form's CSRF token.
    csrf: String,
    /// Who started it (the per-client cap).
    client: ClientKey,
    /// Insertion order (eviction takes the oldest).
    seq: u64,
}

impl Flow {
    /// A flow with no upstream leg started yet.
    fn new(kind: FlowKind, client: ClientKey, expires_s: i64) -> Self {
        Self {
            kind,
            upstream_state: String::new(),
            verifier: String::new(),
            expires_s,
            user: None,
            email: None,
            email_sends: 0,
            exchanging: false,
            csrf: random_token(""),
            client,
            seq: 0,
        }
    }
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

    /// Clears the flow's `exchanging` mark when dropped, so a callback that ends early (an
    /// error, or a client that hung up mid-exchange) does not leave later callbacks refused.
    fn exchange_guard<'a>(&'a self, id: &str) -> ExchangeGuard<'a> {
        ExchangeGuard {
            flows: self,
            id: id.to_string(),
        }
    }

    /// Records who signed in on a flow, once: `false` if the flow is gone or someone already
    /// signed in on it (a second, racing completion is refused).
    fn claim_user(&self, id: &str, user: Identity, until: i64) -> bool {
        let mut t = self.lock();
        match t.map.get_mut(&hash(id)) {
            Some(f) if f.user.is_none() => {
                f.user = Some(user);
                f.exchanging = false;
                f.expires_s = until;
                true
            }
            _ => false,
        }
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Flow)) {
        if let Some(flow) = self.lock().map.get_mut(&hash(id)) {
            f(flow);
        }
    }

    fn remove(&self, id: &str) -> Option<Flow> {
        self.lock().map.remove(&hash(id))
    }

    /// Deletion invalidates every in-flight upstream proof. Some flows do not know their
    /// account until the delayed callback or code check completes.
    fn clear(&self) {
        self.lock().map.clear();
    }

    fn purge(&self, now_s: i64) {
        self.lock().map.retain(|_, f| f.expires_s > now_s);
    }

    fn len(&self) -> usize {
        self.lock().map.len()
    }
}

struct ExchangeGuard<'a> {
    flows: &'a Flows,
    id: String,
}

impl Drop for ExchangeGuard<'_> {
    fn drop(&mut self) {
        self.flows.update(&self.id, |f| f.exchanging = false);
    }
}

// The authorization server ----------------------------------------------------------------------

/// Public mode's sign-in state, shared by the routes. Start it with [`Auth::start`].
pub struct Auth {
    settings: Settings,
    store: Arc<AuthStore>,
    github: Option<github::Github>,
    /// Email sign-in (`None`: off).
    resend: Option<Arc<email::Resend>>,
    cimd: cimd::Cimd,
    flows: Arc<Flows>,
    clock: AuthClock,
    /// The server default zone (for the consent page's zone field).
    default_tz: String,
    allow: Allowlist,
    limits: Limits,
    client_ip: ClientIp,
    flow_limit: Limiter,
    register_limit: Limiter,
    call_limit: Limiter,
    account_limit: Limiter<String>,
    mcp_init_limit: Limiter<String>,
    account_request_limit: Limiter<String>,
    email_address_limit: Limiter<String>,
    email_ip_limit: Limiter,
    email_check_ip_limit: Limiter,
    email_check_flow_limit: Limiter<String>,
    email_daily: email::DailyCount,
    email_send_failures: std::sync::atomic::AtomicU64,
    backup_status: crate::backup::SharedStatus,
    /// Hashes of dashboard sessions just signed out (open event streams end on them).
    logouts: tokio::sync::broadcast::Sender<String>,
    /// MCP transports opened under an account must end when that account is deleted.
    account_deletions: tokio::sync::broadcast::Sender<(String, u64)>,
    /// In-memory generation bound to each public MCP transport. A deletion makes every old
    /// transport stale even after the same account signs in again.
    session_generations: Mutex<HashMap<String, u64>>,
    session_recheck: Duration,
    deletion_manager: std::sync::OnceLock<Arc<crate::store::StoreManager>>,
    /// Shutdown has begun: idle connections close and auth bodies still arriving are dropped.
    closing: CancellationToken,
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
        if cfg.github.is_none() && cfg.email.is_none() {
            return Err(format!(
                "public mode needs sign-in configured: set {} and {} (or {}) to a GitHub OAuth \
                 app's client id and secret, or {} (or {}) and --email-from for email sign-in \
                 through Resend; refusing to serve without authentication",
                github::ENV_CLIENT_ID,
                github::ENV_CLIENT_SECRET,
                github::ENV_CLIENT_SECRET_FILE,
                email::ENV_API_KEY,
                email::ENV_API_KEY_FILE,
            ));
        }
        let settings = Settings::new(cfg)?;
        let origins = cfg
            .cimd_origins
            .iter()
            .map(|o| cimd::parse_prefix(o))
            .collect::<Result<Vec<_>, _>>()?;
        let client_ip = match cfg.client_ip_header.as_deref().map(str::trim) {
            None | Some("") => {
                return Err(
                    "public mode needs --client-ip-header: the header your proxy puts the client's \
                     address in (CF-Connecting-IP behind Cloudflare), or `none` when clients \
                     connect to Keystone directly. Behind a proxy every connection comes from the \
                     proxy, so without the header all users would share one rate limit"
                        .to_string(),
                );
            }
            Some(h) if h.eq_ignore_ascii_case(CLIENT_IP_NONE) => {
                tracing::warn!(
                    "--client-ip-header none: rate limits are per connection peer; behind a \
                     proxy, every user shares the proxy's budget"
                );
                ClientIp::new(None)?
            }
            Some(h) => ClientIp::new(Some(h))?,
        };
        if cfg.allow.is_empty() {
            tracing::warn!(
                "public mode with open sign-up: any GitHub account or email address can sign in \
                 and create a study record (set --allow-github-id, --allow-github-login or \
                 --allow-email to restrict it)"
            );
        }
        let github = cfg
            .github
            .as_ref()
            .map(|gh| github::Github::new(gh, &format!("{}/oauth/github/callback", settings.base)))
            .transpose()?;
        let resend = cfg
            .email
            .as_ref()
            .map(|e| email::Resend::new(e).map(Arc::new))
            .transpose()?;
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
            resend,
            cimd: cimd::Cimd::new(origins)?,
            flows: Arc::default(),
            clock: cfg.clock.clone(),
            default_tz: default_tz.to_string(),
            allow: cfg.allow.clone(),
            limits: cfg.limits.clamped(),
            client_ip,
            flow_limit: Limiter::new(cfg.limits.flows),
            register_limit: Limiter::new(cfg.limits.register),
            call_limit: Limiter::new(cfg.limits.calls),
            account_limit: Limiter::new(cfg.limits.clamped().account_signins),
            mcp_init_limit: Limiter::new(cfg.limits.clamped().mcp_inits),
            account_request_limit: Limiter::new(cfg.limits.clamped().account_requests),
            email_address_limit: Limiter::new(cfg.limits.clamped().email_sends_per_address),
            email_ip_limit: Limiter::new(cfg.limits.clamped().email_sends_per_ip),
            email_check_ip_limit: Limiter::new(cfg.limits.clamped().email_checks),
            email_check_flow_limit: Limiter::new(cfg.limits.clamped().email_checks_per_flow),
            email_daily: email::DailyCount::default(),
            email_send_failures: std::sync::atomic::AtomicU64::new(0),
            backup_status: Default::default(),
            logouts: tokio::sync::broadcast::channel(1024).0,
            account_deletions: tokio::sync::broadcast::channel(128).0,
            session_generations: Mutex::default(),
            session_recheck: cfg.session_recheck,
            deletion_manager: std::sync::OnceLock::new(),
            closing: CancellationToken::new(),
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

    pub(crate) fn backup_status(&self) -> crate::backup::SharedStatus {
        self.backup_status.clone()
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

    /// Takes one new MCP session from `account`'s budget; `Err` is the seconds to wait.
    pub fn check_mcp_init(&self, account: &str) -> Result<(), u64> {
        self.mcp_init_limit.check(account.to_string())
    }

    /// Takes one authenticated MCP request from the account budget.
    pub fn check_account_request(&self, account: &str) -> Result<(), u64> {
        self.account_request_limit.check(account.to_string())
    }

    /// Sign-ins in progress (for tests and the log).
    pub fn flows_in_progress(&self) -> usize {
        self.flows.len()
    }

    pub(crate) fn subscribe_account_deletions(
        &self,
    ) -> tokio::sync::broadcast::Receiver<(String, u64)> {
        self.account_deletions.subscribe()
    }

    pub(crate) fn session_generation(&self, account: &str) -> u64 {
        self.session_generations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(account)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn invalidate_account_sessions(&self, account: &str) -> u64 {
        let mut generations = self
            .session_generations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let generation = generations.entry(account.to_string()).or_insert(0);
        *generation = generation.wrapping_add(1);
        *generation
    }

    /// Lease an account's identity write against deletion. A flow reaching this point while
    /// deletion owns the account fence is refused; it must start again after deletion completes.
    pub(crate) fn account_admission(&self, account: &str) -> crate::Result<Option<std::fs::File>> {
        let Some(manager) = self.deletion_manager.get() else {
            return Ok(None);
        };
        let lease = manager.account_admission_lease(account)?;
        if manager.deletion_pending(account)? {
            return Err(crate::Error::AccountDeleting);
        }
        Ok(Some(lease))
    }

    /// Whether a GitHub account may sign in (the allowlist; everyone when it is empty).
    pub fn allows(&self, user: &GithubUser) -> bool {
        self.allow.allows(user.id, Some(&user.login))
    }

    /// Whether an account (`gh-<id>`, or `em-<hash>` whose login is its address) that signed in
    /// earlier is still allowed: an allowlist changed by a restart applies to tokens and
    /// sessions issued before it.
    fn account_allowed(&self, account: &str, login: Option<&str>) -> bool {
        if self
            .deletion_manager
            .get()
            .is_some_and(|m| m.deletion_pending(account).unwrap_or(true))
        {
            return false;
        }
        if self.allow.is_empty() {
            return true;
        }
        if account.starts_with(email::ACCOUNT_PREFIX) {
            return login.is_some_and(|a| email::store_id(a) == account && self.allows_email(a));
        }
        account
            .strip_prefix("gh-")
            .and_then(|id| id.parse::<u64>().ok())
            .is_some_and(|id| self.allow.allows(id, login))
    }

    /// Recover interrupted deletions before the public server accepts requests.
    pub fn configure_deletions(
        &self,
        manager: Arc<crate::store::StoreManager>,
    ) -> crate::Result<()> {
        for id in manager.pending_deletions()? {
            // A single damaged or temporarily locked account must not prevent unrelated
            // accounts from authenticating. The marker is intentionally retained on every
            // failure so this account remains quarantined and is retried on the next startup.
            let recovered = (|| -> crate::Result<()> {
                let _publication = manager.snapshot_publication_delete_lease()?;
                let lease = manager.begin_deletion(&id)?;
                self.store.delete_account(&id)?;
                self.store.checkpoint()?;
                manager.remove_deleted_store_with_lease(&lease)?;
                manager.clear_deletion_with_lease(lease)
            })();
            if let Err(error) = recovered {
                tracing::error!(account = %id, error = %error, "account deletion recovery pending");
            }
        }
        self.deletion_manager
            .set(manager)
            .map_err(|_| crate::Error::StoreManagerClosed)?;
        Ok(())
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

    /// Fires when shutdown begins (the public accept loop closes idle connections on it).
    pub fn closing(&self) -> CancellationToken {
        self.closing.clone()
    }

    /// The start of shutdown: requests still sending a head or an auth body are dropped.
    pub fn begin_shutdown(&self) {
        self.closing.cancel();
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
            .route("/auth/github", post(email::choose_github))
            .route("/auth/email", post(email::send))
            .route("/auth/email/verify", post(email::verify))
            .route("/auth/login", get(session::login))
            .route(
                "/auth/logout",
                get(session::logout_page).post(session::logout),
            )
            .route(
                "/auth/account/delete",
                get(session::delete_page).post(session::delete_account),
            )
            .route("/auth/me", get(session::me))
            .route("/auth/config", get(session::config))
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
    // The pages (consent, sign-in choice, code entry, sign-out) post forms back here:
    // `same-origin`, so they carry a real `Origin`; JSON and redirects stay `no-referrer`.
    let policy = crate::dashboard::referrer_policy(h);
    h.insert(header::REFERRER_POLICY, policy);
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
        "/oauth/github/callback"
        | "/oauth/consent"
        | "/auth/github"
        | "/auth/email"
        | "/auth/email/verify" => Some((&auth.call_limit, false)),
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
        let read = tokio::select! {
            // A body that has already arrived wins over a shutdown that began meanwhile.
            biased;
            read = tokio::time::timeout(
                auth.limits.read_timeout,
                axum::body::to_bytes(body, MAX_AUTH_BODY),
            ) => read,
            _ = auth.closing.cancelled() => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    axum::Json(json!({ "error": "temporarily_unavailable",
                                       "error_description": "shutting down" })),
                )
                    .into_response();
            }
        };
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
async fn healthz(State(auth): State<Arc<Auth>>) -> Response {
    let status = auth
        .backup_status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    axum::Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "commit": COMMIT,
        "email_send_failures": auth.email_send_failures.load(std::sync::atomic::Ordering::Relaxed),
        "backup": { "last_success": status.last_success, "failures": status.failures, "last_error": status.last_error.as_ref().map(|_| "snapshot failed; see server logs") },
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
    fn operator_ids_are_validated() {
        let mut c = PublicConfig::new("keystone.example");
        assert_eq!(Settings::new(&c).unwrap().operator, None);
        c.operator = Some("gh-9533376".into());
        assert_eq!(
            Settings::new(&c).unwrap().operator,
            Some("gh-9533376".into())
        );
        c.operator = Some(format!("em-{}", "a".repeat(32)));
        assert!(Settings::new(&c).unwrap().operator.is_some());
        // Empty is unset; anything that is not a student id refuses to start.
        c.operator = Some("  ".into());
        assert_eq!(Settings::new(&c).unwrap().operator, None);
        for bad in ["../etc", "GH-1", "-ann", "a b", "ann!"] {
            c.operator = Some(bad.into());
            assert!(Settings::new(&c).is_err(), "{bad}");
        }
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
            assert!(!s.mcp_origin_allowed(&h(bad)), "{bad}");
        }
        assert!(s.mcp_origin_allowed(&HeaderMap::new()));
        assert!(s.mcp_origin_allowed(&h("https://keystone.example")));
        let mut two = h("https://keystone.example");
        two.append(
            header::ORIGIN,
            HeaderValue::from_static("https://keystone.example"),
        );
        assert!(!s.origin_allowed(&two));
        assert!(!s.mcp_origin_allowed(&two));
    }

    /// Chromium sends `Origin: null` for a same-origin form POST from a `no-referrer` page; with
    /// `Sec-Fetch-Site: same-origin` (which a page cannot forge) the forms accept it.
    #[test]
    fn a_null_origin_passes_only_when_the_browser_says_same_origin() {
        let s = settings(None);
        let h = |origin: &str, sites: &[&str]| {
            let mut m = HeaderMap::new();
            m.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            for site in sites {
                m.append("sec-fetch-site", HeaderValue::from_str(site).unwrap());
            }
            m
        };
        assert!(s.origin_allowed(&h("null", &["same-origin"])));
        for sites in [
            &["cross-site"][..],
            &["same-site"],
            &["none"],
            &[],
            &["SAME-ORIGIN"],
            &["same-origin, cross-site"],
            &["same-origin", "same-origin"],
            &["same-origin", "cross-site"],
        ] {
            assert!(!s.origin_allowed(&h("null", sites)), "{sites:?}");
        }
        // A real origin must still be ours, whatever `Sec-Fetch-Site` claims.
        assert!(!s.origin_allowed(&h("https://evil.example", &["same-origin"])));
        assert!(!s.origin_allowed(&h("http://keystone.example", &["same-origin"])));
        assert!(s.origin_allowed(&h("https://keystone.example", &["same-origin"])));
        assert!(s.origin_allowed(&h("https://keystone.example", &["cross-site"])));
        // Missing passes, as before (non-browser clients send no `Origin`).
        assert!(s.origin_allowed(&HeaderMap::new()));
        // Duplicate `Origin` headers are refused, `null` ones too.
        let mut two = h("null", &["same-origin"]);
        two.append(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!s.origin_allowed(&two));
        // `/mcp` refuses `null` even same-origin.
        assert!(!s.mcp_origin_allowed(&h("null", &["same-origin"])));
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
    fn a_dropped_exchange_does_not_leave_the_flow_busy() {
        let flows = Flows::default();
        let flow = Flow {
            kind: FlowKind::Dashboard { next: "/".into() },
            upstream_state: "s".into(),
            verifier: "v".into(),
            expires_s: 100,
            user: None,
            email: None,
            email_sends: 0,
            exchanging: false,
            csrf: "c".into(),
            client: ClientKey::new("10.0.0.1".parse().unwrap()),
            seq: 0,
        };
        let id = flows.insert(flow, 0, &Limits::default());
        assert!(matches!(
            flows.begin_callback(&id, 1),
            Callback::Exchange(_)
        ));
        {
            let _guard = flows.exchange_guard(&id);
            assert!(matches!(flows.begin_callback(&id, 1), Callback::Busy));
            // The callback's future is dropped here (an error, or the client hung up).
        }
        assert!(matches!(
            flows.begin_callback(&id, 1),
            Callback::Exchange(_)
        ));
    }

    #[test]
    fn limits_are_settable() {
        let mut l = Limits::default();
        l.set("flows=20/3s").unwrap();
        assert_eq!(l.flows, Rate::new(20, Duration::from_secs(3)));
        l.set_all("calls=100/500ms, grants_per_account=4,read_timeout=1m")
            .unwrap();
        assert_eq!(l.calls, Rate::new(100, Duration::from_millis(500)));
        assert_eq!(l.grants_per_account, 4);
        assert_eq!(l.read_timeout, Duration::from_secs(60));
        l.set("register=5/60").unwrap();
        assert_eq!(l.register, Rate::new(5, Duration::from_secs(60)));
        // Extreme values are brought within range instead of panicking later.
        l.set("max_connections=18446744073709551615").unwrap();
        assert_eq!(l.max_connections, MAX_CONNECTIONS);
        l.set("read_timeout=99999999m").unwrap();
        assert_eq!(l.read_timeout, MAX_LIMIT_DURATION);
        l.set("mcp_inits=5/99999999m").unwrap();
        assert_eq!(l.mcp_inits, Rate::new(5, MAX_LIMIT_DURATION));
        l.set("unused_client_s=18446744073709551615").unwrap();
        assert_eq!(l.unused_client_s, MAX_UNUSED_CLIENT_S);
        l.set("mcp_sessions_per_account=2").unwrap();
        assert_eq!(l.mcp_sessions_per_account, 2);
        l.set_all(
            "email_sends_per_address=2/30m, email_sends_per_ip=5/1m, email_sends_per_day=50, \
             email_sends_per_flow=7, \
             email_checks=10/1s, email_checks_per_flow=3/10s, email_code_attempts=3",
        )
        .unwrap();
        assert_eq!(
            l.email_sends_per_address,
            Rate::new(2, Duration::from_secs(1800))
        );
        assert_eq!(l.email_sends_per_ip, Rate::new(5, Duration::from_secs(60)));
        assert_eq!(l.email_sends_per_day, 50);
        assert_eq!(l.email_checks, Rate::new(10, Duration::from_secs(1)));
        assert_eq!(
            l.email_checks_per_flow,
            Rate::new(3, Duration::from_secs(10))
        );
        assert_eq!(l.email_code_attempts, 3);
        assert_eq!(l.email_sends_per_flow, 7);
        assert!(Limits::default().set("email_code_attempts=0").is_err());
        let wild = Limits {
            max_connections: usize::MAX,
            read_timeout: Duration::MAX,
            flows_per_client: 0,
            ..Limits::default()
        }
        .clamped();
        assert_eq!(wild.max_connections, MAX_CONNECTIONS);
        assert_eq!(wild.read_timeout, MAX_LIMIT_DURATION);
        assert_eq!(wild.flows_per_client, 1);
        for bad in [
            "flows",
            "flows=10",
            "flows=0/1s",
            "flows=10/0s",
            "flows=10/1h",
            "max_flows=0",
            "max_flows=-1",
            "nope=1",
            "read_timeout=soon",
        ] {
            assert!(Limits::default().set(bad).is_err(), "{bad}");
        }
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
        // Email entries: addresses (normalised) and @domains (exact).
        assert!(Allowlist::default().allows_email("anyone@x.example"));
        a.add_emails(" Ann@School.EDU , @Uni.Example").unwrap();
        assert_eq!(a.emails, ["ann@school.edu"]);
        assert_eq!(a.domains, ["uni.example"]);
        assert!(a.allows_email("Ann@school.edu"));
        assert!(a.allows_email("aNN@school.edu"), "compared lower-cased");
        assert!(a.allows_email("bob@uni.example"));
        assert!(!a.allows_email("bob@sub.uni.example"));
        assert!(!a.allows(999, Some("nobody")));
        let mut only_email = Allowlist::default();
        only_email.add_email("@uni.example").unwrap();
        assert!(!only_email.allows(1, Some("alice")), "one list for both");
        for bad in ["ann", "@", "@x", "a b@x.edu"] {
            assert!(Allowlist::default().add_email(bad).is_err(), "{bad}");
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
