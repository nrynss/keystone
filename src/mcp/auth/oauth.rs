//! The authorization server's endpoints.
//!
//! | route | spec |
//! |---|---|
//! | `GET /.well-known/oauth-protected-resource/mcp` | Protected Resource Metadata for `/mcp` (RFC 9728) |
//! | `GET /.well-known/oauth-protected-resource` | the same for the origin as the resource |
//! | `GET /.well-known/oauth-authorization-server` | Authorization Server Metadata (RFC 8414) |
//! | `POST /oauth/register` | Dynamic Client Registration (RFC 7591), public clients only |
//! | `GET /oauth/authorize` | authorization request: PKCE S256 required, then GitHub (or the sign-in choice page when email sign-in is on, [`super::email`]) |
//! | `GET /oauth/github/callback` | GitHub's redirect; then the consent page |
//! | `POST /oauth/consent` | the consent form (CSRF token, `Origin` check); redirects with `code`, `state`, `iss` |
//! | `POST /oauth/token` | `authorization_code` and `refresh_token` grants (form-encoded) |
//! | `POST /oauth/revoke` | token revocation (RFC 7009): revokes the token's family |

use std::sync::Arc;

use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Form};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use url::Url;

use super::store::{ClientInfo, CodeGrant, GrantError, Redeem, TokenTtl, Tokens};
use super::{
    Auth, Callback, ClientKey, FLOW_COOKIE, Flow, FlowKind, Identity, SCOPE, SCOPES_ACCEPTED, cimd,
    cookie, ct_eq, pages, random_token, set_cookie,
};

/// Redirect URIs one client may register. Google's Gemini registers more than five (seen
/// 2026-12-10, refused at the old cap of 5); 20 keeps a generous margin and the registration
/// stays bounded by `MAX_REGISTRATION` anyway.
const MAX_REDIRECT_URIS: usize = 20;
/// The longest redirect URI, in bytes.
const MAX_URI: usize = 1024;
/// Longest client name, in characters.
const MAX_CLIENT_NAME: usize = 64;
/// Largest registration request.
const MAX_REGISTRATION: usize = 4 * 1024;
/// Longest `state`, in bytes.
const MAX_STATE: usize = 1024;

/// An authorization request that passed its checks, waiting for GitHub and consent.
#[derive(Debug, Clone)]
pub struct AuthzRequest {
    pub client: ClientInfo,
    /// The redirect URI exactly as the request gave it (or the only registered one).
    pub redirect_uri: String,
    pub state: String,
    pub challenge: String,
    pub scope: String,
}

// Metadata ----------------------------------------------------------------------------------------

/// RFC 9728 metadata for the MCP endpoint, the document every 401 points at.
pub async fn resource_metadata(State(auth): State<Arc<Auth>>) -> Response {
    prm(&auth, &auth.settings.resource)
}

/// RFC 9728 metadata at the root well-known path: the origin as the resource (RFC 9728 section
/// 3.3: the resource must be the one the well-known URL was built from). A token requested for
/// it is bound to `/mcp` all the same.
pub async fn resource_metadata_root(State(auth): State<Arc<Auth>>) -> Response {
    prm(&auth, &auth.settings.base)
}

fn prm(auth: &Auth, resource: &str) -> Response {
    let s = &auth.settings;
    metadata(json!({
        "resource": resource,
        "authorization_servers": [s.base],
        "scopes_supported": [SCOPE],
        "bearer_methods_supported": ["header"],
        "resource_name": "Keystone",
    }))
}

/// RFC 8414 metadata. The issuer is the origin, so this is the only well-known path.
pub async fn server_metadata(State(auth): State<Arc<Auth>>) -> Response {
    let b = &auth.settings.base;
    metadata(json!({
        "issuer": b,
        "authorization_endpoint": format!("{b}/oauth/authorize"),
        "token_endpoint": format!("{b}/oauth/token"),
        "registration_endpoint": format!("{b}/oauth/register"),
        "revocation_endpoint": format!("{b}/oauth/revoke"),
        "scopes_supported": SCOPES_ACCEPTED,
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
        "client_id_metadata_document_supported": auth.cimd.enabled(),
    }))
}

fn metadata(body: Json) -> Response {
    let mut res = axum::Json(body).into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    res
}

// Errors ------------------------------------------------------------------------------------------

/// An OAuth error body (RFC 6749 section 5.2).
fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    let mut res = (
        status,
        axum::Json(json!({ "error": error, "error_description": description })),
    )
        .into_response();
    res.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    res
}

fn internal(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "auth request failed");
    oauth_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "internal error",
    )
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Response> {
    tokio::task::spawn_blocking(f).await.map_err(internal)
}

// Registration ------------------------------------------------------------------------------------

