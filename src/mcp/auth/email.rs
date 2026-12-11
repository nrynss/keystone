//! Email as the second upstream sign-in, next to GitHub: Keystone emails a 6-digit one-time
//! code through Resend, and the student types it into the page of the same sign-in flow.
//!
//! * **The leg.** `/oauth/authorize` and `/auth/login` start a flow as before; when email
//!   sign-in is configured, they show a choice page (*Continue with GitHub* or *Email me a
//!   code*) instead of going straight to GitHub. `POST /auth/email` sends a code, `POST
//!   /auth/email/verify` checks it. Both need the flow's `__Host-` cookie, its CSRF token and
//!   (when the browser sends one) this server's own `Origin`. A correct code leads to the same
//!   consent page as GitHub (MCP) or straight to a dashboard session; nothing after that differs.
//! * **Codes.** 6 digits, 10 minutes, single use, at most 5 attempts (then burned). A pending
//!   code belongs to **one flow** (keyed by a hash of the flow's cookie): a new code replaces
//!   that flow's old one, and no flow can replace, guess at or burn another's. Only a hash is
//!   stored (in `auth.rl`), a hash of the code *and the flow's cookie*, so a copy of the store
//!   cannot be brute-forced over the million codes. Compared in constant time.
//! * **Identity.** The address is normalised (trimmed, NFC, domain part lower-cased; that is
//!   where the email goes) and compared wholly lower-cased ([`canonical`]): the account is
//!   `em-<first 32 hex digits of SHA-256 of the lower-cased address>`. The address is stored
//!   on the account once a sign-in completes (for a deletion confirmation, T7.4). An email
//!   account is never linked to a GitHub account.
//! * **Not telling.** Every accepted request writes the flow's pending code (a random,
//!   unmatchable hash when no email goes out) and gets the same page, whether the address has
//!   an account, is on the allowlist or has hit its own send limit; every wrong code gets the
//!   same refusal and costs the same attempt. The email goes out in the background, so the
//!   response time does not depend on Resend either.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use super::github::Secret;
use super::store::EmailCheck;
use super::{Auth, ClientKey, FLOW_COOKIE, Flow, FlowKind, Identity, cookie, ct_eq, hash, pages};

/// Resend's API key, from the environment.
pub const ENV_API_KEY: &str = "KEYSTONE_RESEND_API_KEY";
/// A file holding Resend's API key (a container secret).
pub const ENV_API_KEY_FILE: &str = "KEYSTONE_RESEND_API_KEY_FILE";
/// Resend's API.
pub const RESEND_API: &str = "https://api.resend.com";

/// The prefix of an email account's store id.
pub const ACCOUNT_PREFIX: &str = "em-";

/// Longest address accepted (RFC 5321's path limit).
const MAX_ADDRESS: usize = 254;

/// Timeout for the request to Resend (it runs in the background).
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// Email sign-in through Resend: the API key (from the environment or a file, never the
/// repository), the sender, and the API's base URL (tests point it at a fake Resend).
#[derive(Clone, PartialEq, Eq)]
pub struct EmailConfig {
    pub api_key: Secret,
    /// The sender, such as `Keystone <sign-in@mail.nryn.dev>`; its domain must be verified in
    /// Resend.
    pub from: String,
    /// Default [`RESEND_API`].
    pub api_base: String,
}

impl fmt::Debug for EmailConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmailConfig")
            .field("api_key", &self.api_key)
            .field("from", &self.from)
            .field("api_base", &self.api_base)
            .finish()
    }
}

