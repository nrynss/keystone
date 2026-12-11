//! The auth store: registered clients, authorization codes, token families and dashboard
//! sessions, in a Relate store of its own (`auth.rl`), written through the named queries in
//! `auth_queries/*.cypher` with the same conventions as the student stores (`docs/graph-model.md`,
//! "Rules for queries": every write returns a row when applied, guarded writes return none when
//! refused, and `Query::run` turns that into `Error::NotApplied`).
//!
//! # The graph
//!
//! ```text
//! (:Account {id: 'gh-<GitHub user id>', github_id, login, name?})  (`name`: the sanitised GitHub profile name, a label only; absent until a sign-in reports one)
//! (:Account {id: 'em-<hash of the address>', email, login})   (an email sign-in; never linked)
//!     -[:HOLDS]->     (:Grant {id, client, resource, scope, tz, expires_s})
//!                         -[:ISSUED]-> (:AccessToken {hash, expires_s})
//!                         -[:ISSUED]-> (:RefreshToken {hash, expires_s, used})
//!     -[:SIGNED_IN]-> (:Session {hash, expires_s})
//! (:Client {id, name, redirect_uris, kind})          (:Code {hash, ..., used, grant})
//! (:EmailCode {flow, account, hash, expires_s, attempts})  (one pending email code per flow)
//! ```
//!
//! A `Grant` is one token family: the tokens of one consent, rotated from one another. Revoking
//! it (refresh-token reuse, code reuse, RFC 7009 revocation) deletes every token it issued.
//!
//! # Secrets
//!
//! Only the SHA-256 (hex) of each code, token and session cookie is stored, never the value: a
//! copy of `auth.rl` lets nobody sign in. Lookups are by that hash through a unique index, and
//! the stored hash is compared again with a constant-time comparison before it is trusted.
//!
//! # Writes
//!
//! Every write runs in one transaction under one process-wide mutex ([`AuthStore`] serialises
//! its writers, so they never conflict with each other); reads run concurrently on their own
//! connections. A Relate write conflict (only possible against a checkpoint) is retried.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use relate::{Connection, Database, Value};
use serde_json::Value as Json;

use crate::dashboard::json::rows;
use crate::queries::{Params, Query, s};
use crate::{Error, Result};

use super::{ct_eq, hash, random_token, s256};

macro_rules! auth_queries {
    ($($konst:ident => $name:literal),* $(,)?) => {
        $(
            #[doc = concat!("`auth_queries/", $name, ".cypher`")]
            pub const $konst: Query = Query {
                name: $name,
                text: include_str!(concat!("../../../auth_queries/", $name, ".cypher")),
            };
        )*
        /// Every auth-store query, in registry order.
        pub const ALL: &[Query] = &[$($konst),*];
    };
}

auth_queries! {
    AUTH_SCHEMA_META_KEY_UNIQUE => "auth_schema_meta_key_unique",
    AUTH_SCHEMA_ACCOUNT_ID_UNIQUE => "auth_schema_account_id_unique",
    AUTH_SCHEMA_CLIENT_ID_UNIQUE => "auth_schema_client_id_unique",
    AUTH_SCHEMA_GRANT_ID_UNIQUE => "auth_schema_grant_id_unique",
    AUTH_SCHEMA_CODE_HASH_UNIQUE => "auth_schema_code_hash_unique",
    AUTH_SCHEMA_ACCESS_HASH_UNIQUE => "auth_schema_access_hash_unique",
    AUTH_SCHEMA_REFRESH_HASH_UNIQUE => "auth_schema_refresh_hash_unique",
    AUTH_SCHEMA_SESSION_HASH_UNIQUE => "auth_schema_session_hash_unique",
    AUTH_SCHEMA_EMAIL_CODE_FLOW_UNIQUE => "auth_schema_email_code_flow_unique",
    AUTH_META_INIT => "auth_meta_init",
    AUTH_ACCOUNT_UPSERT => "auth_account_upsert",
    AUTH_ACCOUNT_EXISTS => "auth_account_exists",
    AUTH_ACCOUNT_DELETE => "auth_account_delete",
    AUTH_ACCOUNT_DELETE_CODES => "auth_account_delete_codes",
    AUTH_ACCOUNT_DELETE_EMAIL_CODES => "auth_account_delete_email_codes",
    AUTH_EMAIL_ACCOUNT_UPSERT => "auth_email_account_upsert",
    AUTH_EMAIL_CODE_PUT => "auth_email_code_put",
    AUTH_EMAIL_CODE_READ => "auth_email_code_read",
    AUTH_EMAIL_CODE_ATTEMPT => "auth_email_code_attempt",
    AUTH_EMAIL_CODE_DELETE => "auth_email_code_delete",
    AUTH_CLIENT_CREATE => "auth_client_create",
    AUTH_CLIENT_UPSERT => "auth_client_upsert",
    AUTH_CLIENT_READ => "auth_client_read",
    AUTH_CLIENT_UNUSED_LIST => "auth_client_unused_list",
    AUTH_CLIENT_DELETE_UNUSED => "auth_client_delete_unused",
    AUTH_CODE_CREATE => "auth_code_create",
    AUTH_CODE_READ => "auth_code_read",
    AUTH_CODE_CONSUME => "auth_code_consume",
    AUTH_GRANT_CREATE => "auth_grant_create",
    AUTH_ACCOUNT_GRANT_LIST => "auth_account_grant_list",
    AUTH_ACCOUNT_SESSION_LIST => "auth_account_session_list",
    AUTH_ACCESS_CREATE => "auth_access_create",
    AUTH_REFRESH_CREATE => "auth_refresh_create",
    AUTH_ACCESS_READ => "auth_access_read",
    AUTH_REFRESH_READ => "auth_refresh_read",
    AUTH_REFRESH_CONSUME => "auth_refresh_consume",
    AUTH_REFRESH_GRACE => "auth_refresh_grace",
    AUTH_GRANT_REVOKE_TOKENS => "auth_grant_revoke_tokens",
    AUTH_GRANT_DELETE => "auth_grant_delete",
    AUTH_TOKEN_GRANT => "auth_token_grant",
    AUTH_SESSION_CREATE => "auth_session_create",
    AUTH_SESSION_READ => "auth_session_read",
    AUTH_SESSION_DELETE => "auth_session_delete",
    AUTH_CLEANUP_CODES => "auth_cleanup_codes",
    AUTH_CLEANUP_REFRESH => "auth_cleanup_refresh",
    AUTH_CLEANUP_ACCESS => "auth_cleanup_access",
    AUTH_CLEANUP_GRANT_LIST => "auth_cleanup_grant_list",
    AUTH_CLEANUP_SESSIONS => "auth_cleanup_sessions",
    AUTH_CLEANUP_CLIENTS => "auth_cleanup_clients",
    AUTH_CLEANUP_EMAIL_CODES => "auth_cleanup_email_codes",
}