/// Checks redirect URIs (registration and metadata documents): 1 to 20, each at most 1024
/// bytes, absolute, no fragment or user info, and `https`, or `http` on a loopback host (the MCP
/// spec: "either localhost or HTTPS").
pub fn check_redirect_uris(uris: &[String]) -> Result<Vec<String>, String> {
    if uris.is_empty() || uris.len() > MAX_REDIRECT_URIS {
        return Err(format!(
            "redirect_uris must list 1 to {MAX_REDIRECT_URIS} URIs"
        ));
    }
    for u in uris {
        if u.len() > MAX_URI {
            return Err(format!(
                "a redirect URI is longer than {MAX_URI} characters"
            ));
        }
        let url = Url::parse(u).map_err(|_| format!("`{}` is not an absolute URI", short(u)))?;
        if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
            return Err(format!("`{}` has a fragment or user info", short(u)));
        }
        let ok = match url.scheme() {
            "https" => url.host().is_some(),
            "http" => is_loopback_url(&url),
            _ => false,
        };
        if !ok {
            return Err(format!(
                "`{}` must use https, or http on localhost, 127.0.0.1 or [::1]",
                short(u)
            ));
        }
    }
    Ok(uris.to_vec())
}

/// Checks a client name: at most 64 characters, one line, and nothing that changes how text
/// around it displays or hides characters: control characters, bidi controls (the tools' own
/// check, `crate::mcp::tools::is_bidi_control`, plus the bidi marks) and zero-width characters.
pub fn check_client_name(name: Option<&str>) -> Result<String, String> {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok("an unnamed client".into());
    };
    if name.chars().count() > MAX_CLIENT_NAME {
        return Err(format!(
            "client_name is longer than {MAX_CLIENT_NAME} characters"
        ));
    }
    if let Some(c) = name.chars().find(|&c| is_deceptive(c)) {
        return Err(format!(
            "client_name contains the invisible or control character U+{:04X}",
            c as u32
        ));
    }
    Ok(name.to_string())
}

/// Characters a displayed name must not carry: controls, bidi controls and marks, and
/// zero-width or invisible formatting characters.
fn is_deceptive(c: char) -> bool {
    c.is_control()
        || crate::mcp::tools::is_bidi_control(c)
        || matches!(
            c,
            '\u{061C}'                  // Arabic letter mark
            | '\u{115F}' | '\u{1160}'   // Hangul fillers
            | '\u{180E}'                // Mongolian vowel separator
            | '\u{200B}'..='\u{200F}'   // zero-width space, joiners, LRM, RLM
            | '\u{2028}' | '\u{2029}'   // line and paragraph separators
            | '\u{2060}'..='\u{2064}'   // word joiner, invisible operators
            | '\u{3164}'                // Hangul filler
            | '\u{FE00}'..='\u{FE0F}'   // variation selectors
            | '\u{FEFF}'                // zero-width no-break space
            | '\u{FFA0}'                // halfwidth Hangul filler
        )
}

fn short(s: &str) -> String {
    let head: String = s.chars().take(80).collect();
    if head.len() < s.len() {
        format!("{head}...")
    } else {
        head
    }
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    }
}

/// Whether a redirect URI in an authorization request matches a registered one: the exact
/// string, except that a registered `http` loopback URI matches on any port (RFC 8252 section
/// 7.3; Claude Code registers `http://localhost/callback` and listens on a free port).
pub fn redirect_matches(registered: &str, requested: &str) -> bool {
    if registered == requested {
        return true;
    }
    let (Ok(r), Ok(q)) = (Url::parse(registered), Url::parse(requested)) else {
        return false;
    };
    r.scheme() == "http"
        && q.scheme() == "http"
        && is_loopback_url(&r)
        && r.host() == q.host()
        && r.path() == q.path()
        && r.query() == q.query()
        && q.fragment().is_none()
        && q.username().is_empty()
        && q.password().is_none()
}

#[derive(Deserialize)]
pub struct Registration {
    redirect_uris: Option<Vec<String>>,
    client_name: Option<String>,
    token_endpoint_auth_method: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
    scope: Option<String>,
}

/// A refused registration: logged with its reason (operators otherwise see only a 400 in the
/// proxy log, as with Gemini on 2026-12-10), then answered like any OAuth error.
fn refuse(status: StatusCode, error: &str, description: &str) -> Response {
    tracing::warn!(error, reason = description, "client registration refused");
    oauth_error(status, error, description)
}

/// The distinct hosts of some redirect URIs, for a log line (never the paths or queries).
fn redirect_hosts(uris: &[String]) -> String {
    let mut hosts: Vec<String> = uris
        .iter()
        .map(|u| {
            Url::parse(u)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_else(|| "(unparsable)".into())
        })
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts.join(",")
}