impl EmailConfig {
    /// From `KEYSTONE_RESEND_API_KEY` or `KEYSTONE_RESEND_API_KEY_FILE` and `--email-from`.
    /// `Ok(None)` when neither is set (email sign-in off); an error when only one is.
    pub fn from_env(
        get: impl Fn(&str) -> Option<String>,
        from: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let key = match get(ENV_API_KEY_FILE).filter(|v| !v.trim().is_empty()) {
            Some(path) => Some(
                std::fs::read_to_string(path.trim())
                    .map_err(|e| format!("cannot read the Resend API key file {path}: {e}"))?
                    .trim()
                    .to_string(),
            ),
            None => get(ENV_API_KEY).map(|s| s.trim().to_string()),
        }
        .filter(|k| !k.is_empty());
        let from = from.map(str::trim).filter(|f| !f.is_empty());
        match (key, from) {
            (None, None) => Ok(None),
            (Some(key), Some(from)) => {
                check_from(from)?;
                Ok(Some(Self {
                    api_key: Secret::new(key),
                    from: from.to_string(),
                    api_base: RESEND_API.into(),
                }))
            }
            (Some(_), None) => Err(format!(
                "{ENV_API_KEY} (or {ENV_API_KEY_FILE}) is set but --email-from is not: email \
                 sign-in needs both"
            )),
            (None, Some(_)) => Err(format!(
                "--email-from is set but {ENV_API_KEY} (or {ENV_API_KEY_FILE}) is not: email \
                 sign-in needs both"
            )),
        }
    }
}

/// A sender: an address, or `Name <address>`, on one line.
pub fn check_from(from: &str) -> Result<(), String> {
    let addr = match (from.rfind('<'), from.ends_with('>')) {
        (Some(i), true) => &from[i + 1..from.len() - 1],
        (None, false) => from,
        _ => {
            return Err(format!(
                "--email-from `{from}` is not an address or Name <address>"
            ));
        }
    };
    if from.chars().any(char::is_control) || normalize(addr).is_err() {
        return Err(format!(
            "--email-from `{from}` is not an address or Name <address>"
        ));
    }
    Ok(())
}

/// Unicode format characters (general category Cf): zero-width characters, bidi controls and
/// marks, invisible operators, tags. They change how an address displays without changing what
/// it looks like, so no address may carry one.
pub(crate) fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// The message for an international (non-ASCII) domain.
pub const ASCII_DOMAIN: &str = "write the address's domain in ASCII (for an international domain, \
     its xn-- form)";

/// Normalises an address as typed: trimmed, NFC, the domain part lower-cased. This is the
/// address a code is sent to. Refuses anything that is not one `local@domain` of reasonable
/// shape: no spaces, controls, Unicode format characters (zero-width, bidi) or address-list
/// punctuation; a domain of ASCII labels (letters, digits and inner hyphens, at most 63 each,
/// at least two labels). A non-ASCII domain is refused with [`ASCII_DOMAIN`] rather than
/// converted: its `xn--` form works everywhere.
pub fn normalize(raw: &str) -> Result<String, &'static str> {
    let s: String = raw.trim().nfc().collect();
    let bad = "enter an email address such as ann@school.edu";
    if s.is_empty() || s.len() > MAX_ADDRESS {
        return Err(bad);
    }
    let (local, domain) = s.rsplit_once('@').ok_or(bad)?;
    let forbidden = |c: char| {
        c.is_whitespace() || c.is_control() || is_format(c) || "<>()[]\\,;:\"@".contains(c)
    };
    if local.is_empty() || local.len() > 64 || local.chars().any(forbidden) {
        return Err(bad);
    }
    if !domain.is_ascii() {
        return Err(ASCII_DOMAIN);
    }
    let domain = domain.to_ascii_lowercase();
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if domain.len() > 253 || domain.split('.').count() < 2 || !domain.split('.').all(label_ok) {
        return Err(bad);
    }
    Ok(format!("{local}@{domain}"))
}

/// The form an address is compared in: the normalised address, wholly lower-cased. The
/// account id, the allowlist and the per-address send limit all use it, so `Ann@x.edu` and
/// `ann@x.edu` are one student with one send budget (stricter than "lower-case the domain only":
/// almost every mail server treats the local part without case). `+tags` are kept.
pub fn canonical(address: &str) -> String {
    address.to_lowercase()
}

/// The domain of a normalised address.
pub fn domain_of(address: &str) -> &str {
    address.rsplit_once('@').map_or("", |(_, d)| d)
}