/// The auth store's schema statements, in the order they are applied.
pub const SCHEMA: &[Query] = &[
    AUTH_SCHEMA_META_KEY_UNIQUE,
    AUTH_SCHEMA_ACCOUNT_ID_UNIQUE,
    AUTH_SCHEMA_CLIENT_ID_UNIQUE,
    AUTH_SCHEMA_GRANT_ID_UNIQUE,
    AUTH_SCHEMA_CODE_HASH_UNIQUE,
    AUTH_SCHEMA_ACCESS_HASH_UNIQUE,
    AUTH_SCHEMA_REFRESH_HASH_UNIQUE,
    AUTH_SCHEMA_SESSION_HASH_UNIQUE,
    AUTH_SCHEMA_EMAIL_CODE_FLOW_UNIQUE,
];

/// Version of the auth store's graph, on its `AuthMeta` node.
pub const AUTH_SCHEMA_VERSION: i64 = 1;

/// Codes stay this long past their expiry, so a late second redemption is still seen as reuse.
const CODE_KEEP_S: i64 = 3600;

/// How many times one rotated refresh token may rotate again inside its grace window.
const MAX_GRACE: i64 = 3;

/// Attempts for a write that hits a Relate conflict.
const WRITE_ATTEMPTS: u32 = 5;

/// Prefixes of the secrets Keystone issues (they make a leaked one easy to recognise).
pub const ACCESS_PREFIX: &str = "ksa_";
pub const REFRESH_PREFIX: &str = "ksr_";
pub const CODE_PREFIX: &str = "ksc_";
pub const SESSION_PREFIX: &str = "kss_";

fn p<const N: usize>(pairs: [(&str, Value); N]) -> Params {
    crate::queries::params(pairs)
}

fn opt(v: Option<&str>) -> Value {
    v.map_or(Value::Null, s)
}

fn int(v: i64) -> Value {
    Value::Int(v)
}

fn first(r: &relate::QueryResult) -> Option<Json> {
    rows(r).into_iter().next()
}

fn text(row: &Json, k: &str) -> String {
    row[k].as_str().unwrap_or_default().to_string()
}

fn opt_text(row: &Json, k: &str) -> Option<String> {
    row[k].as_str().map(str::to_string)
}

fn num(row: &Json, k: &str) -> i64 {
    row[k].as_i64().unwrap_or(0)
}

/// A client the authorization server knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    pub id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    /// `dcr` (Dynamic Client Registration) or `cimd` (Client ID Metadata Document).
    pub kind: String,
}

/// What a code was issued for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeGrant {
    pub client: String,
    pub redirect_uri: String,
    /// The PKCE S256 challenge.
    pub challenge: String,
    /// The audience (the MCP endpoint's canonical URL).
    pub resource: String,
    pub scope: String,
    /// The store id (`gh-<id>`).
    pub account: String,
    /// The zone chosen at sign-in, for a store created by this account's first call.
    pub tz: Option<String>,
}

/// What a live session belongs to: `(account, login, stored profile name)`.
pub type SessionInfo = (String, Option<String>, Option<String>);

/// What an access token grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    pub account: String,
    pub login: Option<String>,
    pub grant: String,
    pub client: String,
    pub resource: String,
    pub scope: String,
    pub tz: Option<String>,
    pub expires_s: i64,
}