/// `POST /oauth/register` (RFC 7591). Public clients only: `token_endpoint_auth_method` must be
/// `none` (or absent), so there is no secret. Other metadata is ignored.
pub async fn register(State(auth): State<Arc<Auth>>, body: axum::body::Bytes) -> Response {
    if body.len() > MAX_REGISTRATION {
        return refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_client_metadata",
            "the registration is over 4 KiB",
        );
    }
    let reg: Registration = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                &format!("not a JSON client registration: {e}"),
            );
        }
    };
    let redirect_uris = match check_redirect_uris(reg.redirect_uris.as_deref().unwrap_or(&[])) {
        Ok(u) => u,
        Err(why) => {
            let uris = reg.redirect_uris.as_deref().unwrap_or(&[]);
            tracing::warn!(
                count = uris.len(),
                hosts = %redirect_hosts(uris),
                "client registration refused: redirect URIs"
            );
            return refuse(StatusCode::BAD_REQUEST, "invalid_redirect_uri", &why);
        }
    };
    let name = match check_client_name(reg.client_name.as_deref()) {
        Ok(n) => n,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, "invalid_client_metadata", &why),
    };
    if reg
        .token_endpoint_auth_method
        .as_deref()
        .is_some_and(|m| m != "none")
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "only public clients are supported: token_endpoint_auth_method must be none",
        );
    }
    let grants = reg
        .grant_types
        .clone()
        .unwrap_or_else(|| vec!["authorization_code".into()]);
    if grants
        .iter()
        .any(|g| g != "authorization_code" && g != "refresh_token")
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "grant_types may be authorization_code and refresh_token only",
        );
    }
    if reg
        .response_types
        .as_ref()
        .is_some_and(|r| r.iter().any(|t| t != "code"))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "response_types may be code only",
        );
    }
    if let Some(scope) = &reg.scope
        && scope
            .split(' ')
            .any(|s| !s.is_empty() && !SCOPES_ACCEPTED.contains(&s))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "unknown scope",
        );
    }
    let client = ClientInfo {
        id: random_token("kc_"),
        name,
        redirect_uris,
        kind: "dcr".into(),
    };
    let now = auth.now();
    let store = auth.store.clone();
    let saved = client.clone();
    let cap = auth.limits.max_unused_clients;
    let evicted = match blocking(move || store.create_client(&saved, now, cap)).await {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => return internal(e),
        Err(res) => return res,
    };
    if evicted > 0 {
        tracing::warn!(
            evicted,
            "unused client registrations at their cap: the oldest were removed"
        );
    }
    tracing::info!(client = %client.id, name = %client.name, "client registered");
    let mut res = (
        StatusCode::CREATED,
        axum::Json(json!({
            "client_id": client.id,
            "client_id_issued_at": now,
            "client_name": client.name,
            "redirect_uris": client.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "scope": SCOPE,
        })),
    )
        .into_response();
    res.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    res
}

// Authorization -----------------------------------------------------------------------------------

/// Parses a form or query string, refusing a repeated parameter (RFC 6749 section 3.1).
fn params(raw: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        if out.iter().any(|(seen, _)| *seen == k) {
            return Err(format!("`{k}` is given more than once"));
        }
        out.push((k.into_owned(), v.into_owned()));
    }
    Ok(out)
}

fn get<'a>(p: &'a [(String, String)], k: &str) -> Option<&'a str> {
    p.iter()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// The client a `client_id` names: a registered one, or (when CIMD is on) a metadata document.