/// The store id of a normalised address: `em-` and the first 128 bits of the SHA-256 of its
/// [`canonical`] (lower-cased) form, hex.
pub fn store_id(address: &str) -> String {
    let d = Sha256::digest(canonical(address).as_bytes());
    let hex: String = d[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{ACCOUNT_PREFIX}{hex}")
}

/// A fresh 6-digit code, uniform (rejection sampling over the random source).
pub fn new_code() -> String {
    loop {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).expect("the operating system's random source failed");
        let n = u32::from_le_bytes(b);
        // 4 294 000 000 is the largest multiple of 1 000 000 below 2^32.
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

/// What is stored for a code: SHA-256 over a label, the flow's cookie and the code.
fn code_hash(flow_id: &str, code: &str) -> String {
    hash(&format!("keystone-email-code\0{flow_id}\0{code}"))
}

/// The student who signed in by email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailUser {
    /// The normalised address.
    pub address: String,
}

impl EmailUser {
    pub fn store_id(&self) -> String {
        store_id(&self.address)
    }
}

// Resend --------------------------------------------------------------------------------------------

/// The Resend client: `POST {api_base}/emails` with a bearer key.
pub struct Resend {
    http: reqwest::Client,
    url: String,
    key: Secret,
    from: String,
}

impl Resend {
    pub fn new(cfg: &EmailConfig) -> Result<Self, String> {
        let base = url::Url::parse(&cfg.api_base)
            .map_err(|e| format!("bad Resend API URL `{}`: {e}", cfg.api_base))?;
        check_from(&cfg.from)?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(SEND_TIMEOUT)
            .user_agent(concat!("keystone/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(Self {
            http,
            url: format!("{}/emails", base.as_str().trim_end_matches('/')),
            key: cfg.api_key.clone(),
            from: cfg.from.clone(),
        })
    }

    /// Sends one sign-in code. The error never carries the key, the address or Resend's body.
    pub async fn send_code(
        &self,
        to: &str,
        code: &str,
        host: &str,
        minutes: i64,
    ) -> Result<(), String> {
        let (subject, text, html) = message(code, host, minutes);
        let res = self
            .http
            .post(&self.url)
            .bearer_auth(self.key.expose())
            .json(&serde_json::json!({
                "from": self.from,
                "to": [to],
                "subject": subject,
                "text": text,
                "html": html,
            }))
            .send()
            .await
            .map_err(|e| format!("the request to Resend failed: {}", e.without_url()))?;
        if !res.status().is_success() {
            return Err(format!("Resend returned {}", res.status()));
        }
        Ok(())
    }
}

/// The email: subject, plain text and a minimal HTML part. The code, its expiry and "ignore
/// it if you did not ask"; no links, images or tracking.
pub fn message(code: &str, host: &str, minutes: i64) -> (String, String, String) {
    let subject = format!("Your Keystone sign-in code: {code}");
    let text = format!(
        "Your Keystone sign-in code is {code}\n\n\
         Type it into the sign-in page on {host}. It expires in {minutes} minutes and works once.\n\n\
         If you did not ask for this code, ignore this email: nobody can sign in without it.\n"
    );
    let html = format!(
        "<!doctype html><html><body style=\"font-family:system-ui,sans-serif\">\
         <p>Your Keystone sign-in code is</p>\
         <p style=\"font-size:28px;font-weight:bold;letter-spacing:4px\">{code}</p>\
         <p>Type it into the sign-in page on {host}. It expires in {minutes} minutes and works \
         once.</p>\
         <p>If you did not ask for this code, ignore this email: nobody can sign in without it.</p>\
         </body></html>",
        code = pages::esc(code),
        host = pages::esc(host),
    );
    (subject, text, html)
}

// The daily cap -------------------------------------------------------------------------------------

/// Codes sent today (UTC days of the auth clock), server-wide. In memory: a restart starts the
/// count again.
#[derive(Debug, Default)]
pub struct DailyCount(std::sync::Mutex<(i64, usize)>);

impl DailyCount {
    /// Takes one from today's budget of `cap`.
    pub fn take(&self, now_s: i64, cap: usize) -> bool {
        let day = now_s.div_euclid(86_400);
        let mut g = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.0 != day {
            *g = (day, 0);
        }
        if g.1 >= cap {
            return false;
        }
        g.1 += 1;
        true
    }

    /// Whether today's budget of `cap` is used up (takes nothing).
    pub fn exhausted(&self, now_s: i64, cap: usize) -> bool {
        let g = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.0 == now_s.div_euclid(86_400) && g.1 >= cap
    }
}

// Routes --------------------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ChoiceForm {
    csrf: String,
}