/// A token response's secrets.
#[derive(Debug, Clone)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires_in: i64,
    pub scope: String,
}

/// Token lifetimes, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenTtl {
    pub access: i64,
    pub refresh: i64,
    /// A family's absolute lifetime: no refresh token outlives it.
    pub grant: i64,
    /// The refresh grace window ([`AuthStore::refresh`]); 0 turns it off.
    pub grace: i64,
    /// Live token families one account may hold; a new one revokes the oldest past it (0: no
    /// cap).
    pub max_grants: usize,
}

/// A refused code or refresh-token redemption (`invalid_grant`). The reason is for the log and
/// the `error_description`.
#[derive(Debug, thiserror::Error)]
pub enum GrantError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Store(#[from] Error),
}

/// The checks a code redemption makes, inside the transaction that consumes the code.
pub struct Redeem<'a> {
    pub client: &'a str,
    pub redirect_uri: &'a str,
    pub verifier: &'a str,
    /// The token request's `resource`, if it sent one.
    pub resource: Option<&'a str>,
}

/// The outcome of [`AuthStore::check_email_code`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailCheck {
    /// The code matched: it is used up.
    Ok,
    /// A wrong code; this many attempts are left.
    Wrong { left: i64 },
    /// The last attempt was wrong, or none were left: the code is gone.
    Burned,
    /// Past its lifetime: the code is gone.
    Expired,
    /// No code is pending for this flow (none asked for, or already used, burned or expired).
    NoCode,
}

/// Counts of what [`AuthStore::cleanup`] removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub codes: i64,
    pub access: i64,
    pub refresh: i64,
    pub grants: i64,
    pub sessions: i64,
    pub clients: i64,
    pub email_codes: i64,
}

/// The open auth store.
pub struct AuthStore {
    db: Database,
    path: PathBuf,
    writes: Mutex<()>,
    /// The last creation sequence number handed out ([`AuthStore::next_seq`]).
    seq: std::sync::atomic::AtomicI64,
}

impl AuthStore {
    /// A creation sequence number: wall-clock nanoseconds, made strictly increasing within the
    /// process (the larger of the last number plus one and the clock), so clients, grants and
    /// sessions created in the same second still sort in creation order (the caps evict the
    /// oldest). The order is only as good as the clock: `created_s` sorts first and also comes
    /// from it, so a clock stepped backwards (across a restart, for `seq`) can make a cap evict
    /// an entry made just after the step instead of an older one. Nothing beyond the cap's one
    /// eviction is lost, and the order is right again once the clock passes the old times.
    fn next_seq(&self) -> i64 {
        use std::sync::atomic::Ordering;
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
        let mut last = self.seq.load(Ordering::SeqCst);
        loop {
            let next = wall.max(last + 1);
            match self
                .seq
                .compare_exchange(last, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return next,
                Err(seen) => last = seen,
            }
        }
    }