async fn find_client(auth: &Auth, client_id: &str) -> Result<ClientInfo, String> {
    if cimd::is_url_client_id(client_id) {
        if !auth.cimd.enabled() {
            return Err("this server does not accept URL client ids; register the client".into());
        }
        let (client, fetched) = auth.cimd.client(client_id, auth.now()).await?;
        // Written only when the document was fetched (at most once per cache lifetime), not on
        // every authorization request.
        if fetched {
            let store = auth.store.clone();
            let saved = client.clone();
            let now = auth.now();
            tokio::task::spawn_blocking(move || store.upsert_client(&saved, now))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
        }
        return Ok(client);
    }
    if client_id.len() > 128 {
        return Err("unknown client".into());
    }
    let store = auth.store.clone();
    let id = client_id.to_string();
    tokio::task::spawn_blocking(move || store.client(&id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "unknown client: register it first".into())
}

/// Where an authorization response goes: the redirect URI with `params` appended.
pub fn redirect_with(redirect_uri: &str, params: &[(&str, &str)]) -> String {
    let mut url = Url::parse(redirect_uri).expect("redirect URIs are checked absolute URLs");
    {
        let mut q = url.query_pairs_mut();
        for (k, v) in params {
            q.append_pair(k, v);
        }
    }
    url.to_string()
}

pub(super) fn found(location: &str) -> Response {
    match HeaderValue::from_str(location) {
        Ok(v) => (StatusCode::FOUND, [(header::LOCATION, v)]).into_response(),
        Err(_) => internal("unencodable redirect"),
    }
}

/// An error sent back to the client (after the redirect URI is known good), with `state` and
/// `iss` (RFC 9207).
fn error_redirect(auth: &Auth, req: &AuthzRequest, error: &str, description: &str) -> Response {
    found(&error_location(auth, req, error, description))
}

/// Where [`error_redirect`] sends the browser.
fn error_location(auth: &Auth, req: &AuthzRequest, error: &str, description: &str) -> String {
    let mut p = vec![("error", error), ("error_description", description)];
    if !req.state.is_empty() {
        p.push(("state", &req.state));
    }
    p.push(("iss", &auth.settings.base));
    redirect_with(&req.redirect_uri, &p)
}

/// `GET /oauth/authorize`: checks the client and its redirect URI (failures are shown to the
/// user, never redirected), then the rest (failures are redirected to the client), then sends the
/// browser to GitHub with a flow cookie binding the callback to this browser.
pub async fn authorize(
    State(auth): State<Arc<Auth>>,
    Extension(client_key): Extension<ClientKey>,
    RawQuery(q): RawQuery,
) -> Response {
    let p = match params(q.as_deref().unwrap_or("")) {
        Ok(p) => p,
        Err(why) => return pages::error(StatusCode::BAD_REQUEST, &why),
    };
    let Some(client_id) = get(&p, "client_id") else {
        return pages::error(StatusCode::BAD_REQUEST, "the request has no client_id");
    };
    let client = match find_client(&auth, client_id).await {
        Ok(c) => c,
        Err(why) => return pages::error(StatusCode::BAD_REQUEST, &why),
    };
    let redirect_uri = match get(&p, "redirect_uri") {
        Some(r)
            if client
                .redirect_uris
                .iter()
                .any(|reg| redirect_matches(reg, r)) =>
        {
            r.to_string()
        }
        Some(_) => {
            return pages::error(
                StatusCode::BAD_REQUEST,
                "redirect_uri is not one this client registered",
            );
        }
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        None => {
            return pages::error(
                StatusCode::BAD_REQUEST,
                "the request has no redirect_uri and the client registered several",
            );
        }
    };
    let state = get(&p, "state").map(str::to_string);
    let mut req = AuthzRequest {
        client,
        redirect_uri,
        state: state.clone().unwrap_or_default(),
        challenge: String::new(),
        scope: SCOPE.into(),
    };
    // `state` is required: it is the client's CSRF protection, and claude.ai and rmcp send it.
    match state {
        None => {
            return error_redirect(&auth, &req, "invalid_request", "state is required");
        }
        Some(s) if s.len() > MAX_STATE => {
            req.state = String::new();
            return error_redirect(
                &auth,
                &req,
                "invalid_request",
                "state is longer than 1024 bytes",
            );
        }
        Some(_) => {}
    }
    if get(&p, "response_type") != Some("code") {
        return error_redirect(
            &auth,
            &req,
            "unsupported_response_type",
            "response_type must be code",
        );
    }
    let challenge = get(&p, "code_challenge").unwrap_or("");
    if get(&p, "code_challenge_method") != Some("S256") {
        return error_redirect(
            &auth,
            &req,
            "invalid_request",
            "PKCE is required: code_challenge_method must be S256",
        );
    }
    if challenge.len() != 43
        || !challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return error_redirect(
            &auth,
            &req,
            "invalid_request",
            "code_challenge must be a base64url S256 challenge (43 characters)",
        );
    }
    req.challenge = challenge.to_string();
    if let Some(scope) = get(&p, "scope") {
        let asked: Vec<&str> = scope.split(' ').filter(|s| !s.is_empty()).collect();
        if asked.iter().any(|s| !SCOPES_ACCEPTED.contains(s)) {
            return error_redirect(&auth, &req, "invalid_scope", "unknown scope");
        }
        if asked.contains(&"offline_access") {
            req.scope = format!("{SCOPE} offline_access");
        }
    }
    // `resource` is required (RFC 8707; the MCP spec says clients MUST send it).
    match get(&p, "resource") {
        None => {
            return error_redirect(
                &auth,
                &req,
                "invalid_target",
                "resource is required: this server's MCP endpoint",
            );
        }
        Some(resource) if !auth.settings.is_own_resource(resource) => {
            return error_redirect(
                &auth,
                &req,
                "invalid_target",
                "resource must be this server's MCP endpoint",
            );
        }
        Some(_) => {}
    }
    super::email::begin(&auth, client_key, FlowKind::Mcp(req))
}

/// Starts the GitHub leg of a sign-in: stores the flow, sets its cookie, redirects to GitHub.
/// The flow lives [`super::Lifetimes::flow_pending`] until GitHub sends the browser back.
pub(super) fn start_upstream(auth: &Auth, client: ClientKey, kind: FlowKind) -> Response {
    let Some(github) = &auth.github else {
        return pages::error(
            StatusCode::NOT_FOUND,
            "GitHub sign-in is not available here",
        );
    };
    let now = auth.now();
    let upstream_state = random_token("");
    let (url, verifier) = github.authorize_url(&upstream_state);
    let pending = auth.settings.lifetimes.flow_pending;
    let mut flow = Flow::new(kind, client, now + pending);
    flow.upstream_state = upstream_state;
    flow.verifier = verifier;
    let id = auth.flows.insert(flow, now, &auth.limits);
    let mut res = found(&url);
    res.headers_mut().insert(
        header::SET_COOKIE,
        set_cookie(FLOW_COOKIE, &id, auth.settings.lifetimes.flow),
    );
    res
}

pub(super) fn clear_flow(res: &mut Response) {
    res.headers_mut()
        .append(header::SET_COOKIE, set_cookie(FLOW_COOKIE, "", 0));
}