#[derive(Deserialize)]
pub struct SendForm {
    csrf: String,
    email: String,
}

#[derive(Deserialize)]
pub struct VerifyForm {
    csrf: String,
    code: String,
}

/// The flow a sign-in form belongs to: the cookie's live flow, the right CSRF token, this
/// server's `Origin`, and nobody signed in on it yet.
fn form_flow(auth: &Auth, headers: &HeaderMap, csrf: &str) -> Result<(String, Flow), Response> {
    if !auth.settings.origin_allowed(headers) {
        return Err(pages::error(
            StatusCode::FORBIDDEN,
            "cross-site form submission refused",
        ));
    }
    let now = auth.now();
    let flow_id = cookie(headers, FLOW_COOKIE).unwrap_or_default();
    let Some(flow) = auth.flows.get(&flow_id, now) else {
        return Err(pages::error(
            StatusCode::BAD_REQUEST,
            "this sign-in was started in another browser or has expired; start again",
        ));
    };
    if !ct_eq(csrf, &flow.csrf) {
        return Err(pages::error(
            StatusCode::FORBIDDEN,
            "the sign-in form is stale; start again",
        ));
    }
    if flow.user.is_some() {
        return Err(pages::error(
            StatusCode::CONFLICT,
            "this sign-in is already past this step",
        ));
    }
    Ok((flow_id, flow))
}

/// `POST /auth/github`: the choice page's *Continue with GitHub*.
pub async fn choose_github(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    form: Result<axum::Form<ChoiceForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let Ok(axum::Form(form)) = form else {
        return pages::error(StatusCode::BAD_REQUEST, "malformed sign-in form");
    };
    let (flow_id, _) = match form_flow(&auth, &headers, &form.csrf) {
        Ok(f) => f,
        Err(res) => return res,
    };
    let Some(github) = &auth.github else {
        return pages::error(
            StatusCode::NOT_FOUND,
            "GitHub sign-in is not available here",
        );
    };
    let upstream_state = super::random_token("");
    let (url, verifier) = github.authorize_url(&upstream_state);
    let until = auth.now() + auth.settings.lifetimes.flow_pending;
    auth.flows.update(&flow_id, |f| {
        f.upstream_state = upstream_state;
        f.verifier = verifier;
        f.expires_s = until;
    });
    super::oauth::found(&url)
}

/// The one refusal for a code that is wrong, expired, used up or burned, whatever the address:
/// the same words and the same attempt counting for an address that got an email and one that
/// did not, so the code page never tells them apart.
pub const WRONG_CODE: &str = "that code is not right, has expired or has been used up; \
     check the email, or ask for a new code";