    /// Opens (or creates) the auth store at `path` (its directory is created) and applies the
    /// schema. Fails if the file was written by another auth schema version.
    pub fn open(path: impl AsRef<Path>, now_s: i64) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| Error::Io {
                path: dir.display().to_string(),
                source,
            })?;
        }
        let db = Database::open(path.to_string_lossy().as_ref())?;
        let mut conn = db.connect()?;
        for q in SCHEMA {
            q.run(&mut conn, Params::new())?;
        }
        let r = AUTH_META_INIT.run(
            &mut conn,
            p([
                ("schema_version", int(AUTH_SCHEMA_VERSION)),
                ("now_s", int(now_s)),
            ]),
        )?;
        let stored = first(&r).map_or(0, |row| num(&row, "schema_version"));
        if stored != AUTH_SCHEMA_VERSION {
            return Err(Error::SchemaVersion {
                stored,
                supported: AUTH_SCHEMA_VERSION,
            });
        }
        drop(conn);
        Ok(Self {
            db,
            path,
            writes: Mutex::new(()),
            seq: std::sync::atomic::AtomicI64::new(0),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes any pending changes to the file.
    pub fn checkpoint(&self) -> Result<()> {
        Ok(self.db.checkpoint_if_pending()?)
    }

    pub(crate) fn snapshot_copy_cancellable(
        &self,
        out: &mut std::fs::File,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        let _guard = loop {
            if stop.is_cancelled() {
                return Err(Error::Io {
                    path: self.path.display().to_string(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "snapshot cancelled",
                    ),
                });
            }
            match self.writes.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(25))
                }
            }
        };
        self.db.checkpoint()?;
        let mut source = std::fs::File::open(&self.path).map_err(|source| Error::Io {
            path: self.path.display().to_string(),
            source,
        })?;
        let mut buf = [0u8; 65536];
        loop {
            if stop.is_cancelled() {
                return Err(Error::Io {
                    path: self.path.display().to_string(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "snapshot cancelled",
                    ),
                });
            }
            let n = std::io::Read::read(&mut source, &mut buf).map_err(|source| Error::Io {
                path: self.path.display().to_string(),
                source,
            })?;
            if n == 0 {
                break;
            }
            std::io::Write::write_all(out, &buf[..n]).map_err(|source| Error::Io {
                path: "snapshot staging".into(),
                source,
            })?;
        }
        Ok(())
    }

    fn read<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.db.connect()?;
        f(&mut conn)
    }

    /// Runs `f` in one transaction, serialised with every other write of this store, retrying a
    /// Relate conflict on a fresh transaction. `f` may run more than once.
    fn write<T, E: From<Error>>(
        &self,
        mut f: impl FnMut(&mut Connection) -> std::result::Result<T, E>,
        is_conflict: impl Fn(&E) -> bool,
    ) -> std::result::Result<T, E> {
        let _guard = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let mut conn = self.db.connect().map_err(|e| E::from(Error::from(e)))?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            conn.begin().map_err(|e| E::from(Error::from(e)))?;
            let result = f(&mut conn).and_then(|v| {
                conn.commit()
                    .map(|_| v)
                    .map_err(|e| E::from(Error::from(e)))
            });
            match result {
                Ok(v) => return Ok(v),
                Err(e) => {
                    if conn.in_transaction() {
                        let _ = conn.rollback();
                    }
                    if attempt >= WRITE_ATTEMPTS || !is_conflict(&e) {
                        return Err(e);
                    }
                    crate::graph::conflict_backoff(attempt);
                }
            }
        }
    }

    fn write_plain<T>(&self, f: impl FnMut(&mut Connection) -> Result<T>) -> Result<T> {
        self.write(f, |e: &Error| {
            matches!(e, Error::Relate(relate::Error::Conflict))
        })
    }

    // Accounts and clients -------------------------------------------------------------------

    /// Records a sign-in: the account (created on first sign-in), its current login and its
    /// sanitised GitHub profile name (`None` when GitHub reports none, or for an account
    /// created before names were stored — display then falls back to the login). Both are
    /// labels only, refreshed on every sign-in.
    pub fn upsert_account(
        &self,
        account: &str,
        github_id: u64,
        login: &str,
        name: Option<&str>,
        now_s: i64,
    ) -> Result<()> {
        let github_id = i64::try_from(github_id).map_err(|_| Error::BadValue {
            field: "github_id",
            value: github_id.to_string(),
        })?;
        self.write_plain(|conn| {
            AUTH_ACCOUNT_UPSERT.run(
                conn,
                p([
                    ("account", s(account)),
                    ("github_id", int(github_id)),
                    ("login", s(login)),
                    ("name", opt(name)),
                    ("now_s", int(now_s)),
                ]),
            )?;
            Ok(())
        })
    }

    /// Records a completed email sign-in: the account `em-<hash>` (created on the first one) and
    /// its address, kept so a deletion confirmation can be sent to it.
    pub fn upsert_email_account(&self, account: &str, email: &str, now_s: i64) -> Result<()> {
        self.write_plain(|conn| {
            AUTH_EMAIL_ACCOUNT_UPSERT.run(
                conn,
                p([
                    ("account", s(account)),
                    ("email", s(email)),
                    ("now_s", int(now_s)),
                ]),
            )?;
            Ok(())
        })
    }

    /// Whether an authenticated account record remains in the store. Account deletion removes
    /// credentials and the Account node in one transaction, so `false` confirms revocation.
    pub(crate) fn account_exists(&self, account: &str) -> Result<bool> {
        self.read(|conn| {
            let result = AUTH_ACCOUNT_EXISTS.run(conn, p([("account", s(account))]))?;
            Ok(first(&result).is_some_and(|row| num(&row, "count") != 0))
        })
    }

    /// Atomically removes account credentials, sessions and pending sign-in codes.
    /// The caller must exclude concurrent sign-ins and requests for this account before calling.
    pub fn delete_account(&self, account: &str) -> Result<Vec<String>> {
        self.write_plain(|conn| {
            let sessions = AUTH_ACCOUNT_SESSION_LIST.run(conn, p([("account", s(account))]))?;
            let hashes: Vec<String> = rows(&sessions)
                .iter()
                .map(|row| text(row, "hash"))
                .collect();
            let grants = AUTH_ACCOUNT_GRANT_LIST.run(conn, p([("account", s(account))]))?;
            for row in rows(&grants) {
                revoke_grant(conn, &text(&row, "grant"))?;
            }
            for h in &hashes {
                AUTH_SESSION_DELETE.run(conn, p([("hash", s(h))]))?;
            }
            AUTH_ACCOUNT_DELETE_CODES.run(conn, p([("account", s(account))]))?;
            AUTH_ACCOUNT_DELETE_EMAIL_CODES.run(conn, p([("account", s(account))]))?;
            AUTH_ACCOUNT_DELETE.run(conn, p([("account", s(account))]))?;
            Ok(hashes)
        })
    }

    // Email codes ----------------------------------------------------------------------------

    /// Stores the pending code of the flow whose cookie hashes to `flow`, for `account`,
    /// replacing the flow's earlier code and its attempts. Other flows' codes, for the same
    /// address or not, are never touched.
    pub fn put_email_code(
        &self,
        flow: &str,
        account: &str,
        code_hash: &str,
        expires_s: i64,
        now_s: i64,
    ) -> Result<()> {
        self.write_plain(|conn| {
            AUTH_EMAIL_CODE_PUT.run(
                conn,
                p([
                    ("flow", s(flow)),
                    ("account", s(account)),
                    ("hash", s(code_hash)),
                    ("expires_s", int(expires_s)),
                    ("now_s", int(now_s)),
                ]),
            )?;
            Ok(())
        })
    }

    /// Checks the code of the flow whose cookie hashes to `flow`, in one transaction: a match
    /// for `account` within its lifetime and its attempts is used up (single use); a wrong
    /// guess counts one attempt, and the last one burns the code. Only this flow's row is read
    /// or written. Hashes are compared in constant time.
    pub fn check_email_code(
        &self,
        flow: &str,
        account: &str,
        code_hash: &str,
        max_attempts: i64,
        now_s: i64,
    ) -> Result<EmailCheck> {
        self.write_plain(|conn| {
            let r = AUTH_EMAIL_CODE_READ.run(conn, p([("flow", s(flow))]))?;
            let Some(row) = first(&r) else {
                return Ok(EmailCheck::NoCode);
            };
            let gone = |conn: &mut Connection| -> Result<()> {
                AUTH_EMAIL_CODE_DELETE.run(conn, p([("flow", s(flow))]))?;
                Ok(())
            };
            if num(&row, "expires_s") <= now_s {
                gone(conn)?;
                return Ok(EmailCheck::Expired);
            }
            if num(&row, "attempts") >= max_attempts {
                gone(conn)?;
                return Ok(EmailCheck::Burned);
            }
            if ct_eq(&text(&row, "account"), account) && ct_eq(&text(&row, "hash"), code_hash) {
                gone(conn)?;
                return Ok(EmailCheck::Ok);
            }
            let attempts = match AUTH_EMAIL_CODE_ATTEMPT.run(
                conn,
                p([("flow", s(flow)), ("max_attempts", int(max_attempts))]),
            ) {
                Ok(r) => first(&r).map_or(max_attempts, |row| num(&row, "attempts")),
                Err(Error::NotApplied { .. }) => max_attempts,
                Err(e) => return Err(e),
            };
            if attempts >= max_attempts {
                gone(conn)?;
                return Ok(EmailCheck::Burned);
            }
            Ok(EmailCheck::Wrong {
                left: max_attempts - attempts,
            })
        })
    }

    /// Stores a client registered by DCR. At most `max_unused` registered clients hold no
    /// grant: past that, the oldest of them are removed first. Returns how many were.
    pub fn create_client(&self, client: &ClientInfo, now_s: i64, max_unused: usize) -> Result<i64> {
        self.write_plain(|conn| {
            let unused = rows(&AUTH_CLIENT_UNUSED_LIST.run(conn, Params::new())?);
            let mut evicted = 0;
            if unused.len() >= max_unused.max(1) {
                let extra = unused.len() + 1 - max_unused.max(1);
                for row in unused.iter().take(extra) {
                    let r =
                        AUTH_CLIENT_DELETE_UNUSED.run(conn, p([("id", s(&text(row, "id")))]))?;
                    evicted += first(&r).map_or(0, |row| num(&row, "deleted"));
                }
            }
            let mut params = client_params(client, now_s);
            params.insert("seq".into(), int(self.next_seq()));
            AUTH_CLIENT_CREATE.run(conn, params)?;
            Ok(evicted)
        })
    }

    /// Creates or refreshes a client known by its metadata document.
    pub fn upsert_client(&self, client: &ClientInfo, now_s: i64) -> Result<()> {
        self.write_plain(|conn| {
            AUTH_CLIENT_UPSERT.run(conn, client_params(client, now_s))?;
            Ok(())
        })
    }

    pub fn client(&self, id: &str) -> Result<Option<ClientInfo>> {
        self.read(|conn| {
            let r = AUTH_CLIENT_READ.run(conn, p([("id", s(id))]))?;
            Ok(first(&r).map(|row| ClientInfo {
                id: text(&row, "id"),
                name: text(&row, "name"),
                redirect_uris: row["redirect_uris"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                kind: text(&row, "kind"),
            }))
        })
    }

    // Codes ----------------------------------------------------------------------------------

    /// Issues a code for `grant`; returns the code (only its hash is stored).
    pub fn create_code(&self, grant: &CodeGrant, expires_s: i64) -> Result<String> {
        let code = random_token(CODE_PREFIX);
        let h = hash(&code);
        self.write_plain(|conn| {
            AUTH_CODE_CREATE.run(
                conn,
                p([
                    ("hash", s(&h)),
                    ("client", s(&grant.client)),
                    ("redirect_uri", s(&grant.redirect_uri)),
                    ("challenge", s(&grant.challenge)),
                    ("resource", s(&grant.resource)),
                    ("scope", s(&grant.scope)),
                    ("account", s(&grant.account)),
                    ("tz", opt(grant.tz.as_deref())),
                    ("expires_s", int(expires_s)),
                ]),
            )?;
            Ok(())
        })?;
        Ok(code)
    }

    /// Redeems a code (authorization code grant): in one transaction, checks it and consumes
    /// it, then creates its token family. A code is consumed by the first attempt whatever the
    /// outcome (a wrong verifier burns it), and a second attempt on a code that produced tokens
    /// revokes that family (OAuth 2.1 section 4.1.3).
    pub fn redeem_code(
        &self,
        code: &str,
        check: &Redeem<'_>,
        ttl: TokenTtl,
        now_s: i64,
    ) -> std::result::Result<Tokens, GrantError> {
        let h = hash(code);
        let grant_id = random_token("g_");
        self.write(
            |conn| {
                let r = AUTH_CODE_READ.run(conn, p([("hash", s(&h))]))?;
                let Some(row) = first(&r) else {
                    return Err(GrantError::Invalid("unknown authorization code"));
                };
                if !ct_eq(&text(&row, "hash"), &h) {
                    return Err(GrantError::Invalid("unknown authorization code"));
                }
                if row["used"].as_bool() != Some(false) {
                    if let Some(g) = opt_text(&row, "grant") {
                        revoke_grant(conn, &g)?;
                        // Commit the revocation, then refuse.
                        return Ok(Err("authorization code reused; its tokens are revoked"));
                    }
                    return Err(GrantError::Invalid("authorization code already used"));
                }
                let expired = num(&row, "expires_s") <= now_s;
                let issued = CodeGrant {
                    client: text(&row, "client"),
                    redirect_uri: text(&row, "redirect_uri"),
                    challenge: text(&row, "challenge"),
                    resource: text(&row, "resource"),
                    scope: text(&row, "scope"),
                    account: text(&row, "account"),
                    tz: opt_text(&row, "tz"),
                };
                let refusal = if expired {
                    Some("authorization code expired")
                } else if !ct_eq(&issued.client, check.client) {
                    Some("the code was issued to another client")
                } else if issued.redirect_uri != check.redirect_uri {
                    Some("redirect_uri does not match the authorization request")
                } else if !ct_eq(&s256(check.verifier), &issued.challenge) {
                    Some("PKCE verification failed")
                } else if check.resource.is_some_and(|r| r != issued.resource) {
                    Some("resource does not match the authorization request")
                } else {
                    None
                };
                if let Some(why) = refusal {
                    // Burn the code: an intercepted code gets one guess.
                    AUTH_CODE_CONSUME.run(conn, p([("hash", s(&h)), ("grant", Value::Null)]))?;
                    return Ok(Err(why));
                }
                AUTH_CODE_CONSUME.run(conn, p([("hash", s(&h)), ("grant", s(&grant_id))]))?;
                create_grant(conn, &grant_id, &issued, ttl, now_s, self.next_seq())?;
                if ttl.max_grants > 0 {
                    let r =
                        AUTH_ACCOUNT_GRANT_LIST.run(conn, p([("account", s(&issued.account))]))?;
                    for row in rows(&r)
                        .iter()
                        .filter(|row| text(row, "grant") != grant_id)
                        .skip(ttl.max_grants - 1)
                    {
                        revoke_grant(conn, &text(row, "grant"))?;
                    }
                }
                let tokens = issue_tokens(
                    conn,
                    &grant_id,
                    &issued.scope,
                    ttl,
                    now_s,
                    now_s + ttl.grant,
                )?;
                Ok(Ok(tokens))
            },
            |e| matches!(e, GrantError::Store(Error::Relate(relate::Error::Conflict))),
        )?
        .map_err(GrantError::Invalid)
    }

    // Tokens ---------------------------------------------------------------------------------

    /// Rotates a refresh token: in one transaction, consumes it and issues a new access and
    /// refresh token in the same family. Presenting a used refresh token revokes the family
    /// (reuse means it was copied), except inside its grace window: within `ttl.grace` seconds
    /// of its rotation, by the same client, it rotates again (at most three times), so a lost
    /// response or two refreshes at once do not sign the student out. Each such rotation starts
    /// a branch of the same family; revoking the family ends them all.
    pub fn refresh(
        &self,
        refresh: &str,
        client: &str,
        resource: Option<&str>,
        ttl: TokenTtl,
        now_s: i64,
    ) -> std::result::Result<Tokens, GrantError> {
        let h = hash(refresh);
        self.write(
            |conn| {
                let r = AUTH_REFRESH_READ.run(conn, p([("hash", s(&h))]))?;
                let Some(row) = first(&r) else {
                    return Err(GrantError::Invalid("unknown refresh token"));
                };
                if !ct_eq(&text(&row, "hash"), &h) {
                    return Err(GrantError::Invalid("unknown refresh token"));
                }
                let grant = text(&row, "grant");
                let live = num(&row, "expires_s") > now_s && num(&row, "grant_expires_s") > now_s;
                let same_client = ct_eq(&text(&row, "client"), client);
                if row["used"].as_bool() != Some(false) {
                    // Zero rows from the guarded write (outside the window, or past the
                    // count) is `NotApplied`: not graced.
                    let graced = live
                        && same_client
                        && ttl.grace > 0
                        && match AUTH_REFRESH_GRACE.run(
                            conn,
                            p([
                                ("hash", s(&h)),
                                ("cutoff_s", int(now_s - ttl.grace)),
                                ("max_grace", int(MAX_GRACE)),
                            ]),
                        ) {
                            Ok(rows) => first(&rows).is_some(),
                            Err(Error::NotApplied { .. }) => false,
                            Err(e) => return Err(e.into()),
                        };
                    if !graced {
                        revoke_grant(conn, &grant)?;
                        return Ok(Err("refresh token reused; its token family is revoked"));
                    }
                } else {
                    if !live {
                        return Err(GrantError::Invalid("refresh token expired"));
                    }
                    if !same_client {
                        return Err(GrantError::Invalid(
                            "the refresh token was issued to another client",
                        ));
                    }
                }
                if resource.is_some_and(|r| r != text(&row, "resource")) {
                    return Err(GrantError::Invalid("resource does not match the grant"));
                }
                if row["used"].as_bool() == Some(false) {
                    AUTH_REFRESH_CONSUME.run(conn, p([("hash", s(&h)), ("now_s", int(now_s))]))?;
                }
                let scope = text(&row, "scope");
                let tokens = issue_tokens(
                    conn,
                    &grant,
                    &scope,
                    ttl,
                    now_s,
                    num(&row, "grant_expires_s"),
                )?;
                Ok(Ok(tokens))
            },
            |e| matches!(e, GrantError::Store(Error::Relate(relate::Error::Conflict))),
        )?
        .map_err(GrantError::Invalid)
    }

    /// What an access token grants, if it exists and has not expired.
    pub fn access(&self, token: &str, now_s: i64) -> Result<Option<TokenInfo>> {
        let h = hash(token);
        self.read(|conn| {
            let r = AUTH_ACCESS_READ.run(conn, p([("hash", s(&h))]))?;
            let Some(row) = first(&r) else {
                return Ok(None);
            };
            if !ct_eq(&text(&row, "hash"), &h) {
                return Ok(None);
            }
            let expires_s = num(&row, "expires_s");
            if expires_s <= now_s || num(&row, "grant_expires_s") <= now_s {
                return Ok(None);
            }
            Ok(Some(TokenInfo {
                account: text(&row, "account"),
                login: opt_text(&row, "login"),
                grant: text(&row, "grant"),
                client: text(&row, "client"),
                resource: text(&row, "resource"),
                scope: text(&row, "scope"),
                tz: opt_text(&row, "tz"),
                expires_s,
            }))
        })
    }

    /// Revokes the family of an access or refresh token (RFC 7009). With `client`, only a
    /// token issued to that client. Returns whether a family was revoked.
    pub fn revoke(&self, token: &str, client: Option<&str>) -> Result<bool> {
        let h = hash(token);
        self.write_plain(|conn| {
            let r = AUTH_TOKEN_GRANT.run(conn, p([("hash", s(&h))]))?;
            let Some(row) = first(&r) else {
                return Ok(false);
            };
            if client.is_some_and(|c| !ct_eq(&text(&row, "client"), c)) {
                return Ok(false);
            }
            revoke_grant(conn, &text(&row, "grant"))?;
            Ok(true)
        })
    }

    // Sessions -------------------------------------------------------------------------------

    /// Starts a dashboard session for `account`; returns the cookie value and the hashes of
    /// the account's oldest sessions it ended to stay within `max_sessions` (0: no cap).
    pub fn create_session(
        &self,
        account: &str,
        expires_s: i64,
        now_s: i64,
        max_sessions: usize,
    ) -> Result<(String, Vec<String>)> {
        let value = random_token(SESSION_PREFIX);
        let h = hash(&value);
        let seq = self.next_seq();
        let ended = self.write_plain(|conn| {
            AUTH_SESSION_CREATE.run(
                conn,
                p([
                    ("account", s(account)),
                    ("hash", s(&h)),
                    ("now_s", int(now_s)),
                    ("seq", int(seq)),
                    ("expires_s", int(expires_s)),
                ]),
            )?;
            let mut ended = Vec::new();
            if max_sessions > 0 {
                let r = AUTH_ACCOUNT_SESSION_LIST.run(conn, p([("account", s(account))]))?;
                for row in rows(&r)
                    .iter()
                    .filter(|row| text(row, "hash") != h)
                    .skip(max_sessions - 1)
                {
                    let old = text(row, "hash");
                    AUTH_SESSION_DELETE.run(conn, p([("hash", s(&old))]))?;
                    ended.push(old);
                }
            }
            Ok(ended)
        })?;
        Ok((value, ended))
    }

    /// The account, login and stored profile name of a live session (the name is `None` for an
    /// email account, a GitHub account whose profile has no name, and an account created
    /// before names were stored).
    pub fn session(&self, value: &str, now_s: i64) -> Result<Option<SessionInfo>> {
        let h = hash(value);
        self.read(|conn| {
            let r = AUTH_SESSION_READ.run(conn, p([("hash", s(&h))]))?;
            Ok(first(&r).and_then(|row| {
                (num(&row, "expires_s") > now_s).then(|| {
                    (
                        text(&row, "account"),
                        opt_text(&row, "login"),
                        opt_text(&row, "name"),
                    )
                })
            }))
        })
    }

    /// Whether the session whose cookie hashes to `hash` is still live.
    pub fn session_live_by_hash(&self, hash: &str, now_s: i64) -> Result<bool> {
        self.read(|conn| {
            let r = AUTH_SESSION_READ.run(conn, p([("hash", s(hash))]))?;
            Ok(first(&r).is_some_and(|row| num(&row, "expires_s") > now_s))
        })
    }

    pub fn delete_session(&self, value: &str) -> Result<()> {
        let h = hash(value);
        self.write_plain(|conn| {
            AUTH_SESSION_DELETE.run(conn, p([("hash", s(&h))]))?;
            Ok(())
        })
    }

    // Cleanup --------------------------------------------------------------------------------

    /// Removes what has expired: codes (an hour after expiry), access and refresh tokens, grants
    /// past their lifetime or with no refresh token left, sessions, and registered clients that
    /// hold no grant `unused_client_s` after registration.
    pub fn cleanup(&self, now_s: i64, unused_client_s: i64) -> Result<Cleaned> {
        self.write_plain(|conn| {
            let n = |conn: &mut Connection, q: &Query, params: Params| -> Result<i64> {
                let r = q.run(conn, params)?;
                Ok(first(&r).map_or(0, |row| num(&row, "deleted")))
            };
            let now = || p([("now_s", int(now_s))]);
            let mut c = Cleaned {
                codes: n(
                    conn,
                    &AUTH_CLEANUP_CODES,
                    p([("cutoff_s", int(now_s - CODE_KEEP_S))]),
                )?,
                refresh: n(conn, &AUTH_CLEANUP_REFRESH, now())?,
                access: n(conn, &AUTH_CLEANUP_ACCESS, now())?,
                sessions: n(conn, &AUTH_CLEANUP_SESSIONS, now())?,
                ..Cleaned::default()
            };
            let r = AUTH_CLEANUP_GRANT_LIST.run(conn, now())?;
            for row in rows(&r) {
                c.access += revoke_grant(conn, &text(&row, "grant"))?;
                c.grants += 1;
            }
            c.clients = n(
                conn,
                &AUTH_CLEANUP_CLIENTS,
                p([("cutoff_s", int(now_s - unused_client_s))]),
            )?;
            c.email_codes = n(conn, &AUTH_CLEANUP_EMAIL_CODES, now())?;
            Ok(c)
        })
    }
}