/// `GET /oauth/github/callback`: GitHub's answer. The flow cookie must be there and `state` must
/// be the one sent; then GitHub's code is exchanged (with PKCE) for the user. An MCP sign-in
/// goes on to the consent page; a dashboard sign-in starts its session.
pub async fn github_callback(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let now = auth.now();
    let Some(github) = &auth.github else {
        return pages::error(
            StatusCode::NOT_FOUND,
            "GitHub sign-in is not available here",
        );
    };
    let Some(flow_id) = cookie(&headers, FLOW_COOKIE) else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "this sign-in was started in another browser or has expired; start again",
        );
    };
    let Some(flow) = auth.flows.get(&flow_id, now) else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "this sign-in has expired; start again",
        );
    };
    let p = match params(q.as_deref().unwrap_or("")) {
        Ok(p) => p,
        Err(why) => return pages::error(StatusCode::BAD_REQUEST, &why),
    };
    // An email flow, or one whose GitHub leg has not started, has no state to match.
    if flow.upstream_state.is_empty()
        || !get(&p, "state").is_some_and(|s| ct_eq(s, &flow.upstream_state))
    {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "the sign-in response does not match this browser's sign-in; start again",
        );
    }
    let consent_again = |flow: &Flow| match (&flow.kind, &flow.user) {
        (FlowKind::Mcp(req), Some(user)) => Some(pages::consent(
            &auth.settings,
            req,
            user,
            &flow.csrf,
            &auth.default_tz,
            None,
        )),
        _ => None,
    };
    if get(&p, "error").is_some() || get(&p, "code").is_none() {
        // A replay of an earlier callback must not end a sign-in that already got past GitHub.
        if let Some(res) = consent_again(&flow) {
            return res;
        }
        auth.flows.remove(&flow_id);
        let mut res = match &flow.kind {
            FlowKind::Mcp(req) => error_redirect(
                &auth,
                req,
                "access_denied",
                "the GitHub sign-in was cancelled or refused",
            ),
            FlowKind::Dashboard { .. } => pages::error(
                StatusCode::FORBIDDEN,
                "the GitHub sign-in was cancelled or refused",
            ),
        };
        clear_flow(&mut res);
        return res;
    }
    let flow = match auth.flows.begin_callback(&flow_id, now) {
        Callback::Exchange(f) => f,
        // A reload of the callback after GitHub answered: GitHub's code is spent, so do not
        // exchange it again (which would fail and end the sign-in); show the consent page.
        Callback::Done(f) => {
            return consent_again(&f).unwrap_or_else(|| {
                pages::error(StatusCode::CONFLICT, "this sign-in is already complete")
            });
        }
        Callback::Busy => {
            return pages::error(
                StatusCode::CONFLICT,
                "this sign-in is already being completed in another tab",
            );
        }
        Callback::Gone => {
            return pages::error(
                StatusCode::BAD_REQUEST,
                "this sign-in has expired; start again",
            );
        }
    };
    // However this callback ends (a dropped connection included), the flow is no longer
    // exchanging, so a later callback is not refused as busy.
    let _exchanging = auth.flows.exchange_guard(&flow_id);
    let code = get(&p, "code").unwrap_or_default();
    let user = match github.finish(code, &flow.verifier).await {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!(error = %e, "GitHub sign-in failed");
            auth.flows.remove(&flow_id);
            let mut res = pages::error(
                StatusCode::BAD_GATEWAY,
                "GitHub sign-in failed; start again",
            );
            clear_flow(&mut res);
            return res;
        }
    };
    let account = user.store_id();
    if !auth.allows(&user) {
        tracing::info!(account = %account, login = %user.login, "sign-in refused: not on the allowlist");
        auth.flows.remove(&flow_id);
        let mut res = pages::not_allowed(&user);
        clear_flow(&mut res);
        return res;
    }
    tracing::info!(account = %account, login = %user.login, "GitHub sign-in");
    signed_in(&auth, &flow_id, flow, Identity::Github(user), now).await
}