/// `POST /auth/email`: records a pending code for this flow and shows the code page. Only an
/// allowed address under its send limit gets an email; for any other, the flow's pending code
/// is a random hash that no code matches. Either way the same store write is made and the same
/// page shown, so neither the response nor its timing says which addresses exist or are
/// allowed.
pub async fn send(
    State(auth): State<Arc<Auth>>,
    Extension(client): Extension<ClientKey>,
    headers: HeaderMap,
    form: Result<axum::Form<SendForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let Ok(axum::Form(form)) = form else {
        return pages::error(StatusCode::BAD_REQUEST, "malformed sign-in form");
    };
    let (flow_id, flow) = match form_flow(&auth, &headers, &form.csrf) {
        Ok(f) => f,
        Err(res) => return res,
    };
    let Some(resend) = auth.resend.clone() else {
        return pages::error(StatusCode::NOT_FOUND, "email sign-in is not available here");
    };
    let address = match normalize(&form.email) {
        Ok(a) => a,
        Err(why) => {
            return pages::choose(
                &auth.settings,
                &flow.csrf,
                auth.github.is_some(),
                auth.github_origin(),
                Some(why),
                &form.email,
            );
        }
    };
    // Per address of the client, before anything else: this one does not depend on the email.
    if let Err(wait) = auth.email_ip_limit.check(client) {
        tracing::info!(client = %client.ip(), "email code refused: too many from this address");
        return pages::too_many(wait, "too many sign-in codes from your network");
    }
    // Per flow: a few codes per sign-in, then start again (says nothing about the address).
    let mut over = false;
    let per_flow = auth.limits.email_sends_per_flow;
    auth.flows.update(&flow_id, |f| {
        if f.email_sends >= per_flow {
            over = true;
        } else {
            f.email_sends += 1;
        }
    });
    if over {
        return pages::error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many codes for this sign-in; start again from the app",
        );
    }
    let account = store_id(&address);
    let now = auth.now();
    let minutes = auth.settings.lifetimes.email_code / 60;
    let daily_cap = auth.limits.email_sends_per_day;
    let used_up = || {
        tracing::warn!("email code not sent: the daily cap on sign-in emails is reached");
        pages::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "this server has sent all the sign-in emails it may send today; try again tomorrow \
             or sign in another way",
        )
    };
    // The daily cap answers every address alike (whether or not it would get an email), so
    // reaching it does not reveal the allowlist.
    if auth.email_daily.exhausted(now, daily_cap) {
        return used_up();
    }
    // Whether a code really goes out. Every `false` gets the same page as a `true`.
    let mut sends = auth.allows_email(&address);
    if sends && auth.email_address_limit.check(account.clone()).is_err() {
        tracing::info!(account = %account, "email code not sent: too many for this address");
        sends = false;
    }
    if sends && !auth.email_daily.take(now, daily_cap) {
        // Only when another request took the last one since the check above.
        return used_up();
    }
    let store = auth.store.clone();
    let admission_auth = auth.clone();
    let flows = auth.flows.clone();
    let admitted_flow = flow_id.clone();
    let expires = now + auth.settings.lifetimes.email_code;
    let (acc, flow_key) = (account.clone(), hash(&flow_id));
    let code = new_code();
    // A suppressed send stores a hash no code can match: the same write, the same row, the
    // same attempt counting at verify.
    let h = if sends {
        code_hash(&flow_id, &code)
    } else {
        hash(&super::random_token("unmatchable\0"))
    };
    match tokio::task::spawn_blocking(move || {
        let _admission = admission_auth.account_admission(&acc)?;
        if flows.get(&admitted_flow, now).is_none() {
            return Err(crate::Error::AccountDeleting);
        }
        store.put_email_code(&flow_key, &acc, &h, expires, now)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            tracing::error!(error = %e, "email code store failed");
            return pages::error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
        Err(e) => {
            tracing::error!(error = %e, "email code task failed");
            return pages::error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    }
    if sends {
        let to = address.clone();
        let host = auth.settings.host.clone();
        let account = account.clone();
        let auth = auth.clone();
        tokio::spawn(async move {
            match resend.send_code(&to, &code, &host, minutes).await {
                Ok(()) => tracing::info!(account = %account, "email sign-in code sent"),
                Err(e) => {
                    auth.email_send_failures
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tracing::warn!(account = %account, error = %e, "email sign-in code not sent")
                }
            }
        });
    } else {
        tracing::info!(account = %account, "email sign-in code not sent");
    }
    // The flow waits for the code as long as the code lives.
    let until = expires.max(flow.expires_s);
    let pending = address.clone();
    auth.flows.update(&flow_id, |f| {
        f.email = Some(pending);
        f.expires_s = until;
    });
    pages::code_entry(&auth.settings, &flow.csrf, &address, minutes, None)
}

/// `POST /auth/email/verify`: checks the code against this flow's pending code only. A correct
/// one signs the student in as `em-<hash>`; an MCP sign-in goes on to the consent page, a
/// dashboard one to its session. Every refusal is [`WRONG_CODE`] and costs one attempt.
pub async fn verify(
    State(auth): State<Arc<Auth>>,
    Extension(client): Extension<ClientKey>,
    headers: HeaderMap,
    form: Result<axum::Form<VerifyForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let Ok(axum::Form(form)) = form else {
        return pages::error(StatusCode::BAD_REQUEST, "malformed sign-in form");
    };
    let (flow_id, flow) = match form_flow(&auth, &headers, &form.csrf) {
        Ok(f) => f,
        Err(res) => return res,
    };
    let Some(address) = flow.email.clone() else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "no code was asked for in this sign-in",
        );
    };
    if let Err(wait) = auth.email_check_ip_limit.check(client) {
        return pages::too_many(wait, "too many code attempts from your network");
    }
    if let Err(wait) = auth.email_check_flow_limit.check(hash(&flow_id)) {
        return pages::too_many(wait, "too many code attempts for this sign-in");
    }
    let minutes = auth.settings.lifetimes.email_code / 60;
    // Spaces are ignored; anything else that is not the code is simply a wrong guess.
    let code: String = form
        .code
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(32)
        .collect();
    let account = store_id(&address);
    let now = auth.now();
    let store = auth.store.clone();
    let admission_auth = auth.clone();
    let flows = auth.flows.clone();
    let admitted_flow = flow_id.clone();
    let h = code_hash(&flow_id, &code);
    let (acc, flow_key) = (account.clone(), hash(&flow_id));
    let max = i64::try_from(auth.limits.email_code_attempts).unwrap_or(i64::MAX);
    let outcome = match tokio::task::spawn_blocking(move || {
        let _admission = admission_auth.account_admission(&acc)?;
        if flows.get(&admitted_flow, now).is_none() {
            return Err(crate::Error::AccountDeleting);
        }
        store.check_email_code(&flow_key, &acc, &h, max, now)
    })
    .await
    {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            tracing::error!(error = %e, "email code check failed");
            return pages::error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
        Err(e) => {
            tracing::error!(error = %e, "email code task failed");
            return pages::error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    if outcome != EmailCheck::Ok {
        tracing::info!(account = %account, ?outcome, "email code refused");
        let mut res = pages::code_entry(
            &auth.settings,
            &flow.csrf,
            &address,
            minutes,
            Some(WRONG_CODE),
        );
        *res.status_mut() = StatusCode::BAD_REQUEST;
        return res;
    }
    // A matching code exists only for an allowed address; the check again covers a restart
    // between the send and now with a changed allowlist.
    let user = EmailUser { address };
    if !auth.allows_email(&user.address) {
        auth.flows.remove(&flow_id);
        let mut res = pages::error(StatusCode::FORBIDDEN, "this address may not sign in here");
        super::oauth::clear_flow(&mut res);
        return res;
    }
    super::oauth::signed_in(&auth, &flow_id, flow, Identity::Email(user), now).await
}

impl Auth {
    /// Whether an address may sign in (the allowlist; everyone when it is empty).
    pub fn allows_email(&self, address: &str) -> bool {
        self.allow.allows_email(address)
    }

    /// The CSP source of GitHub's authorize endpoint (the choice page's form redirects there).
    pub(super) fn github_origin(&self) -> Option<String> {
        self.github
            .as_ref()
            .and_then(|g| pages::csp_source(g.authorize_endpoint()))
    }
}

/// Starts a sign-in: with email on, the flow is created at once and the choice page shown
/// (only the email form when GitHub is off); with GitHub alone, straight to GitHub as before.
pub(super) fn begin(auth: &Auth, client: ClientKey, kind: FlowKind) -> Response {
    if auth.resend.is_none() {
        return super::oauth::start_upstream(auth, client, kind);
    }
    let now = auth.now();
    let flow = Flow::new(kind, client, now + auth.settings.lifetimes.flow_pending);
    let csrf = flow.csrf.clone();
    let id = auth.flows.insert(flow, now, &auth.limits);
    let mut res = pages::choose(
        &auth.settings,
        &csrf,
        auth.github.is_some(),
        auth.github_origin(),
        None,
        "",
    );
    res.headers_mut().insert(
        header::SET_COOKIE,
        super::set_cookie(FLOW_COOKIE, &id, auth.settings.lifetimes.flow),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_normalised() {
        assert_eq!(normalize("  Ann@School.EDU ").unwrap(), "Ann@school.edu");
        // NFC: a decomposed é becomes the composed one.
        assert_eq!(normalize("re\u{301}a@x.fr").unwrap(), "r\u{e9}a@x.fr");
        assert_eq!(
            store_id(&normalize("Ann@School.edu").unwrap()),
            store_id("Ann@school.edu")
        );
        // The id is of the wholly lower-cased address; `+tags` are kept.
        assert_eq!(store_id("ann@school.edu"), store_id("Ann@school.edu"));
        assert_eq!(store_id("ann@school.edu"), store_id("aNN@school.edu"));
        assert_ne!(store_id("ann@school.edu"), store_id("ann+k@school.edu"));
        assert_eq!(canonical("Ann+K@school.edu"), "ann+k@school.edu");
        for bad in [
            "",
            "ann",
            "@x.edu",
            "ann@",
            "ann@x",
            "a b@x.edu",
            "a@b@x.edu",
            "a@x..edu",
            "a@.x.edu",
            "a,b@x.edu",
            "<a@x.edu>",
            "a@-x.edu",
            "a@x-.edu",
            "a@x_y.edu",
            "a@x.edu.",
            "a\u{200b}b@x.edu",
            "a\u{202e}b@x.edu",
            "a\u{2066}@x.edu",
            "a\u{feff}@x.edu",
            "a\u{e0041}@x.edu",
        ] {
            assert!(normalize(bad).is_err(), "{bad:?}");
        }
        assert!(normalize("a\n@x.edu").is_err());
        // A non-ASCII domain is refused with a message naming its xn-- form; a non-ASCII
        // local part is fine.
        assert_eq!(normalize("a@bücher.example"), Err(ASCII_DOMAIN));
        assert_eq!(
            normalize("a@xn--bcher-kva.example").unwrap(),
            "a@xn--bcher-kva.example"
        );
        assert_eq!(
            normalize("jos\u{e9}@x.example").unwrap(),
            "jos\u{e9}@x.example"
        );
    }

    #[test]
    fn store_ids_are_valid() {
        let id = store_id("ann@school.edu");
        assert!(id.starts_with("em-") && id.len() == 3 + 32, "{id}");
        assert!(crate::store::validate_student_id(&id).is_ok());
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..100 {
            let c = new_code();
            assert!(c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()), "{c}");
        }
        assert_ne!(code_hash("f1", "123456"), code_hash("f2", "123456"));
    }

    #[test]
    fn senders() {
        assert!(check_from("Keystone <sign-in@mail.nryn.dev>").is_ok());
        assert!(check_from("sign-in@mail.nryn.dev").is_ok());
        assert!(check_from("Keystone").is_err());
        assert!(check_from("Keystone <x@y.dev>\r\nBcc: z@y.dev").is_err());
    }

    #[test]
    fn config_needs_both_halves() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(EmailConfig::from_env(env(&[]), None), Ok(None));
        assert!(EmailConfig::from_env(env(&[(ENV_API_KEY, "re_x")]), None).is_err());
        assert!(EmailConfig::from_env(env(&[]), Some("a@b.dev")).is_err());
        let c = EmailConfig::from_env(env(&[(ENV_API_KEY, "re_x")]), Some("K <a@b.dev>"))
            .unwrap()
            .unwrap();
        assert_eq!(c.api_base, RESEND_API);
        assert!(!format!("{c:?}").contains("re_x"));
    }

    #[test]
    fn the_message_has_the_code_and_no_links() {
        let (subject, text, html) = message("042117", "keystone.example", 10);
        assert!(subject.contains("042117") && text.contains("042117") && html.contains("042117"));
        assert!(text.contains("10 minutes") && text.contains("ignore"));
        assert!(!html.contains("href") && !html.contains("<img") && !text.contains("http"));
    }

    #[test]
    fn the_daily_count_resets_each_day() {
        let d = DailyCount::default();
        assert!(!d.exhausted(10, 2));
        assert!(d.take(10, 2) && d.take(20, 2) && !d.take(30, 2));
        assert!(d.exhausted(30, 2) && !d.exhausted(86_400 + 1, 2));
        assert!(d.take(86_400 + 1, 2));
    }
}