fn client_params(client: &ClientInfo, now_s: i64) -> Params {
    p([
        ("id", s(&client.id)),
        ("name", s(&client.name)),
        (
            "redirect_uris",
            crate::queries::str_list(client.redirect_uris.iter().map(String::as_str)),
        ),
        ("kind", s(&client.kind)),
        ("now_s", int(now_s)),
    ])
}

fn create_grant(
    conn: &mut Connection,
    id: &str,
    g: &CodeGrant,
    ttl: TokenTtl,
    now_s: i64,
    seq: i64,
) -> Result<()> {
    AUTH_GRANT_CREATE.run(
        conn,
        p([
            ("account", s(&g.account)),
            ("id", s(id)),
            ("client", s(&g.client)),
            ("resource", s(&g.resource)),
            ("scope", s(&g.scope)),
            ("tz", opt(g.tz.as_deref())),
            ("now_s", int(now_s)),
            ("seq", int(seq)),
            ("expires_s", int(now_s + ttl.grant)),
        ]),
    )?;
    Ok(())
}

fn issue_tokens(
    conn: &mut Connection,
    grant: &str,
    scope: &str,
    ttl: TokenTtl,
    now_s: i64,
    grant_expires_s: i64,
) -> Result<Tokens> {
    let access = random_token(ACCESS_PREFIX);
    let refresh = random_token(REFRESH_PREFIX);
    let access_expires = (now_s + ttl.access).min(grant_expires_s);
    AUTH_ACCESS_CREATE.run(
        conn,
        p([
            ("grant", s(grant)),
            ("hash", s(&hash(&access))),
            ("now_s", int(now_s)),
            ("expires_s", int(access_expires)),
        ]),
    )?;
    AUTH_REFRESH_CREATE.run(
        conn,
        p([
            ("grant", s(grant)),
            ("hash", s(&hash(&refresh))),
            ("now_s", int(now_s)),
            ("expires_s", int((now_s + ttl.refresh).min(grant_expires_s))),
        ]),
    )?;
    Ok(Tokens {
        access,
        refresh,
        expires_in: access_expires - now_s,
        scope: scope.to_string(),
    })
}

/// Deletes a grant and every token it issued; returns the number of tokens deleted.
fn revoke_grant(conn: &mut Connection, grant: &str) -> Result<i64> {
    let r = AUTH_GRANT_REVOKE_TOKENS.run(conn, p([("grant", s(grant))]))?;
    let n = first(&r).map_or(0, |row| num(&row, "deleted"));
    AUTH_GRANT_DELETE.run(conn, p([("grant", s(grant))]))?;
    Ok(n)
}