/// The common end of both upstream legs, once GitHub or a correct emailed code has said who
/// the student is (and the allowlist has let them in): the per-account limit, the account
/// record, then the consent page (MCP) or a dashboard session.
pub(super) async fn signed_in(
    auth: &Auth,
    flow_id: &str,
    flow: Flow,
    user: Identity,
    now: i64,
) -> Response {
    // Deletion clears pending flows while holding the account/global deletion fences. A callback
    // that comes back after that point must not recreate an auth row or session from its stale
    // upstream proof.
    if auth.flows.get(flow_id, now).is_none() {
        return already_completed();
    }
    let account = user.store_id();
    // Per account, now that the upstream has said who it is: one account cannot mint grants
    // and sessions faster than this, whatever addresses it signs in from.
    if let Err(wait) = auth.account_limit.check(account.clone()) {
        tracing::info!(account = %account, "sign-in refused: too many for this account");
        auth.flows.remove(flow_id);
        let mut res = pages::error(
            StatusCode::TOO_MANY_REQUESTS,
            &format!("too many sign-ins for this account; try again in {wait} s"),
        );
        if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
            res.headers_mut().insert(header::RETRY_AFTER, v);
        }
        clear_flow(&mut res);
        return res;
    }
    let admission = {
        let store = auth.store.clone();
        let deletion_manager = auth.deletion_manager.get().cloned();
        let flows = auth.flows.clone();
        let (acc, who) = (account.clone(), user.clone());
        let checked_flow = flow_id.to_string();
        let saved = blocking(move || {
            let admission = match deletion_manager {
                Some(manager) => {
                    let lease = manager.account_admission_lease(&acc)?;
                    if manager.deletion_pending(&acc)? {
                        return Err(crate::Error::AccountDeleting);
                    }
                    Some(lease)
                }
                None => None,
            };
            if flows.get(&checked_flow, now).is_none() {
                return Err(crate::Error::AccountDeleting);
            }
            let saved = match &who {
                Identity::Github(u) => {
                    store.upsert_account(&acc, u.id, &u.login, u.name.as_deref(), now)
                }
                Identity::Email(u) => store.upsert_email_account(&acc, &u.address, now),
            };
            saved.map(|()| admission)
        })
        .await;
        match saved {
            Ok(Ok(admission)) => admission,
            Ok(Err(e)) => {
                auth.flows.remove(flow_id);
                return if matches!(e, crate::Error::AccountDeleting) {
                    already_completed()
                } else {
                    internal(e)
                };
            }
            Err(res) => {
                auth.flows.remove(flow_id);
                return res;
            }
        }
    };
    match flow.kind {
        FlowKind::Mcp(req) => {
            let until = now + auth.settings.lifetimes.flow;
            // Only once per flow: a second completion racing this one is refused.
            if !auth.flows.claim_user(flow_id, user.clone(), until) {
                return already_completed();
            }
            drop(admission);
            pages::consent(
                &auth.settings,
                &req,
                &user,
                &flow.csrf,
                &auth.default_tz,
                None,
            )
        }
        FlowKind::Dashboard { next } => {
            // Taking the flow out is the claim: a second completion finds it gone.
            match auth.flows.remove(flow_id) {
                Some(f) if f.user.is_none() => {}
                _ => return already_completed(),
            }
            super::session::start_session(auth, &account, &next, admission).await
        }
    }
}

/// A second completion of one flow (the cookie is left alone: the first one, in this same
/// browser, still needs it for the consent form).
fn already_completed() -> Response {
    pages::error(
        StatusCode::CONFLICT,
        "this sign-in was already completed; start again",
    )
}

#[derive(Deserialize)]
pub struct ConsentForm {
    csrf: String,
    decision: String,
    #[serde(default)]
    tz: String,
}

/// `POST /oauth/consent`: the user's decision. Needs the flow cookie, its CSRF token and (when
/// the browser sends one) this server's own `Origin`, or a same-origin `null`
/// ([`Settings::origin_allowed`](super::Settings::origin_allowed)). Allow issues a code and
/// sends the browser to the client with a page ([`pages::continue_to`]); deny does the same with
/// `access_denied`.
pub async fn consent(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    form: Result<Form<ConsentForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    if !auth.settings.origin_allowed(&headers) {
        return pages::error(StatusCode::FORBIDDEN, "cross-site form submission refused");
    }
    let Ok(Form(form)) = form else {
        return pages::error(StatusCode::BAD_REQUEST, "malformed consent form");
    };
    let now = auth.now();
    let flow_id = cookie(&headers, FLOW_COOKIE).unwrap_or_default();
    let Some(flow) = auth.flows.get(&flow_id, now) else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "this sign-in has expired; start again from the app",
        );
    };
    let (FlowKind::Mcp(req), Some(user)) = (&flow.kind, &flow.user) else {
        return pages::error(StatusCode::BAD_REQUEST, "nothing is waiting for consent");
    };
    if !ct_eq(&form.csrf, &flow.csrf) {
        return pages::error(
            StatusCode::FORBIDDEN,
            "the consent form is stale; start again",
        );
    }
    if form.decision != "allow" {
        auth.flows.remove(&flow_id);
        let mut res = pages::continue_to(&error_location(
            &auth,
            req,
            "access_denied",
            "the user denied access",
        ));
        clear_flow(&mut res);
        return res;
    }
    let tz = form.tz.trim();
    let tz = if tz.is_empty() {
        None
    } else if let Err(why) = crate::mcp::http::check_timezone(tz) {
        return pages::consent(
            &auth.settings,
            req,
            user,
            &flow.csrf,
            tz,
            Some(&why.replace('`', "")),
        );
    } else {
        Some(tz.to_string())
    };
    let admission = match auth.account_admission(&user.store_id()) {
        Ok(lease) => lease,
        Err(error) => return internal(error),
    };
    // One consent, one code: whichever request takes the flow issues it.
    match auth.flows.remove(&flow_id) {
        Some(taken) if ct_eq(&taken.csrf, &flow.csrf) => {}
        _ => {
            return pages::error(
                StatusCode::CONFLICT,
                "this sign-in was already answered; start again from the app",
            );
        }
    }
    let grant = CodeGrant {
        client: req.client.id.clone(),
        redirect_uri: req.redirect_uri.clone(),
        challenge: req.challenge.clone(),
        resource: auth.settings.resource.clone(),
        scope: req.scope.clone(),
        account: user.store_id(),
        tz,
    };
    let store = auth.store.clone();
    let expires = now + auth.settings.lifetimes.code;
    let code = match blocking(move || {
        let _admission = admission;
        store.create_code(&grant, expires)
    })
    .await
    {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return internal(e),
        Err(res) => return res,
    };
    let mut p = vec![("code", code.as_str())];
    if !req.state.is_empty() {
        p.push(("state", &req.state));
    }
    p.push(("iss", &auth.settings.base));
    let to = redirect_with(&req.redirect_uri, &p);
    // Never a redirect: Chromium applies the consent page's `form-action` to every hop of a
    // form's redirect chain, and a client's callback may redirect on to an origin nobody can
    // name in advance. Gemini's (oauth-redirect.googleusercontent.com) does, and its Allow did
    // nothing (2026-12-10). A page that sends the browser on starts a fresh navigation.
    let mut res = pages::continue_to(&to);
    clear_flow(&mut res);
    res
}

// Tokens ------------------------------------------------------------------------------------------

fn token_response(t: Tokens) -> Response {
    let mut res = axum::Json(json!({
        "access_token": t.access,
        "token_type": "Bearer",
        "expires_in": t.expires_in,
        "refresh_token": t.refresh,
        "scope": t.scope,
    }))
    .into_response();
    res.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    res
}

fn form_body(headers: &HeaderMap, body: &[u8]) -> Result<Vec<(String, String)>, Response> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct.split(';').next().is_some_and(|m| {
        m.trim()
            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
    }) {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the body must be application/x-www-form-urlencoded",
        ));
    }
    if body.len() > 16 * 1024 {
        return Err(oauth_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request",
            "the body is over 16 KiB",
        ));
    }
    let raw = std::str::from_utf8(body).map_err(|_| {
        oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the body is not UTF-8",
        )
    })?;
    params(raw).map_err(|why| oauth_error(StatusCode::BAD_REQUEST, "invalid_request", &why))
}

/// A PKCE code verifier: 43 to 128 of `A-Z a-z 0-9 - . _ ~` (RFC 7636 section 4.1).
fn verifier_ok(v: &str) -> bool {
    (43..=128).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// `POST /oauth/token`. Public clients identify themselves with `client_id` (no secret).
/// `authorization_code` needs `code`, `redirect_uri` and `code_verifier`; `refresh_token`
/// rotates the refresh token. `resource`, when sent, must match the grant's. Refusals are
/// `invalid_grant` (RFC 6749), never anything that would make a client retry a dead token.
pub async fn token(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let p = match form_body(&headers, &body) {
        Ok(p) => p,
        Err(res) => return res,
    };
    if headers.contains_key(header::AUTHORIZATION) || get(&p, "client_secret").is_some() {
        return oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "only public clients are supported: send client_id and no secret",
        );
    }
    let Some(client_id) = get(&p, "client_id").map(str::to_string) else {
        return oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "client_id is required",
        );
    };
    let resource = get(&p, "resource").map(str::to_string);
    if let Some(r) = &resource
        && !auth.settings.is_own_resource(r)
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "resource must be this server's MCP endpoint",
        );
    }
    // Every grant is bound to the canonical MCP URL; any accepted spelling of it matches.
    let resource = resource.map(|_| auth.settings.resource.clone());
    let l = auth.settings.lifetimes;
    let ttl = TokenTtl {
        access: l.access,
        refresh: l.refresh,
        grant: l.grant,
        grace: l.refresh_grace,
        max_grants: auth.limits.grants_per_account,
    };
    let now = auth.now();
    let store = auth.store.clone();
    let result = match get(&p, "grant_type") {
        Some("authorization_code") => {
            let (Some(code), Some(redirect_uri), Some(verifier)) = (
                get(&p, "code").map(str::to_string),
                get(&p, "redirect_uri").map(str::to_string),
                get(&p, "code_verifier").map(str::to_string),
            ) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code, redirect_uri and code_verifier are required",
                );
            };
            if !verifier_ok(&verifier) {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "code_verifier is not a valid PKCE verifier",
                );
            }
            blocking(move || {
                store.redeem_code(
                    &code,
                    &Redeem {
                        client: &client_id,
                        redirect_uri: &redirect_uri,
                        verifier: &verifier,
                        resource: resource.as_deref(),
                    },
                    ttl,
                    now,
                )
            })
            .await
        }
        Some("refresh_token") => {
            let Some(refresh) = get(&p, "refresh_token").map(str::to_string) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "refresh_token is required",
                );
            };
            if let Some(scope) = get(&p, "scope")
                && scope
                    .split(' ')
                    .any(|s| !s.is_empty() && !SCOPES_ACCEPTED.contains(&s))
            {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_scope", "unknown scope");
            }
            blocking(move || store.refresh(&refresh, &client_id, resource.as_deref(), ttl, now))
                .await
        }
        Some(_) => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "grant_type must be authorization_code or refresh_token",
            );
        }
        None => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "grant_type is required",
            );
        }
    };
    match result {
        Ok(Ok(tokens)) => token_response(tokens),
        Ok(Err(GrantError::Invalid(why))) => {
            tracing::info!(reason = why, "token request refused");
            oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", why)
        }
        Ok(Err(GrantError::Store(e))) => internal(e),
        Err(res) => res,
    }
}

/// `POST /oauth/revoke` (RFC 7009): revokes the family of the token (access or refresh) if it
/// was issued to `client_id`. Always 200 for a well-formed request, known token or not.
pub async fn revoke(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let p = match form_body(&headers, &body) {
        Ok(p) => p,
        Err(res) => return res,
    };
    let (Some(token), Some(client)) = (
        get(&p, "token").map(str::to_string),
        get(&p, "client_id").map(str::to_string),
    ) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "token and client_id are required",
        );
    };
    let store = auth.store.clone();
    match blocking(move || store.revoke(&token, Some(&client))).await {
        Ok(Ok(_)) => StatusCode::OK.into_response(),
        Ok(Err(e)) => internal(e),
        Err(res) => res,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_uris_are_https_or_loopback() {
        let ok = |u: &str| check_redirect_uris(&[u.to_string()]).is_ok();
        assert!(ok("https://claude.ai/api/mcp/auth_callback"));
        assert!(ok("http://localhost:3118/callback"));
        assert!(ok("http://127.0.0.1/callback"));
        assert!(ok("http://[::1]:9/cb"));
        assert!(!ok("http://claude.ai/api/mcp/auth_callback"));
        assert!(!ok("https://claude.ai/cb#x"));
        assert!(!ok("https://u@claude.ai/cb"));
        assert!(!ok("myapp://cb"));
        assert!(!ok("/relative"));
        assert!(check_redirect_uris(&[]).is_err());
    }

    #[test]
    fn a_client_may_register_up_to_twenty_redirect_uris() {
        let uris = |n: usize| -> Vec<String> {
            (0..n)
                .map(|i| format!("https://app{i}.example.com/oauth/callback"))
                .collect()
        };
        // Gemini registers more than five; the old cap refused it.
        assert!(check_redirect_uris(&uris(6)).is_ok());
        assert!(check_redirect_uris(&uris(MAX_REDIRECT_URIS)).is_ok());
        assert!(check_redirect_uris(&uris(MAX_REDIRECT_URIS + 1)).is_err());
    }

    #[test]
    fn redirect_hosts_names_hosts_only() {
        let uris = [
            "https://b.example/cb?x=secret".to_string(),
            "https://a.example/cb".to_string(),
            "https://b.example/other".to_string(),
            "not a url".to_string(),
        ];
        assert_eq!(redirect_hosts(&uris), "(unparsable),a.example,b.example");
    }

    #[test]
    fn redirects_match_exactly_except_loopback_ports() {
        let c = "https://claude.ai/api/mcp/auth_callback";
        assert!(redirect_matches(c, c));
        assert!(!redirect_matches(
            c,
            "https://claude.ai/api/mcp/auth_callback/"
        ));
        assert!(!redirect_matches(
            c,
            "https://claude.ai/api/mcp/auth_callback?x=1"
        ));
        assert!(!redirect_matches(
            c,
            "https://CLAUDE.ai/api/mcp/auth_callback"
        ));
        assert!(!redirect_matches(
            "https://a.example:8443/cb",
            "https://a.example:9443/cb"
        ));
        assert!(redirect_matches(
            "http://localhost/callback",
            "http://localhost:3118/callback"
        ));
        assert!(redirect_matches(
            "http://127.0.0.1/callback",
            "http://127.0.0.1:5000/callback"
        ));
        assert!(!redirect_matches(
            "http://localhost/callback",
            "http://127.0.0.1:3118/callback"
        ));
        assert!(!redirect_matches(
            "http://localhost/callback",
            "http://localhost:3118/other"
        ));
        assert!(!redirect_matches(
            "http://localhost/callback",
            "https://localhost:3118/callback"
        ));
    }

    #[test]
    fn repeated_parameters_are_refused() {
        assert!(params("a=1&b=2").is_ok());
        assert!(params("a=1&a=2").is_err());
        assert_eq!(params("a=x%20y+z").unwrap()[0].1, "x y z");
    }

    #[test]
    fn redirects_keep_the_clients_query() {
        assert_eq!(
            redirect_with(
                "https://c.example/cb?x=1",
                &[("code", "a b"), ("state", "s")]
            ),
            "https://c.example/cb?x=1&code=a+b&state=s"
        );
    }

    #[test]
    fn names_and_verifiers() {
        assert_eq!(check_client_name(None).unwrap(), "an unnamed client");
        assert!(check_client_name(Some("Claude")).is_ok());
        assert!(check_client_name(Some("a\u{202e}b")).is_err());
        assert!(check_client_name(Some(&"x".repeat(MAX_CLIENT_NAME + 1))).is_err());
        assert!(check_client_name(Some(&"x".repeat(MAX_CLIENT_NAME))).is_ok());
        assert!(check_client_name(Some("Café Tutor")).is_ok());
        for hidden in [
            "Clau\u{200b}de",
            "Clau\u{200d}de",
            "Clau\u{2060}de",
            "\u{feff}Claude",
            "Claude\u{2066}",
            "Clau\u{061c}de",
            "Clau\u{3164}de",
            "Claude\u{fe0f}",
            "line\u{2028}break",
            "tab\there",
        ] {
            assert!(check_client_name(Some(hidden)).is_err(), "{hidden:?}");
        }
        assert!(verifier_ok(&"a".repeat(43)));
        assert!(!verifier_ok(&"a".repeat(42)));
        assert!(!verifier_ok(&format!("{}!", "a".repeat(43))));
    }
}
