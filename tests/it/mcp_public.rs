//! T7.1: public mode. Keystone as an OAuth 2.1 authorization server for MCP over HTTP, with a
//! fake GitHub (a small in-process axum server standing in for GitHub's authorize, token and
//! user endpoints) as the upstream sign-in. Driven by `rmcp`'s own OAuth client and by raw HTTP.
//!
//! The public host is `keystone.test`; every client here resolves it to the test server's
//! loopback port, and the base URL is `http://keystone.test:PORT` (production is `https://`).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::common::{Client, call_raw, ok, rl_files};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use keystone::dashboard::json::rows;
use keystone::mcp::auth::{
    self, Allowlist, AuthClock, AuthStore, GithubConfig, GithubEndpoints, PublicConfig, Rate,
    Secret, s256,
};
use keystone::queries;
use keystone::schema;
use keystone::serve::{self, HttpConfig, HttpServer};
use rmcp::ServiceExt;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::auth::AuthorizationManager;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value as Json, json};

const HOST: &str = "keystone.test";
const GH_CLIENT_ID: &str = "test-gh-client";
const GH_SECRET: &str = "test-gh-secret";
const CALLBACK: &str = "https://client.example/callback";
/// The client-address header the test servers trust (production: `CF-Connecting-IP`).
const IP_HEADER: &str = "x-test-client-ip";

// The fake GitHub ---------------------------------------------------------------------------------

/// A fake GitHub user: (numeric id, login).
type GhUser = (u64, String);

#[derive(Default)]
struct FakeGithub {
    /// Who signs in next: (numeric id, login).
    user: Mutex<(u64, String)>,
    /// The profile name `/user` reports next: `None` omits the field (a response from
    /// before names existed), `Some(None)` reports `null`, `Some(Some(name))` a name (#74).
    name: Mutex<Option<Option<String>>>,
    /// GitHub code -> (user, PKCE challenge).
    codes: Mutex<HashMap<String, (GhUser, String)>>,
    /// GitHub access token -> user.
    tokens: Mutex<HashMap<String, (u64, String)>>,
    n: AtomicU64,
    /// The client metadata document served under /meta/.
    cimd: Mutex<Option<Json>>,
    /// Fetches of metadata documents.
    cimd_hits: AtomicU64,
}

async fn gh_authorize(
    State(gh): State<Arc<FakeGithub>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if q.get("client_id").map(String::as_str) != Some(GH_CLIENT_ID)
        || q.get("code_challenge_method").map(String::as_str) != Some("S256")
        || q.get("response_type").map(String::as_str) != Some("code")
    {
        return (StatusCode::BAD_REQUEST, "bad authorize request").into_response();
    }
    let code = format!("ghcode{}", gh.n.fetch_add(1, Ordering::SeqCst));
    let user = gh.user.lock().unwrap().clone();
    gh.codes
        .lock()
        .unwrap()
        .insert(code.clone(), (user, q["code_challenge"].clone()));
    let mut to = url::Url::parse(&q["redirect_uri"]).unwrap();
    to.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &q["state"]);
    (StatusCode::FOUND, [("location", to.to_string())]).into_response()
}

async fn gh_token(
    State(gh): State<Arc<FakeGithub>>,
    Form(f): Form<HashMap<String, String>>,
) -> Response {
    if f.get("client_id").map(String::as_str) != Some(GH_CLIENT_ID)
        || f.get("client_secret").map(String::as_str) != Some(GH_SECRET)
    {
        return axum::Json(json!({"error": "incorrect_client_credentials"})).into_response();
    }
    let Some((user, challenge)) = gh.codes.lock().unwrap().remove(&f["code"]) else {
        return axum::Json(json!({"error": "bad_verification_code"})).into_response();
    };
    if s256(f.get("code_verifier").map_or("", String::as_str)) != challenge {
        return axum::Json(json!({"error": "bad_verification_code"})).into_response();
    }
    let token = format!("gho_{}", gh.n.fetch_add(1, Ordering::SeqCst));
    gh.tokens.lock().unwrap().insert(token.clone(), user);
    axum::Json(json!({"access_token": token, "token_type": "bearer", "scope": ""})).into_response()
}

async fn gh_user(State(gh): State<Arc<FakeGithub>>, headers: HeaderMap) -> Response {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    match gh.tokens.lock().unwrap().get(token).cloned() {
        Some((id, login)) => {
            let mut v = json!({"id": id, "login": login, "type": "User"});
            if let Some(name) = gh.name.lock().unwrap().clone() {
                v["name"] = name.map_or(Json::Null, |n| json!(n));
            }
            axum::Json(v).into_response()
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn gh_cimd(
    State(gh): State<Arc<FakeGithub>>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    gh.cimd_hits.fetch_add(1, Ordering::SeqCst);
    // Slow enough that concurrent authorization requests overlap the fetch.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let Some(mut doc) = gh.cimd.lock().unwrap().clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = doc["client_id"].as_str().unwrap().to_string();
    let id = format!("{}{name}", &id[..id.rfind('/').unwrap() + 1]);
    doc["client_id"] = json!(id);
    if name.ends_with(".txt") {
        ([("content-type", "text/plain")], doc.to_string()).into_response()
    } else {
        axum::Json(doc).into_response()
    }
}

async fn start_github() -> (SocketAddr, Arc<FakeGithub>) {
    let gh = Arc::new(FakeGithub::default());
    let app = Router::new()
        .route("/login/oauth/authorize", get(gh_authorize))
        .route("/login/oauth/access_token", post(gh_token))
        .route("/user", get(gh_user))
        .route("/meta/{name}", get(gh_cimd))
        .route("/{name}", get(gh_cimd))
        .with_state(gh.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, gh)
}

// The server under test ---------------------------------------------------------------------------

struct Public {
    server: HttpServer,
    base: String,
    /// The fake clock's offset from real time, in seconds.
    offset: Arc<AtomicI64>,
    gh_addr: SocketAddr,
    gh: Arc<FakeGithub>,
    http: reqwest::Client,
}

/// A port that was free a moment ago. Another test may bind it before the server does (every
/// test shares this process and binds port 0), so [`start_with`] retries on a bind failure.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn client_for(port: u16, host: &str) -> reqwest::Client {
    reqwest::Client::builder()
        .resolve(host, SocketAddr::from(([127, 0, 0, 1], port)))
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        // Below the shortest server idle timeout a test sets, so a pooled connection is never
        // one the server has just closed.
        .pool_idle_timeout(Duration::from_millis(300))
        .build()
        .unwrap()
}

fn github_config(gh: SocketAddr) -> GithubConfig {
    GithubConfig {
        client_id: GH_CLIENT_ID.into(),
        client_secret: Secret::new(GH_SECRET),
        endpoints: GithubEndpoints {
            authorize: format!("http://{gh}/login/oauth/authorize"),
            token: format!("http://{gh}/login/oauth/access_token"),
            user: format!("http://{gh}/user"),
        },
    }
}

async fn start(dir: &Path) -> Public {
    start_with(dir, HOST, |_, _| {}).await
}

async fn start_with(dir: &Path, host: &str, f: impl FnOnce(&mut HttpConfig, SocketAddr)) -> Public {
    let (gh_addr, gh) = start_github().await;
    let offset = Arc::new(AtomicI64::new(0));
    let clock = {
        let offset = offset.clone();
        AuthClock::new(move || AuthClock::system().now() + offset.load(Ordering::SeqCst))
    };
    let mut public = PublicConfig::new(host);
    public.github = Some(github_config(gh_addr));
    public.clock = clock;
    // Every test client is 127.0.0.1: the limits are generous unless a test sets its own, and a
    // test may name its client with `x-test-client-ip`.
    public.client_ip_header = Some(IP_HEADER.into());
    public.limits.flows = Rate::new(10_000, Duration::from_millis(1));
    public.limits.register = Rate::new(10_000, Duration::from_millis(1));
    public.limits.calls = Rate::new(10_000, Duration::from_millis(1));
    public.limits.mcp_inits = Rate::new(10_000, Duration::from_millis(1));
    public.limits.flows_per_client = 1000;
    let mut template = HttpConfig::new(dir);
    template.public = Some(public);
    f(&mut template, gh_addr);
    // The base URL names the port, so the port is chosen before the server binds it.
    for _ in 0..20 {
        let port = free_port();
        let base = format!("http://{host}:{port}");
        let mut cfg = template.clone();
        cfg.addr = SocketAddr::from(([127, 0, 0, 1], port));
        cfg.public.as_mut().unwrap().base_url = Some(base.clone());
        match serve::start(cfg).await {
            Ok(server) => {
                return Public {
                    server,
                    base,
                    offset,
                    gh_addr,
                    gh,
                    http: client_for(port, host),
                };
            }
            // Taken by another test between `free_port` and the bind: pick another.
            Err(e) if e.to_string().starts_with("cannot listen on") => continue,
            Err(e) => panic!("{e}"),
        }
    }
    panic!("no free port after 20 tries");
}

impl Public {
    fn advance(&self, secs: i64) {
        self.offset.fetch_add(secs, Ordering::SeqCst);
    }

    fn signs_in_next(&self, id: u64, login: &str) {
        *self.gh.user.lock().unwrap() = (id, login.to_string());
        *self.gh.name.lock().unwrap() = None;
    }

    /// Like [`Public::signs_in_next`], but `/user` also reports this profile name (a `null`
    /// reports the field with no name).
    fn signs_in_next_named(&self, id: u64, login: &str, name: Option<&str>) {
        *self.gh.user.lock().unwrap() = (id, login.to_string());
        *self.gh.name.lock().unwrap() = Some(name.map(str::to_string));
    }
}

// A browser: follows nothing by itself, keeps keystone.test's cookies. ----------------------------

struct Browser {
    http: reqwest::Client,
    host: String,
    jar: Mutex<HashMap<String, String>>,
    /// The address this browser claims through the trusted client-address header.
    ip: Option<String>,
}

impl Browser {
    fn new(p: &Public) -> Self {
        Self {
            http: p.http.clone(),
            host: url::Url::parse(&p.base)
                .unwrap()
                .host_str()
                .unwrap()
                .to_string(),
            jar: Mutex::default(),
            ip: None,
        }
    }

    fn at(p: &Public, ip: &str) -> Self {
        Self {
            ip: Some(ip.into()),
            ..Self::new(p)
        }
    }

    fn with_ip(&self, req: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
        match &self.ip {
            Some(ip) if url::Url::parse(url).unwrap().host_str() == Some(self.host.as_str()) => {
                req.header(IP_HEADER, ip)
            }
            _ => req,
        }
    }

    fn cookie_header(&self, url: &str) -> Option<String> {
        let host = url::Url::parse(url)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string();
        let jar = self.jar.lock().unwrap();
        (host == self.host && !jar.is_empty()).then(|| {
            jar.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    fn keep(&self, res: &reqwest::Response) {
        for v in res.headers().get_all("set-cookie") {
            let v = v.to_str().unwrap();
            assert!(
                v.contains("HttpOnly") && v.contains("Secure") && v.contains("SameSite=Lax"),
                "{v}"
            );
            let (kv, _) = v.split_once(';').unwrap();
            let (k, val) = kv.split_once('=').unwrap();
            if v.contains("Max-Age=0") {
                self.jar.lock().unwrap().remove(k);
            } else {
                self.jar.lock().unwrap().insert(k.into(), val.into());
            }
        }
    }

    async fn get(&self, url: &str) -> reqwest::Response {
        let mut req = self.with_ip(self.http.get(url), url);
        if let Some(c) = self.cookie_header(url) {
            req = req.header("cookie", c);
        }
        let res = req.send().await.unwrap();
        self.keep(&res);
        res
    }

    async fn post_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
        origin: Option<&str>,
    ) -> reqwest::Response {
        let mut req = self.with_ip(self.http.post(url).form(form), url);
        if let Some(c) = self.cookie_header(url) {
            req = req.header("cookie", c);
        }
        if let Some(o) = origin {
            req = req.header("origin", o);
        }
        let res = req.send().await.unwrap();
        self.keep(&res);
        res
    }

    /// A form POST with exactly these extra headers (e.g. `Origin: null` and the
    /// `Sec-Fetch-Site` a browser would send).
    async fn post_form_with(
        &self,
        url: &str,
        form: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> reqwest::Response {
        let mut req = self.with_ip(self.http.post(url).form(form), url);
        if let Some(c) = self.cookie_header(url) {
            req = req.header("cookie", c);
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = req.send().await.unwrap();
        self.keep(&res);
        res
    }

    fn forget(&self) {
        self.jar.lock().unwrap().clear();
    }
}

fn location(res: &reqwest::Response) -> String {
    assert_eq!(res.status(), StatusCode::FOUND, "{res:?}");
    res.headers()["location"].to_str().unwrap().to_string()
}

/// Where the consent answer sends the browser: never a redirect (Chromium would apply the
/// consent page's `form-action` to every hop after it), but a page with a refresh and a link.
fn continued(res: &reqwest::Response) -> String {
    assert_eq!(res.status(), StatusCode::OK, "{res:?}");
    assert!(res.headers().get("location").is_none(), "{res:?}");
    let refresh = res.headers()["refresh"].to_str().unwrap();
    refresh
        .strip_prefix("0;url=")
        .unwrap_or_else(|| panic!("refresh header {refresh}"))
        .to_string()
}

fn query_of(url: &str) -> HashMap<String, String> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// The consent page's CSRF token.
fn csrf_of(html: &str) -> String {
    let i = html.find("name=\"csrf\" value=\"").expect("consent form") + 19;
    html[i..i + html[i..].find('"').unwrap()].to_string()
}

/// Walks a browser through an authorization URL: Keystone, GitHub (as `user`), back to
/// Keystone's consent page. Returns the consent page's HTML.
async fn to_consent(p: &Public, b: &Browser, authorize_url: &str, user: (u64, &str)) -> String {
    p.signs_in_next(user.0, user.1);
    let res = b.get(authorize_url).await;
    let to_github = location(&res);
    assert!(
        to_github.starts_with(&format!("http://{}/login/oauth/authorize?", p.gh_addr)),
        "{to_github}"
    );
    let gq = query_of(&to_github);
    assert_eq!(
        gq["code_challenge_method"], "S256",
        "GitHub is asked with PKCE"
    );
    let back = location(&b.get(&to_github).await);
    assert!(
        back.starts_with(&format!("{}/oauth/github/callback?", p.base)),
        "{back}"
    );
    let res = b.get(&back).await;
    assert_eq!(res.status(), 200);
    assert!(
        res.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    res.text().await.unwrap()
}

/// Consents (or denies); returns where the browser is sent (the client's redirect URI).
async fn decide(p: &Public, b: &Browser, html: &str, decision: &str, tz: &str) -> String {
    let res = b
        .post_form(
            &format!("{}/oauth/consent", p.base),
            &[("csrf", &csrf_of(html)), ("decision", decision), ("tz", tz)],
            Some(&p.base),
        )
        .await;
    continued(&res)
}

// Raw OAuth client --------------------------------------------------------------------------------

struct OAuthClient {
    id: String,
    redirect: String,
}

async fn register(p: &Public, redirect: &str) -> OAuthClient {
    let res = p
        .http
        .post(format!("{}/oauth/register", p.base))
        .json(&json!({
            "redirect_uris": [redirect],
            "client_name": "Test client",
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let v: Json = res.json().await.unwrap();
    assert_eq!(v["token_endpoint_auth_method"], "none");
    assert!(v.get("client_secret").is_none());
    OAuthClient {
        id: v["client_id"].as_str().unwrap().to_string(),
        redirect: redirect.to_string(),
    }
}

static VERIFIERS: AtomicU64 = AtomicU64::new(0);

fn verifier() -> String {
    format!(
        "verifier-{:0>48}",
        VERIFIERS.fetch_add(1, Ordering::SeqCst) + std::process::id() as u64 * 1_000_000
    )
}

fn authorize_url(p: &Public, c: &OAuthClient, challenge: &str, state: &str) -> String {
    let mut u = url::Url::parse(&format!("{}/oauth/authorize", p.base)).unwrap();
    u.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &c.id)
        .append_pair("redirect_uri", &c.redirect)
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("scope", "keystone")
        .append_pair("resource", &format!("{}/mcp", p.base));
    u.to_string()
}

/// Signs `user` in through the whole flow; returns the code and its verifier.
async fn code_for(p: &Public, c: &OAuthClient, user: (u64, &str), tz: &str) -> (String, String) {
    let v = verifier();
    let b = Browser::new(p);
    let html = to_consent(p, &b, &authorize_url(p, c, &s256(&v), "st-1"), user).await;
    assert!(html.contains("Test client"), "{html}");
    assert!(
        html.contains("client.example"),
        "the redirect host is shown: {html}"
    );
    let to = decide(p, &b, &html, "allow", tz).await;
    assert!(to.starts_with(&c.redirect), "{to}");
    let q = query_of(&to);
    assert_eq!(q["state"], "st-1");
    assert_eq!(q["iss"], p.base, "RFC 9207 iss");
    assert!(
        b.jar.lock().unwrap().is_empty(),
        "the flow cookie is cleared"
    );
    (q["code"].clone(), v)
}

#[derive(Debug, Clone)]
struct Tokens {
    access: String,
    refresh: String,
}

async fn token_request(p: &Public, form: &[(&str, &str)]) -> (StatusCode, Json) {
    let res = p
        .http
        .post(format!("{}/oauth/token", p.base))
        .form(form)
        .send()
        .await
        .unwrap();
    let status = res.status();
    if status == 200 {
        assert_eq!(res.headers()["cache-control"], "no-store");
    }
    (status, res.json().await.unwrap())
}

async fn redeem(p: &Public, c: &OAuthClient, code: &str, verifier: &str) -> (StatusCode, Json) {
    let resource = format!("{}/mcp", p.base);
    token_request(
        p,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &c.redirect),
            ("client_id", &c.id),
            ("code_verifier", verifier),
            ("resource", &resource),
        ],
    )
    .await
}

fn tokens(v: &Json) -> Tokens {
    assert_eq!(v["token_type"], "Bearer", "{v}");
    assert!(v["expires_in"].as_i64().unwrap() > 0);
    Tokens {
        access: v["access_token"].as_str().unwrap().into(),
        refresh: v["refresh_token"].as_str().unwrap().into(),
    }
}

async fn sign_in(p: &Public, c: &OAuthClient, user: (u64, &str)) -> Tokens {
    let (code, v) = code_for(p, c, user, "").await;
    let (status, body) = redeem(p, c, &code, &v).await;
    assert_eq!(status, 200, "{body}");
    tokens(&body)
}

async fn refresh(p: &Public, c: &OAuthClient, refresh: &str) -> (StatusCode, Json) {
    token_request(
        p,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", &c.id),
        ],
    )
    .await
}

// MCP ---------------------------------------------------------------------------------------------

async fn mcp(p: &Public, token: &str) -> Client {
    let cfg =
        StreamableHttpClientTransportConfig::with_uri(format!("{}/mcp", p.base)).auth_header(token);
    let transport = StreamableHttpClientTransport::with_client(p.http.clone(), cfg);
    tokio::time::timeout(Duration::from_secs(30), ().serve(transport))
        .await
        .expect("initialize timed out")
        .unwrap()
}

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"raw","version":"0"}}}"#;

/// A raw `initialize` POST to `/mcp` with the given headers.
async fn post_mcp(p: &Public, headers: &[(&str, &str)]) -> reqwest::Response {
    let mut req = p
        .http
        .post(format!("{}/mcp", p.base))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(INIT);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.send().await.unwrap()
}

async fn status_with_token(p: &Public, token: &str) -> (StatusCode, String) {
    let res = post_mcp(p, &[("authorization", &format!("Bearer {token}"))]).await;
    let status = res.status();
    let challenge = res
        .headers()
        .get("www-authenticate")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    (status, challenge)
}

/// Opens a student's store after the server has released it.
fn read_store(path: &Path) -> (String, Vec<Json>) {
    let (db, meta) = schema::open_read_only(path).unwrap();
    let mut conn = db.connect().unwrap();
    let concepts = rows(
        &queries::LIST_CONCEPTS
            .run(&mut conn, Default::default())
            .unwrap(),
    );
    (meta.timezone, concepts)
}

fn concept(id: &str) -> Json {
    json!({"concepts": [{"id": id, "name": format!("Concept {id}"), "description": "", "prerequisites": [], "materials": []}]})
}

// Tests -------------------------------------------------------------------------------------------

/// Done when: a client signs in through the fake provider (discovery from the 401, DCR,
/// authorize, PKCE, token) with rmcp's own OAuth client, and lands in that account's `.rl`.
#[tokio::test(flavor = "multi_thread")]
async fn rmcp_client_signs_in_through_github_and_lands_in_its_own_store() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;

    // Unauthenticated: 401 with the challenge pointing at the resource metadata.
    let res = post_mcp(&p, &[]).await;
    assert_eq!(res.status(), 401);
    let challenge = res.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        challenge.contains(&format!(
            "resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
            p.base
        )),
        "{challenge}"
    );

    let mut m = AuthorizationManager::new(format!("{}/mcp", p.base).as_str())
        .await
        .unwrap();
    m.with_client(p.http.clone()).unwrap();
    let found = m
        .resolve_metadata_from_challenge(Some(&challenge))
        .await
        .unwrap();
    assert!(found.source.is_discovered(), "{:?}", found.source);
    m.set_metadata(found.metadata);
    let redirect = "http://localhost:4567/callback";
    m.register_client("rmcp test client", redirect, &["keystone"])
        .await
        .unwrap();
    let url = m.get_authorization_url(&["keystone"]).await.unwrap();
    let q = query_of(&url);
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["resource"], format!("{}/mcp", p.base));

    let b = Browser::new(&p);
    let html = to_consent(&p, &b, &url, (1001, "ann")).await;
    assert!(html.contains("rmcp test client") && html.contains("@ann") && html.contains("gh-1001"));
    assert!(
        html.contains("your own computer"),
        "loopback redirect warning"
    );
    let back = decide(&p, &b, &html, "allow", "Asia/Kolkata").await;
    let q = query_of(&back);
    m.exchange_code_for_token_with_issuer(
        &q["code"],
        &q["state"],
        q.get("iss").map(String::as_str),
    )
    .await
    .unwrap();
    let token = m.get_access_token().await.unwrap();
    assert!(token.starts_with("ksa_"), "{token}");

    let client = mcp(&p, &token).await;
    let added_r = call_raw(&client, "add_concepts", concept("fractions")).await;
    let added = added_r
        .structured_content
        .clone()
        .expect("structured content");
    assert_eq!(added_r.is_error, Some(false), "{added}");
    // The public-mode dashboard_url on a real MCP result: the configured base (this fixture's
    // http loopback stand-in for https://keystone.test) plus the signed-in student's page.
    // Text: block 0 is exactly the JSON, block 1 is exactly the Dashboard line naming it.
    assert_eq!(
        added["dashboard_url"],
        format!("{}/students/gh-1001", p.base)
    );
    let texts: Vec<&str> = added_r
        .content
        .iter()
        .map(|c| c.as_text().unwrap().text.as_str())
        .collect();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert_eq!(texts[0], added.to_string());
    assert_eq!(texts[1], format!("Dashboard: {}/students/gh-1001", p.base));
    let link = added["new_concepts"][0]["links"]["page"].as_str().unwrap();
    assert_eq!(
        link,
        format!("{}/students/gh-1001?concept=fractions", p.base)
    );
    let progress = ok(&client, "progress", json!({})).await;
    assert_eq!(progress["concepts"]["total"], 1);

    // rmcp's refresh works against the rotation, and the new token is good.
    m.refresh_token().await.unwrap();
    let rotated = m.get_access_token().await.unwrap();
    assert_ne!(rotated, token);
    let again = mcp(&p, &rotated).await;
    assert_eq!(
        ok(&again, "progress", json!({})).await["concepts"]["total"],
        1
    );

    client.cancel().await.unwrap();
    again.cancel().await.unwrap();
    p.server.shutdown().await.unwrap();
    assert_eq!(rl_files(dir.path()), ["gh-1001.rl"]);
    let (tz, concepts) = read_store(&dir.path().join("gh-1001.rl"));
    assert_eq!(tz, "Asia/Kolkata", "the zone chosen at sign-in");
    assert_eq!(concepts.len(), 1);
    // The auth store is out of the student list and holds no token in the clear.
    let auth = std::fs::read(dir.path().join(".auth/auth.rl")).unwrap();
    for secret in [token.as_str(), rotated.as_str()] {
        assert!(
            !auth.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "a token is stored in the clear"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn metadata_documents_have_the_required_fields() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let get = |path: &str| {
        let url = format!("{}{path}", p.base);
        let http = p.http.clone();
        async move {
            let res = http.get(url).send().await.unwrap();
            assert_eq!(res.status(), 200);
            assert!(
                res.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with("application/json")
            );
            res.json::<Json>().await.unwrap()
        }
    };
    // RFC 9728: resource (the URL the document is for) and authorization_servers.
    let prm = get("/.well-known/oauth-protected-resource/mcp").await;
    assert_eq!(prm["resource"], format!("{}/mcp", p.base));
    assert_eq!(prm["authorization_servers"], json!([p.base]));
    assert_eq!(prm["scopes_supported"], json!(["keystone"]));
    assert_eq!(prm["bearer_methods_supported"], json!(["header"]));
    assert!(
        !prm["scopes_supported"]
            .as_array()
            .unwrap()
            .contains(&json!("offline_access"))
    );
    let root = get("/.well-known/oauth-protected-resource").await;
    assert_eq!(root["resource"], p.base);
    assert_eq!(root["authorization_servers"], json!([p.base]));
    // RFC 8414 required: issuer, authorization_endpoint, token_endpoint (code flow),
    // response_types_supported; and what the MCP spec and claude.ai look for.
    let asm = get("/.well-known/oauth-authorization-server").await;
    assert_eq!(
        asm["issuer"], p.base,
        "issuer is the identifier the URL was built from"
    );
    assert_eq!(
        asm["authorization_endpoint"],
        format!("{}/oauth/authorize", p.base)
    );
    assert_eq!(asm["token_endpoint"], format!("{}/oauth/token", p.base));
    assert_eq!(
        asm["registration_endpoint"],
        format!("{}/oauth/register", p.base)
    );
    assert_eq!(
        asm["revocation_endpoint"],
        format!("{}/oauth/revoke", p.base)
    );
    assert_eq!(asm["response_types_supported"], json!(["code"]));
    assert_eq!(asm["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(
        asm["grant_types_supported"],
        json!(["authorization_code", "refresh_token"])
    );
    assert_eq!(
        asm["token_endpoint_auth_methods_supported"],
        json!(["none"])
    );
    assert_eq!(asm["authorization_response_iss_parameter_supported"], true);
    assert_eq!(asm["client_id_metadata_document_supported"], false);
    assert!(
        asm["scopes_supported"]
            .as_array()
            .unwrap()
            .contains(&json!("keystone"))
    );
    // The 401's challenge.
    let res = post_mcp(&p, &[]).await;
    assert_eq!(res.status(), 401);
    let c = res.headers()["www-authenticate"].to_str().unwrap();
    assert!(c.starts_with("Bearer "), "{c}");
    assert!(c.contains("scope=\"keystone\""), "{c}");
    assert!(!c.contains("error="), "no error code without a token: {c}");
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_expired_forged_and_revoked_tokens_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let t = sign_in(&p, &c, (7, "tess")).await;
    assert_eq!(status_with_token(&p, &t.access).await.0, 200);

    // None, another scheme, malformed, forged.
    assert_eq!(post_mcp(&p, &[]).await.status(), 401);
    assert_eq!(
        post_mcp(&p, &[("authorization", "Basic dXNlcjpwYXNz")])
            .await
            .status(),
        401
    );
    assert_eq!(
        post_mcp(&p, &[("authorization", "Bearer a b")])
            .await
            .status(),
        400
    );
    let forged = format!("ksa_{}", "A".repeat(43));
    let (status, challenge) = status_with_token(&p, &forged).await;
    assert_eq!(status, 401);
    assert!(challenge.contains("error=\"invalid_token\""), "{challenge}");
    // A refresh token is not an access token.
    assert_eq!(status_with_token(&p, &t.refresh).await.0, 401);
    // Tokens only in the header: a query string token is ignored (and the query refused).
    let res = p
        .http
        .post(format!("{}/mcp?access_token={}", p.base, t.access))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(INIT)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    // Expired: an hour later the access token is refused; its refresh token still works.
    p.advance(3601);
    let (status, challenge) = status_with_token(&p, &t.access).await;
    assert_eq!(status, 401);
    assert!(challenge.contains("invalid_token"), "{challenge}");
    let (s, body) = refresh(&p, &c, &t.refresh).await;
    assert_eq!(s, 200, "{body}");
    let fresh = tokens(&body);
    assert_eq!(status_with_token(&p, &fresh.access).await.0, 200);

    // Revoked (RFC 7009): the whole family goes.
    let res = p
        .http
        .post(format!("{}/oauth/revoke", p.base))
        .form(&[("token", fresh.refresh.as_str()), ("client_id", &c.id)])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(status_with_token(&p, &fresh.access).await.0, 401);
    assert_eq!(refresh(&p, &c, &fresh.refresh).await.0, 400);
    p.server.shutdown().await.unwrap();
}

/// A token is bound to the resource it was issued for: the same auth store behind another
/// public host (another resource) refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_for_another_resource_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let auth_store = dir.path().join("shared-auth.rl");
    let a = {
        let auth_store = auth_store.clone();
        start_with(dir.path(), "a.keystone.test", move |cfg, _| {
            cfg.public.as_mut().unwrap().auth_store = Some(auth_store);
        })
        .await
    };
    let a_base = a.base.clone();
    let c = OAuthClient {
        id: {
            let res = a
                .http
                .post(format!("{}/oauth/register", a.base))
                .json(&json!({"redirect_uris": [CALLBACK]}))
                .send()
                .await
                .unwrap();
            res.json::<Json>().await.unwrap()["client_id"]
                .as_str()
                .unwrap()
                .to_string()
        },
        redirect: CALLBACK.into(),
    };
    // The authorization request is refused for a resource that is not this server.
    let v = verifier();
    let url = authorize_url(&a, &c, &s256(&v), "s").replace(
        &url::form_urlencoded::byte_serialize(format!("{a_base}/mcp").as_bytes())
            .collect::<String>(),
        &url::form_urlencoded::byte_serialize(b"https://other.example/mcp").collect::<String>(),
    );
    let to = location(&Browser::new(&a).get(&url).await);
    assert!(to.starts_with(CALLBACK), "{to}");
    assert_eq!(query_of(&to)["error"], "invalid_target");

    // A token for a.keystone.test ...
    let browser = Browser::new(&a);
    a.signs_in_next(5, "five");
    let html = to_consent(
        &a,
        &browser,
        &authorize_url(&a, &c, &s256(&v), "s"),
        (5, "five"),
    )
    .await;
    let q = query_of(&decide(&a, &browser, &html, "allow", "").await);
    let t = tokens(&redeem(&a, &c, &q["code"], &v).await.1);
    // ... a token request naming another resource is refused too.
    assert_eq!(status_with_token(&a, &t.access).await.0, 200);
    a.server.shutdown().await.unwrap();

    // ... is refused by b.keystone.test, whose resource it is not.
    let b = start_with(dir.path(), "b.keystone.test", move |cfg, _| {
        cfg.public.as_mut().unwrap().auth_store = Some(auth_store);
    })
    .await;
    let (status, challenge) = status_with_token(&b, &t.access).await;
    assert_eq!(status, 401);
    assert!(
        challenge.contains("not issued for this resource"),
        "{challenge}"
    );
    // And its refresh token cannot be turned into one for b either.
    let (s, body) = token_request(
        &b,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &t.refresh),
            ("client_id", &c.id),
            ("resource", &format!("{}/mcp", b.base)),
        ],
    )
    .await;
    assert_eq!(s, 400, "{body}");
    b.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn codes_are_single_use_and_a_reused_code_revokes_its_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let (code, v) = code_for(&p, &c, (11, "eleven"), "").await;
    let (s, body) = redeem(&p, &c, &code, &v).await;
    assert_eq!(s, 200, "{body}");
    let t = tokens(&body);
    assert_eq!(status_with_token(&p, &t.access).await.0, 200);
    let (s, body) = redeem(&p, &c, &code, &v).await;
    assert_eq!(s, 400);
    assert_eq!(body["error"], "invalid_grant");
    // The code was stolen and replayed: what it produced is revoked.
    assert_eq!(status_with_token(&p, &t.access).await.0, 401);
    assert_eq!(refresh(&p, &c, &t.refresh).await.0, 400);

    // A code expires after a minute.
    let (code, v) = code_for(&p, &c, (11, "eleven"), "").await;
    p.advance(61);
    let (s, body) = redeem(&p, &c, &code, &v).await;
    assert_eq!(
        (s, body["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_grant"))
    );
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pkce_and_redirect_uri_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let b = Browser::new(&p);
    let v = verifier();
    let good = authorize_url(&p, &c, &s256(&v), "s1");

    // An unregistered redirect URI is never redirected to: an error page.
    let evil = good.replace(
        &url::form_urlencoded::byte_serialize(CALLBACK.as_bytes()).collect::<String>(),
        &url::form_urlencoded::byte_serialize(b"https://evil.example/callback").collect::<String>(),
    );
    let res = b.get(&evil).await;
    assert_eq!(res.status(), 400);
    assert!(res.headers().get("location").is_none());
    // A trailing slash is another URI.
    let slash = good.replace(
        &url::form_urlencoded::byte_serialize(CALLBACK.as_bytes()).collect::<String>(),
        &url::form_urlencoded::byte_serialize(format!("{CALLBACK}/").as_bytes())
            .collect::<String>(),
    );
    assert_eq!(b.get(&slash).await.status(), 400);
    // An unknown client: an error page.
    assert_eq!(b.get(&good.replace(&c.id, "kc_nobody")).await.status(), 400);

    // No PKCE, or plain: refused back to the client with state.
    for (from, to) in [
        ("&code_challenge_method=S256", ""),
        (
            "&code_challenge_method=S256",
            "&code_challenge_method=plain",
        ),
    ] {
        let url = good.replace(from, to);
        let back = location(&b.get(&url).await);
        let q = query_of(&back);
        assert!(back.starts_with(CALLBACK), "{back}");
        assert_eq!(q["error"], "invalid_request", "{back}");
        assert_eq!(q["state"], "s1");
        assert_eq!(q["iss"], p.base);
    }
    // A repeated parameter is refused.
    assert_eq!(b.get(&format!("{good}&state=again")).await.status(), 400);

    // The wrong verifier is refused, and burns the code.
    let (code, v) = code_for(&p, &c, (21, "pk"), "").await;
    let (s, body) = redeem(&p, &c, &code, &verifier()).await;
    assert_eq!(s, 400);
    assert_eq!(body["error"], "invalid_grant");
    assert_eq!(body["error_description"], "PKCE verification failed");
    assert_eq!(redeem(&p, &c, &code, &v).await.0, 400, "one guess per code");
    // A malformed verifier.
    let (code, _) = code_for(&p, &c, (21, "pk"), "").await;
    assert_eq!(redeem(&p, &c, &code, "short").await.0, 400);

    // A redirect_uri at the token endpoint other than the authorization request's.
    let (code, v) = code_for(&p, &c, (21, "pk"), "").await;
    let other = OAuthClient {
        id: c.id.clone(),
        redirect: "https://client.example/other".into(),
    };
    let (s, body) = redeem(&p, &other, &code, &v).await;
    assert_eq!(s, 400);
    assert_eq!(
        body["error_description"],
        "redirect_uri does not match the authorization request"
    );

    // Another client cannot redeem it.
    let (code, v) = code_for(&p, &c, (21, "pk"), "").await;
    let c2 = register(&p, CALLBACK).await;
    let (s, body) = redeem(&p, &c2, &code, &v).await;
    assert_eq!(
        (s, body["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_grant"))
    );

    // Deny: access_denied back to the client.
    let html = to_consent(&p, &b, &good, (21, "pk")).await;
    let q = query_of(&decide(&p, &b, &html, "deny", "").await);
    assert_eq!(q["error"], "access_denied");
    assert!(!q.contains_key("code"));

    // The consent form needs its CSRF token, the flow cookie and our own origin.
    let html = to_consent(&p, &b, &good, (21, "pk")).await;
    let consent = format!("{}/oauth/consent", p.base);
    let csrf = csrf_of(&html);
    let res = b
        .post_form(
            &consent,
            &[("csrf", &csrf), ("decision", "allow")],
            Some("https://evil.example"),
        )
        .await;
    assert_eq!(res.status(), 403);
    let res = b
        .post_form(
            &consent,
            &[("csrf", "forged"), ("decision", "allow")],
            Some(&p.base),
        )
        .await;
    assert_eq!(res.status(), 403);
    let stranger = Browser::new(&p);
    let res = stranger
        .post_form(&consent, &[("csrf", &csrf), ("decision", "allow")], None)
        .await;
    assert_eq!(res.status(), 400, "another browser has no flow");
    // A bad zone re-renders the page and keeps the flow.
    let res = b
        .post_form(
            &consent,
            &[("csrf", &csrf), ("decision", "allow"), ("tz", "Mars/Base")],
            None,
        )
        .await;
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("unknown time zone"));
    let back = continued(
        &b.post_form(
            &consent,
            &[("csrf", &csrf), ("decision", "allow"), ("tz", "UTC")],
            None,
        )
        .await,
    );
    assert!(query_of(&back).contains_key("code"));

    // GitHub's callback without this browser's flow cookie is refused (login CSRF).
    p.signs_in_next(21, "pk");
    let to_github = location(&b.get(&good).await);
    let back = location(&b.get(&to_github).await);
    let res = Browser::new(&p).get(&back).await;
    assert_eq!(res.status(), 400);
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn refresh_tokens_rotate_and_reuse_revokes_the_family() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let t1 = sign_in(&p, &c, (31, "rot")).await;
    let (s, body) = refresh(&p, &c, &t1.refresh).await;
    assert_eq!(s, 200, "{body}");
    let t2 = tokens(&body);
    assert_ne!(t2.refresh, t1.refresh);
    assert_ne!(t2.access, t1.access);
    assert_eq!(status_with_token(&p, &t2.access).await.0, 200);
    let (s, body) = refresh(&p, &c, &t2.refresh).await;
    assert_eq!(s, 200, "{body}");
    let t3 = tokens(&body);

    // Another client cannot use it.
    let c2 = register(&p, CALLBACK).await;
    assert_eq!(refresh(&p, &c2, &t3.refresh).await.0, 400);

    // t1's refresh token again, past its 10 s grace window: reuse. The family is revoked, the
    // newest tokens included.
    p.advance(11);
    let (s, body) = refresh(&p, &c, &t1.refresh).await;
    assert_eq!(s, 400);
    assert_eq!(body["error"], "invalid_grant");
    assert_eq!(status_with_token(&p, &t3.access).await.0, 401);
    let (s, body) = refresh(&p, &c, &t3.refresh).await;
    assert_eq!(
        (s, body["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_grant"))
    );

    // Another family of the same account is untouched.
    let other = sign_in(&p, &c, (31, "rot")).await;
    assert_eq!(status_with_token(&p, &other.access).await.0, 200);
    // A refresh token lasts 30 days.
    p.advance(31 * 86_400);
    assert_eq!(refresh(&p, &c, &other.refresh).await.0, 400);
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn account_a_cannot_reach_account_bs_store_or_dashboard() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let ta = sign_in(&p, &c, (100, "alice")).await;
    let tb = sign_in(&p, &c, (200, "bob")).await;
    let a = mcp(&p, &ta.access).await;
    let b = mcp(&p, &tb.access).await;
    ok(&a, "add_concepts", concept("secret-of-a")).await;
    ok(&b, "add_concepts", concept("bobs")).await;
    let pb = ok(&b, "progress", json!({})).await;
    assert_eq!(pb["concepts"]["total"], 1, "B sees only B's concept");
    let why = call_raw(&b, "why", json!({"concept_id": "secret-of-a"})).await;
    assert_eq!(why.is_error, Some(true));

    // A's MCP session with B's token: the session belongs to A, for every verb.
    let res = post_mcp(&p, &[("authorization", &format!("Bearer {}", ta.access))]).await;
    let session = res.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_string();
    let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"progress","arguments":{}}}"#;
    let notify = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    for (token, body) in [(&ta.access, notify), (&ta.access, call)] {
        p.http
            .post(format!("{}/mcp", p.base))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-06-18")
            .bearer_auth(token)
            .body(body)
            .send()
            .await
            .unwrap();
    }
    let res = p
        .http
        .post(format!("{}/mcp", p.base))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session)
        .header("mcp-protocol-version", "2025-06-18")
        .bearer_auth(&tb.access)
        .body(call)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let body: Json = res.json().await.unwrap();
    assert_eq!(body["code"], "session_not_found");
    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        let res = p
            .http
            .request(method.clone(), format!("{}/mcp", p.base))
            .header("accept", "application/json, text/event-stream")
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-06-18")
            .bearer_auth(&tb.access)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404, "B's {method} on A's session");
    }
    // A's session is still alive for A, and A can end it.
    let res = p
        .http
        .post(format!("{}/mcp", p.base))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session)
        .header("mcp-protocol-version", "2025-06-18")
        .bearer_auth(&ta.access)
        .body(call)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("\"result\""));
    let res = p
        .http
        .delete(format!("{}/mcp", p.base))
        .header("mcp-session-id", &session)
        .header("mcp-protocol-version", "2025-06-18")
        .bearer_auth(&ta.access)
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.status());

    // The per-student URL does not exist in public mode, with any token.
    let res = p
        .http
        .post(format!("{}/students/gh-200/mcp", p.base))
        .bearer_auth(&ta.access)
        .header("content-type", "application/json")
        .body(INIT)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);

    // The dashboard: a browser signed in as A sees A only.
    let browser = Browser::new(&p);
    let api = |path: &str| format!("{}{path}", p.base);
    assert_eq!(browser.get(&api("/api/students")).await.status(), 401);
    // A signed-out click on a dashboard link (the dashboard_url every tool result carries, or a
    // concept page link with ?concept=) goes to sign-in with the page encoded in `next`, and
    // signing in lands back on that same page, query included.
    let to_login = location(
        &browser
            .get(&api("/students/gh-100?concept=fractions"))
            .await,
    );
    assert_eq!(
        to_login,
        api("/auth/login?next=%2Fstudents%2Fgh-100%3Fconcept%3Dfractions"),
        "{to_login}"
    );
    p.signs_in_next(100, "alice");
    let to_github = location(&browser.get(&to_login).await);
    let back = location(&browser.get(&to_github).await);
    let home = location(&browser.get(&back).await);
    assert_eq!(home, api("/students/gh-100?concept=fractions"));
    assert!(
        browser
            .jar
            .lock()
            .unwrap()
            .contains_key(auth::SESSION_COOKIE)
    );
    let students: Json = browser
        .get(&api("/api/students"))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(students["students"], json!(["gh-100"]));
    let mine = browser.get(&api("/api/students/gh-100/concepts")).await;
    assert_eq!(mine.status(), 200);
    assert!(mine.text().await.unwrap().contains("secret-of-a"));
    for path in [
        "/api/students/gh-200/concepts",
        "/api/students/gh-200/concepts/bobs",
        "/api/students/gh-200/answers",
        "/api/students/gh-200/panels",
        "/api/students/gh-200/events",
        "/api/students/gh-300/concepts",
    ] {
        let res = browser.get(&api(path)).await;
        assert_eq!(res.status(), 404, "{path}");
    }
    // An MCP access token is not a dashboard session, and a session is not an MCP token.
    let res = p
        .http
        .get(api("/api/students/gh-200/concepts"))
        .bearer_auth(&tb.access)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    let session_cookie = browser.jar.lock().unwrap()[auth::SESSION_COOKIE].clone();
    assert_eq!(status_with_token(&p, &session_cookie).await.0, 401);

    // /auth/me and signing out (a POST with the CSRF token).
    let me: Json = browser.get(&api("/auth/me")).await.json().await.unwrap();
    assert_eq!(me["student"], "gh-100");
    assert_eq!(me["login"], "alice");
    let res = browser
        .post_form(&api("/auth/logout"), &[("csrf", "forged")], Some(&p.base))
        .await;
    assert_eq!(res.status(), 403);
    let res = browser
        .post_form(
            &api("/auth/logout"),
            &[("csrf", me["csrf"].as_str().unwrap())],
            Some("https://evil.example"),
        )
        .await;
    assert_eq!(res.status(), 403);
    let res = browser
        .post_form(
            &api("/auth/logout"),
            &[("csrf", me["csrf"].as_str().unwrap())],
            Some(&p.base),
        )
        .await;
    assert_eq!(res.status(), 200);
    assert!(browser.jar.lock().unwrap().is_empty());
    // The old cookie is dead server-side too.
    let res = p
        .http
        .get(api("/api/students"))
        .header(
            "cookie",
            format!("{}={session_cookie}", auth::SESSION_COOKIE),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    browser.forget();

    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
    p.server.shutdown().await.unwrap();
    assert_eq!(rl_files(dir.path()), ["gh-100.rl", "gh-200.rl"]);
    let (_, a_concepts) = read_store(&dir.path().join("gh-100.rl"));
    let (_, b_concepts) = read_store(&dir.path().join("gh-200.rl"));
    assert_eq!(a_concepts[0]["id"], "secret-of-a");
    assert_eq!(b_concepts[0]["id"], "bobs");
}

#[tokio::test(flavor = "multi_thread")]
async fn public_mode_without_auth_refuses_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = HttpConfig::new(dir.path());
    cfg.addr = "127.0.0.1:0".parse().unwrap();
    cfg.public = Some(PublicConfig::new(HOST));
    let err = serve::start(cfg).await.err().expect("refused").to_string();
    assert!(err.contains("needs sign-in configured"), "{err}");
    assert!(err.contains("KEYSTONE_GITHUB_CLIENT_ID"), "{err}");
    assert!(rl_files(dir.path()).is_empty());

    // The binary: no GitHub app in the environment, a non-zero exit before listening.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--http",
            "--public-host",
            HOST,
            "--addr",
            "127.0.0.1:0",
            "--data",
        ])
        .arg(dir.path())
        .env_remove("KEYSTONE_GITHUB_CLIENT_ID")
        .env_remove("KEYSTONE_GITHUB_CLIENT_SECRET")
        .env_remove("KEYSTONE_GITHUB_CLIENT_SECRET_FILE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("needs sign-in configured"), "{stderr}");
    // Half a configuration is refused too.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--http",
            "--public-host",
            HOST,
            "--addr",
            "127.0.0.1:0",
            "--data",
        ])
        .arg(dir.path())
        .env("KEYSTONE_GITHUB_CLIENT_ID", "id")
        .env_remove("KEYSTONE_GITHUB_CLIENT_SECRET")
        .env_remove("KEYSTONE_GITHUB_CLIENT_SECRET_FILE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    // Public-mode flags without --public-host, and a bad host, are refused.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--http",
            "--cimd-origin",
            "https://claude.ai",
            "--data",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    for flags in [
        ["--allow-github-id", "1"],
        ["--allow-github-login", "alice"],
        ["--allow-github-file", "/nonexistent"],
        ["--client-ip-header", "cf-connecting-ip"],
    ] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
            .args(["serve", "--http"])
            .args(flags)
            .arg("--data")
            .arg(dir.path())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{flags:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("for --public-host only"),
            "{flags:?}: {stderr}"
        );
    }
    let mut cfg = HttpConfig::new(dir.path());
    let mut public = PublicConfig::new("localhost");
    public.github = Some(github_config("127.0.0.1:9".parse().unwrap()));
    cfg.public = Some(public);
    assert!(serve::start(cfg).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_origins_and_healthz() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let port = p.server.addr().port();
    let loopback = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    // /healthz on the public host and on loopback (the container's health check).
    for url in [
        format!("{}/healthz", p.base),
        format!("http://127.0.0.1:{port}/healthz"),
    ] {
        let res = if url.contains("127.0.0.1") {
            loopback.get(&url).send().await.unwrap()
        } else {
            p.http.get(&url).send().await.unwrap()
        };
        assert_eq!(res.status(), 200, "{url}");
        let v: Json = res.json().await.unwrap();
        assert_eq!(v["status"], "ok");
        assert_eq!(v["commit"], auth::COMMIT);
        assert!(!auth::COMMIT.is_empty());
    }
    // Nothing else on loopback, nor on another host.
    for path in [
        "/mcp",
        "/api/students",
        "/",
        "/.well-known/oauth-authorization-server",
    ] {
        let res = loopback
            .get(format!("http://127.0.0.1:{port}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403, "{path}");
    }
    let other = client_for(port, "evil.test");
    for path in [
        "/healthz",
        "/mcp",
        "/.well-known/oauth-protected-resource/mcp",
        "/oauth/authorize",
    ] {
        let res = other
            .get(format!("http://evil.test:{port}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403, "{path}");
    }
    // A browser Origin other than our own on /mcp.
    let res = post_mcp(&p, &[("origin", "https://evil.example")]).await;
    assert_eq!(res.status(), 403);
    // `null` on /mcp, even same-origin (only the forms take that).
    let res = post_mcp(&p, &[("origin", "null"), ("sec-fetch-site", "same-origin")]).await;
    assert_eq!(res.status(), 403);
    p.server.shutdown().await.unwrap();
}

/// Client ID Metadata Documents, from a trusted origin only.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_id_metadata_document_client_signs_in() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, gh| {
        cfg.public.as_mut().unwrap().cimd_origins = vec![format!("http://{gh}/meta/")];
    })
    .await;
    let client_id = format!("http://{}/meta/client.json", p.gh_addr);
    *p.gh.cimd.lock().unwrap() = Some(json!({
        "client_id": client_id,
        "client_name": "Metadata client",
        "redirect_uris": ["http://localhost/callback"],
        "grant_types": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_method": "none",
    }));
    let asm: Json = p
        .http
        .get(format!("{}/.well-known/oauth-authorization-server", p.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(asm["client_id_metadata_document_supported"], true);
    // A loopback redirect on any port (Claude Code's).
    let c = OAuthClient {
        id: client_id.clone(),
        redirect: "http://localhost:31337/callback".into(),
    };
    let v = verifier();
    let b = Browser::new(&p);
    let html = to_consent(
        &p,
        &b,
        &authorize_url(&p, &c, &s256(&v), "m"),
        (400, "meta"),
    )
    .await;
    assert!(html.contains("Metadata client") && html.contains(&client_id));
    let q = query_of(&decide(&p, &b, &html, "allow", "").await);
    let (s, body) = redeem(&p, &c, &q["code"], &v).await;
    assert_eq!(s, 200, "{body}");
    assert_eq!(
        status_with_token(&p, body["access_token"].as_str().unwrap())
            .await
            .0,
        200
    );
    // From an untrusted origin, outside the trusted path prefix, or not served as JSON: an
    // error page.
    for (id, why) in [
        (
            "https://untrusted.example/client.json".to_string(),
            "only under trusted",
        ),
        (
            format!("http://{}/other.json", p.gh_addr),
            "only under trusted",
        ),
        (format!("http://{}/meta/doc.txt", p.gh_addr), "not JSON"),
    ] {
        let res = b
            .get(&authorize_url(
                &p,
                &OAuthClient {
                    id: id.clone(),
                    redirect: c.redirect.clone(),
                },
                &s256(&v),
                "m",
            ))
            .await;
        assert_eq!(res.status(), 400, "{id}");
        assert!(res.text().await.unwrap().contains(why), "{id}");
    }
    // Single flight and a cache: a burst of authorization requests for a client not yet seen
    // costs one fetch, and the next request none.
    let burst = OAuthClient {
        id: format!("http://{}/meta/burst.json", p.gh_addr),
        redirect: c.redirect.clone(),
    };
    let before = p.gh.cimd_hits.load(Ordering::SeqCst);
    let url = authorize_url(&p, &burst, &s256(&v), "m");
    let results = futures_join(
        (0..8)
            .map(|_| {
                let http = p.http.clone();
                let url = url.clone();
                async move { http.get(url).send().await.unwrap().status() }
            })
            .collect(),
    )
    .await;
    assert!(
        results.iter().all(|s| *s == StatusCode::FOUND),
        "{results:?}"
    );
    assert_eq!(p.gh.cimd_hits.load(Ordering::SeqCst), before + 1);
    assert_eq!(p.http.get(&url).send().await.unwrap().status(), 302);
    assert_eq!(p.gh.cimd_hits.load(Ordering::SeqCst), before + 1);
    p.server.shutdown().await.unwrap();
}

/// A ChatGPT-shaped metadata document (#78 step 1b): singular preference
/// `private_key_jwt` with plural `["none", "private_key_jwt"]` (ChatGPT's
/// live `client.json`, fetched 2026-12-11). The plural list is
/// authoritative, so `none` is an effective method and the client is
/// accepted and registered as a public client — no JWT verification: it
/// signs in with `none` + PKCE (`redeem` sends no secret), and the AS
/// metadata still advertises only `["none"]` (the server selects `none`).
#[tokio::test(flavor = "multi_thread")]
async fn a_chatgpt_shaped_metadata_document_is_a_public_client() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, gh| {
        cfg.public.as_mut().unwrap().cimd_origins = vec![format!("http://{gh}/meta/")];
    })
    .await;
    let client_id = format!("http://{}/meta/chatgpt.json", p.gh_addr);
    *p.gh.cimd.lock().unwrap() = Some(json!({
        "client_id": client_id,
        "client_name": "ChatGPT",
        "client_uri": "https://chatgpt.com/",
        "redirect_uris": ["http://localhost/callback"],
        "grant_types": [
            "authorization_code",
            "refresh_token",
            "urn:ietf:params:oauth:grant-type:jwt-bearer",
        ],
        "response_types": ["code"],
        "token_endpoint_auth_method": "private_key_jwt",
        "token_endpoint_auth_methods_supported": ["none", "private_key_jwt"],
        "token_endpoint_auth_signing_alg": "RS256",
        "jwks_uri": format!("http://{}/meta/jwks.json", p.gh_addr),
    }));
    let asm: Json = p
        .http
        .get(format!("{}/.well-known/oauth-authorization-server", p.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(asm["client_id_metadata_document_supported"], true);
    assert_eq!(
        asm["token_endpoint_auth_methods_supported"],
        json!(["none"])
    );
    let c = OAuthClient {
        id: client_id.clone(),
        redirect: "http://localhost:31337/callback".into(),
    };
    let v = verifier();
    let b = Browser::new(&p);
    let html = to_consent(
        &p,
        &b,
        &authorize_url(&p, &c, &s256(&v), "m"),
        (400, "meta"),
    )
    .await;
    assert!(
        html.contains("ChatGPT") && html.contains(&client_id),
        "{html}"
    );
    let q = query_of(&decide(&p, &b, &html, "allow", "").await);
    let (s, body) = redeem(&p, &c, &q["code"], &v).await;
    assert_eq!(s, 200, "{body}");
    assert_eq!(
        status_with_token(&p, body["access_token"].as_str().unwrap())
            .await
            .0,
        200
    );
    p.server.shutdown().await.unwrap();
}

/// Runs futures at once and collects their outputs, in order.
async fn futures_join<F: std::future::Future + Send + 'static>(futures: Vec<F>) -> Vec<F::Output>
where
    F::Output: Send + 'static,
{
    let handles: Vec<_> = futures.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::new();
    for h in handles {
        out.push(h.await.unwrap());
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn registration_is_checked() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let reg = |body: Json| {
        let http = p.http.clone();
        let url = format!("{}/oauth/register", p.base);
        async move {
            let res = http.post(url).json(&body).send().await.unwrap();
            let s = res.status();
            (s, res.json::<Json>().await.unwrap())
        }
    };
    for (body, error) in [
        (json!({}), "invalid_redirect_uri"),
        (
            json!({"redirect_uris": ["http://client.example/cb"]}),
            "invalid_redirect_uri",
        ),
        (
            json!({"redirect_uris": ["https://client.example/cb#f"]}),
            "invalid_redirect_uri",
        ),
        (
            json!({"redirect_uris": [CALLBACK], "token_endpoint_auth_method": "client_secret_basic"}),
            "invalid_client_metadata",
        ),
        (
            json!({"redirect_uris": [CALLBACK], "grant_types": ["client_credentials"]}),
            "invalid_client_metadata",
        ),
        (
            json!({"redirect_uris": [CALLBACK], "client_name": "a\u{202e}b"}),
            "invalid_client_metadata",
        ),
        (
            json!({"redirect_uris": [CALLBACK], "client_name": "Clau\u{200b}de"}),
            "invalid_client_metadata",
        ),
        (
            json!({"redirect_uris": [CALLBACK], "client_name": "x".repeat(65)}),
            "invalid_client_metadata",
        ),
        (
            // 21: one past the cap (Gemini registers more than five, so the cap is 20).
            json!({"redirect_uris": (0..21).map(|i| format!("{CALLBACK}{i}")).collect::<Vec<_>>()}),
            "invalid_redirect_uri",
        ),
        (
            json!({"redirect_uris": [format!("{CALLBACK}?{}", "a".repeat(1100))]}),
            "invalid_redirect_uri",
        ),
    ] {
        let (s, v) = reg(body.clone()).await;
        assert_eq!(s, 400, "{body}");
        assert_eq!(v["error"], error, "{body}");
    }
    // claude.ai's callback registers.
    let (s, v) = reg(json!({"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "client_name": "Claude"})).await;
    assert_eq!(s, 201);
    assert!(v["client_id"].as_str().unwrap().starts_with("kc_"));
    // The token endpoint takes form bodies only, and public clients only.
    let res = p
        .http
        .post(format!("{}/oauth/token", p.base))
        .json(&json!({"grant_type": "refresh_token"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let (s, body) = token_request(
        &p,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", "x"),
            ("client_id", "kc_x"),
            ("client_secret", "s"),
        ],
    )
    .await;
    assert_eq!(
        (s, body["error"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("invalid_client"))
    );
    let (s, body) = token_request(&p, &[("grant_type", "password"), ("client_id", "kc_x")]).await;
    assert_eq!(
        (s, body["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("unsupported_grant_type"))
    );
    p.server.shutdown().await.unwrap();
}

/// Expired codes, tokens, sessions and unused clients are removed; nothing live is.
#[tokio::test(flavor = "multi_thread")]
async fn expired_entries_are_cleaned_up() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let auth = p.server.auth().unwrap().clone();
    let c = register(&p, CALLBACK).await;
    let _unused = register(&p, CALLBACK).await;
    let t = sign_in(&p, &c, (500, "clean")).await;
    let _unredeemed = code_for(&p, &c, (500, "clean"), "").await;
    let first = auth.cleanup().await.unwrap();
    assert_eq!(first, Default::default(), "nothing has expired yet");
    // Two hours: the access token and the unredeemed code are gone, and so is the client that
    // never got a grant (unused clients go after an hour); the refresh token and its client
    // stay.
    p.advance(2 * 3600);
    let c1 = auth.cleanup().await.unwrap();
    assert_eq!(
        c1.codes, 2,
        "the redeemed code (kept to spot reuse) and the unredeemed one: {c1:?}"
    );
    assert!(c1.access >= 1, "{c1:?}");
    assert_eq!(c1.grants, 0, "{c1:?}");
    assert_eq!(c1.clients, 1, "{c1:?}");
    let (s, body) = refresh(&p, &c, &t.refresh).await;
    assert_eq!(s, 200, "{body}");
    // Two days: the client holding a grant stays.
    p.advance(2 * 86_400);
    let c2 = auth.cleanup().await.unwrap();
    assert_eq!(c2.clients, 0, "{c2:?}");
    // Past the refresh lifetime: the family and its tokens go, and with them the client.
    p.advance(31 * 86_400);
    let c3 = auth.cleanup().await.unwrap();
    assert!(
        c3.refresh >= 1 && c3.grants == 1 && c3.clients == 1,
        "{c3:?}"
    );
    assert_eq!(auth.cleanup().await.unwrap(), Default::default());
    p.server.shutdown().await.unwrap();
}

/// The auth store's named queries follow the project's conventions.
#[test]
fn auth_queries_are_registered_and_writes_return_rows() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("auth_queries");
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            assert_eq!(
                p.extension().and_then(|e| e.to_str()),
                Some("cypher"),
                "{p:?}"
            );
            p.file_stem().unwrap().to_str().unwrap().to_string()
        })
        .collect();
    on_disk.sort();
    let mut registered: Vec<String> = auth::store::ALL
        .iter()
        .map(|q| q.name.to_string())
        .collect();
    registered.sort();
    assert_eq!(on_disk, registered);
    for q in auth::store::ALL {
        assert_eq!(
            q.text,
            std::fs::read_to_string(dir.join(format!("{}.cypher", q.name))).unwrap()
        );
        assert!(q.name.starts_with("auth_"), "{}", q.name);
        if q.is_write() {
            assert!(q.has_return(), "{}: a write must return a row", q.name);
        }
        assert!(
            q.temporal_params().is_empty(),
            "{}: auth times are integers",
            q.name
        );
    }
    for q in auth::store::SCHEMA {
        assert!(!q.is_write(), "{}", q.name);
    }
}

/// The store on its own: guarded writes, constant-time checks, a refused redemption burns the
/// code.
#[test]
fn the_auth_store_redeems_once() {
    use auth::store::{ClientInfo, CodeGrant, GrantError, Redeem, TokenTtl};
    let dir = tempfile::tempdir().unwrap();
    let store = AuthStore::open(dir.path().join("a/auth.rl"), 1000).unwrap();
    store
        .upsert_account("gh-1", 1, "one", Some("One Name"), 1000)
        .unwrap();
    store
        .create_client(
            &ClientInfo {
                id: "kc_1".into(),
                name: "c".into(),
                redirect_uris: vec![CALLBACK.into()],
                kind: "dcr".into(),
            },
            1000,
            10,
        )
        .unwrap();
    assert_eq!(
        store.client("kc_1").unwrap().unwrap().redirect_uris,
        [CALLBACK]
    );
    let v = verifier();
    let code = store
        .create_code(
            &CodeGrant {
                client: "kc_1".into(),
                redirect_uri: CALLBACK.into(),
                challenge: s256(&v),
                resource: "https://k.example/mcp".into(),
                scope: "keystone".into(),
                account: "gh-1".into(),
                tz: None,
            },
            1060,
        )
        .unwrap();
    let ttl = TokenTtl {
        access: 3600,
        refresh: 86_400,
        grant: 10 * 86_400,
        grace: 0,
        max_grants: 0,
    };
    let check = Redeem {
        client: "kc_1",
        redirect_uri: CALLBACK,
        verifier: &v,
        resource: Some("https://k.example/mcp"),
    };
    let t = store.redeem_code(&code, &check, ttl, 1010).unwrap();
    let info = store.access(&t.access, 1010).unwrap().unwrap();
    assert_eq!((info.account.as_str(), info.tz), ("gh-1", None));
    assert!(
        store.access(&t.access, 1010 + 3600).unwrap().is_none(),
        "expired"
    );
    assert!(matches!(
        store.redeem_code(&code, &check, ttl, 1011),
        Err(GrantError::Invalid(_))
    ));
    assert!(
        store.access(&t.access, 1012).unwrap().is_none(),
        "revoked by the reuse"
    );
    // The refresh grace window, on the store: the previous token rotates again within it, at
    // most a few times, and reuse after it revokes the family.
    let code = store
        .create_code(
            &CodeGrant {
                client: "kc_1".into(),
                redirect_uri: CALLBACK.into(),
                challenge: s256(&v),
                resource: "https://k.example/mcp".into(),
                scope: "keystone".into(),
                account: "gh-1".into(),
                tz: None,
            },
            1060,
        )
        .unwrap();
    let ttl = TokenTtl { grace: 10, ..ttl };
    let t = store.redeem_code(&code, &check, ttl, 1020).unwrap();
    let r1 = store.refresh(&t.refresh, "kc_1", None, ttl, 1021).unwrap();
    let again = store.refresh(&t.refresh, "kc_1", None, ttl, 1025);
    assert!(again.is_ok(), "{:?}", again.err());
    assert!(store.access(&r1.access, 1026).unwrap().is_some());
    let late = store.refresh(&t.refresh, "kc_1", None, ttl, 1040);
    assert!(
        matches!(late, Err(GrantError::Invalid(_))),
        "{:?}",
        late.err()
    );
    assert!(store.access(&r1.access, 1041).unwrap().is_none());
    assert!(store.session("kss_nothing", 1000).unwrap().is_none());
    let (s, ended) = store.create_session("gh-1", 2000, 1000, 2).unwrap();
    assert!(ended.is_empty());
    let session = store.session(&s, 1500).unwrap().unwrap();
    assert_eq!(session.0, "gh-1");
    assert_eq!(session.1.as_deref(), Some("one"));
    assert_eq!(
        session.2.as_deref(),
        Some("One Name"),
        "the stored profile name (#74)"
    );
    assert!(store.session(&s, 2000).unwrap().is_none());
    store.delete_session(&s).unwrap();
    assert!(store.revoke("ksa_unknown", None).is_ok_and(|r| !r));
    store.checkpoint().unwrap();
}

// Round 1 of the security review: abuse limits, the allowlist, and the smaller claims. ----------

/// A browser signs in to the dashboard as `user`; returns the session cookie's value.
async fn dashboard_login(p: &Public, b: &Browser, user: (u64, &str)) -> String {
    p.signs_in_next(user.0, user.1);
    let to_github = location(&b.get(&format!("{}/auth/login", p.base)).await);
    let back = location(&b.get(&to_github).await);
    let res = b.get(&back).await;
    assert_eq!(res.status(), StatusCode::FOUND, "{res:?}");
    b.jar.lock().unwrap()[auth::SESSION_COOKIE].clone()
}

/// Reads a streaming body until it ends; panics if it does not end in time.
async fn ends_within(res: &mut reqwest::Response, secs: u64, what: &str) {
    tokio::time::timeout(Duration::from_secs(secs), async {
        while res.chunk().await.ok().flatten().is_some() {}
    })
    .await
    .unwrap_or_else(|_| panic!("{what}: the stream did not end"));
}

/// A flood of sign-in starts from one address is rate limited and keeps only a few flows in
/// the table; it does not stop a sign-in from another address. Unknown paths are 404s, not
/// sign-in redirects, and HEAD starts nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_flow_flood_from_one_address_does_not_block_another() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        let l = &mut cfg.public.as_mut().unwrap().limits;
        l.flows = Rate::new(10, Duration::from_secs(60));
        l.flows_per_client = 3;
    })
    .await;
    let auth = p.server.auth().unwrap().clone();
    let login = format!("{}/auth/login", p.base);
    let from = |method: reqwest::Method, url: String, ip: &'static str| {
        p.http.request(method, url).header(IP_HEADER, ip).send()
    };

    // Pages that do not exist, and the metadata namespace, are 404s that start nothing.
    for path in ["/foo", "/.well-known/x", "/students/gh-1/extra"] {
        let res = from(
            reqwest::Method::GET,
            format!("{}{path}", p.base),
            "203.0.113.7",
        )
        .await
        .unwrap();
        assert_eq!(res.status(), 404, "{path}");
    }
    // A real page redirects to sign-in (which is what then starts a flow).
    let res = from(
        reqwest::Method::GET,
        format!("{}/students/gh-1", p.base),
        "203.0.113.7",
    )
    .await
    .unwrap();
    assert!(location(&res).starts_with(&format!("{login}?next=")));
    // HEAD and POST on the flow starts are refused and create nothing.
    for (method, url) in [
        (reqwest::Method::HEAD, login.clone()),
        (reqwest::Method::POST, login.clone()),
        (
            reqwest::Method::HEAD,
            format!("{}/oauth/authorize?client_id=x", p.base),
        ),
    ] {
        let res = from(method.clone(), url.clone(), "203.0.113.7")
            .await
            .unwrap();
        assert_eq!(res.status(), 405, "{method} {url}");
        assert_eq!(res.headers()["allow"], "GET");
    }
    assert_eq!(auth.flows_in_progress(), 0);

    // The first flow of the flooding address, in a browser that will come back for it.
    let victim = Browser::at(&p, "203.0.113.7");
    p.signs_in_next(9, "flooded");
    let victim_github = location(&victim.get(&login).await);
    // The flood: ten starts pass the rate limit (the victim's included), the rest are refused;
    // the table keeps the address's newest three flows.
    let mut passed = 0;
    for _ in 0..20 {
        let res = from(reqwest::Method::GET, login.clone(), "203.0.113.7")
            .await
            .unwrap();
        match res.status() {
            StatusCode::FOUND => passed += 1,
            StatusCode::TOO_MANY_REQUESTS => {
                assert!(res.headers().contains_key("retry-after"));
                let v: Json = res.json().await.unwrap();
                assert_eq!(v["code"], "rate_limited");
            }
            s => panic!("{s}"),
        }
    }
    assert_eq!(passed, 9);
    assert_eq!(auth.flows_in_progress(), 3);
    // The victim's flow was the address's oldest, so it was evicted.
    let back = location(&victim.get(&victim_github).await);
    assert_eq!(victim.get(&back).await.status(), 400);

    // Another address signs in to the dashboard while the flood is limited.
    let other = Browser::at(&p, "198.51.100.9");
    dashboard_login(&p, &other, (7, "other")).await;
    let me: Json = other
        .get(&format!("{}/auth/me", p.base))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(me["student"], "gh-7");
    // An IPv6 neighbour in the same /64 shares a bucket; another /64 does not.
    for _ in 0..10 {
        from(reqwest::Method::GET, login.clone(), "2001:db8:1:2::1")
            .await
            .unwrap();
    }
    let same_64 = from(reqwest::Method::GET, login.clone(), "2001:db8:1:2::ffff")
        .await
        .unwrap();
    assert_eq!(same_64.status(), 429);
    let other_64 = from(reqwest::Method::GET, login.clone(), "2001:db8:1:3::1")
        .await
        .unwrap();
    assert_eq!(other_64.status(), 302);

    // A flow that has not come back from GitHub lasts five minutes, not ten.
    let slow = Browser::at(&p, "192.0.2.50");
    let to_github = location(&slow.get(&login).await);
    p.advance(301);
    let back = location(&slow.get(&to_github).await);
    let res = slow.get(&back).await;
    assert_eq!(res.status(), 400);
    assert!(res.text().await.unwrap().contains("expired"));
    p.server.shutdown().await.unwrap();
}

/// With `--client-ip-header none`, client-address headers are ignored: every request is keyed
/// on the peer address (here 127.0.0.1, so all share one budget).
#[tokio::test(flavor = "multi_thread")]
async fn with_none_the_peer_address_is_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        let public = cfg.public.as_mut().unwrap();
        public.client_ip_header = Some("none".into());
        public.limits.flows = Rate::new(2, Duration::from_secs(60));
    })
    .await;
    let mut statuses = Vec::new();
    for ip in ["203.0.113.1", "203.0.113.2", "203.0.113.3"] {
        let res = p
            .http
            .get(format!("{}/auth/login", p.base))
            .header(IP_HEADER, ip)
            .header("cf-connecting-ip", ip)
            .header("x-forwarded-for", ip)
            .header("x-real-ip", ip)
            .send()
            .await
            .unwrap();
        statuses.push(res.status().as_u16());
    }
    assert_eq!(statuses, [302, 302, 429]);
    p.server.shutdown().await.unwrap();
}

/// Registration is rate limited per address and bounded in size, and the number of clients
/// that never got a grant is capped (the oldest goes).
#[tokio::test(flavor = "multi_thread")]
async fn registration_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        let l = &mut cfg.public.as_mut().unwrap().limits;
        l.register = Rate::new(3, Duration::from_secs(60));
        l.max_unused_clients = 2;
    })
    .await;
    let reg = |ip: &'static str, body: String| {
        let http = p.http.clone();
        let url = format!("{}/oauth/register", p.base);
        async move {
            let res = http
                .post(url)
                .header("content-type", "application/json")
                .header(IP_HEADER, ip)
                .body(body)
                .send()
                .await
                .unwrap();
            let s = res.status();
            (s, res.json::<Json>().await.unwrap_or_default())
        }
    };
    let ok_body = json!({"redirect_uris": [CALLBACK], "client_name": "Test client"}).to_string();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (s, v) = reg("203.0.113.7", ok_body.clone()).await;
        assert_eq!(s, 201, "{v}");
        ids.push(v["client_id"].as_str().unwrap().to_string());
    }
    let (s, v) = reg("203.0.113.7", ok_body.clone()).await;
    assert_eq!(s, 429);
    assert_eq!(v["error"], "slow_down");
    // Another address still registers.
    let (s, v) = reg("198.51.100.9", ok_body.clone()).await;
    assert_eq!(s, 201, "{v}");
    let newest = OAuthClient {
        id: v["client_id"].as_str().unwrap().to_string(),
        redirect: CALLBACK.into(),
    };
    // Over 4 KiB is refused.
    let big =
        json!({"redirect_uris": [CALLBACK], "client_name": "c", "logo_uri": "x".repeat(5000)});
    let (s, _) = reg("192.0.2.1", big.to_string()).await;
    assert_eq!(s, 413);

    // Four registered, two kept: the oldest two are gone; the newest signs in.
    for old in &ids[..2] {
        let gone = OAuthClient {
            id: old.clone(),
            redirect: CALLBACK.into(),
        };
        let res = p
            .http
            .get(authorize_url(&p, &gone, &s256(&verifier()), "s"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400, "{old}");
        assert!(res.text().await.unwrap().contains("unknown client"));
    }
    sign_in(&p, &newest, (40, "newest")).await;
    // A client holding a grant is never evicted.
    for ip in ["192.0.2.2", "192.0.2.3", "192.0.2.4"] {
        assert_eq!(reg(ip, ok_body.clone()).await.0, 201);
    }
    let t = sign_in(&p, &newest, (40, "newest")).await;
    assert_eq!(status_with_token(&p, &t.access).await.0, 200);
    p.server.shutdown().await.unwrap();
}

/// With an allowlist, only listed GitHub accounts get in; others see a refusal after GitHub,
/// and nothing is created for them.
#[tokio::test(flavor = "multi_thread")]
async fn an_allowlist_admits_listed_accounts_only() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        let mut allow = Allowlist::default();
        allow.add_entries("100  # alice, by id\ncarol").unwrap();
        cfg.public.as_mut().unwrap().allow = allow;
    })
    .await;
    let c = register(&p, CALLBACK).await;
    let ta = sign_in(&p, &c, (100, "alice")).await;
    let tc = sign_in(&p, &c, (300, "Carol")).await;
    for t in [&ta, &tc] {
        let a = mcp(&p, &t.access).await;
        ok(&a, "progress", json!({})).await;
        a.cancel().await.unwrap();
    }
    // Bob is not listed: GitHub signs him in, Keystone refuses him.
    let b = Browser::new(&p);
    p.signs_in_next(200, "bob");
    let to_github = location(&b.get(&authorize_url(&p, &c, &s256(&verifier()), "s")).await);
    let back = location(&b.get(&to_github).await);
    let res = b.get(&back).await;
    assert_eq!(res.status(), 403);
    let html = res.text().await.unwrap();
    assert!(html.contains("invitation-only"), "{html}");
    assert!(html.contains("@bob"), "{html}");
    assert!(
        b.jar.lock().unwrap().is_empty(),
        "the flow cookie is cleared"
    );
    // The dashboard refuses him the same way.
    let to_github = location(&b.get(&format!("{}/auth/login", p.base)).await);
    let back = location(&b.get(&to_github).await);
    assert_eq!(b.get(&back).await.status(), 403);
    assert!(!b.jar.lock().unwrap().contains_key(auth::SESSION_COOKIE));
    p.server.shutdown().await.unwrap();
    assert_eq!(rl_files(dir.path()), ["gh-100.rl", "gh-300.rl"]);
}

/// Refreshes racing with one refresh token all succeed within the grace window; reuse after it
/// revokes every branch.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_refreshes_share_a_grace_window() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let t1 = sign_in(&p, &c, (60, "racer")).await;
    let (a, b, d) = tokio::join!(
        refresh(&p, &c, &t1.refresh),
        refresh(&p, &c, &t1.refresh),
        refresh(&p, &c, &t1.refresh),
    );
    let mut branches = Vec::new();
    for (s, body) in [a, b, d] {
        assert_eq!(s, 200, "{body}");
        branches.push(tokens(&body));
    }
    for t in &branches {
        assert_eq!(status_with_token(&p, &t.access).await.0, 200);
    }
    // Past the window, the old token again is reuse: every branch is revoked.
    p.advance(11);
    assert_eq!(refresh(&p, &c, &t1.refresh).await.0, 400);
    for t in &branches {
        assert_eq!(status_with_token(&p, &t.access).await.0, 401);
        assert_eq!(refresh(&p, &c, &t.refresh).await.0, 400);
    }
    p.server.shutdown().await.unwrap();
}

/// A dashboard's event streams end when its session is signed out or expires, and an account
/// may hold only a few at once.
#[tokio::test(flavor = "multi_thread")]
async fn event_streams_end_with_their_session() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        let public = cfg.public.as_mut().unwrap();
        public.limits.streams_per_account = 2;
        public.session_recheck = Duration::from_millis(200);
    })
    .await;
    let c = register(&p, CALLBACK).await;
    let t = sign_in(&p, &c, (70, "watcher")).await;
    let m = mcp(&p, &t.access).await;
    ok(&m, "add_concepts", concept("watched")).await;
    let events = format!("{}/api/students/gh-70/events", p.base);

    let b = Browser::new(&p);
    dashboard_login(&p, &b, (70, "watcher")).await;
    let mut s1 = b.get(&events).await;
    let mut s2 = b.get(&events).await;
    assert_eq!((s1.status(), s2.status()), (StatusCode::OK, StatusCode::OK));
    let third = b.get(&events).await;
    assert_eq!(third.status(), 429);
    let v: Json = third.json().await.unwrap();
    assert_eq!(v["code"], "too_many_streams");
    // Signing out ends both streams.
    let me: Json = b
        .get(&format!("{}/auth/me", p.base))
        .await
        .json()
        .await
        .unwrap();
    let res = b
        .post_form(
            &format!("{}/auth/logout", p.base),
            &[("csrf", me["csrf"].as_str().unwrap())],
            Some(&p.base),
        )
        .await;
    assert_eq!(res.status(), 200);
    ends_within(&mut s1, 5, "after logout").await;
    ends_within(&mut s2, 5, "after logout").await;

    // Their slots are free again; an expired session ends its stream at the next check.
    let b = Browser::new(&p);
    dashboard_login(&p, &b, (70, "watcher")).await;
    let mut s3 = b.get(&events).await;
    let s4 = b.get(&events).await;
    assert_eq!((s3.status(), s4.status()), (StatusCode::OK, StatusCode::OK));
    drop(s4);
    p.advance(8 * 86_400);
    ends_within(&mut s3, 5, "after expiry").await;
    m.cancel().await.unwrap();
    p.server.shutdown().await.unwrap();
}

/// The consent page labels a registered client's name as unverified and shows the origin it
/// answers to, without the scheme's default port; a replayed GitHub callback shows the page
/// again; consent is spent once; an IPv6 loopback answer goes through a continue page.
#[tokio::test(flavor = "multi_thread")]
async fn consent_is_explicit_and_single_use() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let b = Browser::new(&p);
    p.signs_in_next(80, "consenter");
    let to_github = location(&b.get(&authorize_url(&p, &c, &s256(&verifier()), "s")).await);
    let back = location(&b.get(&to_github).await);
    let html = b.get(&back).await.text().await.unwrap();
    assert!(html.contains("unverified, self-declared"), "{html}");
    assert!(html.contains("https://client.example"), "{html}");
    assert!(!html.contains("https://client.example:443"), "{html}");
    // The callback again (a reload): the same consent page, not a failure.
    let again = b.get(&back).await;
    assert_eq!(again.status(), 200);
    let html = again.text().await.unwrap();
    let csrf = csrf_of(&html);
    let cookie = b.cookie_header(&p.base).unwrap();
    let consent = format!("{}/oauth/consent", p.base);
    let form = [
        ("csrf", csrf.as_str()),
        ("decision", "allow"),
        ("tz", "UTC"),
    ];
    let first = b.post_form(&consent, &form, Some(&p.base)).await;
    assert!(query_of(&continued(&first)).contains_key("code"));
    // The same form again, with the flow cookie kept by hand, issues nothing.
    let second = p
        .http
        .post(&consent)
        .header("cookie", &cookie)
        .header("origin", &p.base)
        .form(&form)
        .send()
        .await
        .unwrap();
    assert!(second.status().is_client_error(), "{}", second.status());

    // An IPv6 loopback client: CSP cannot name the address, so a continue page carries it.
    let res = p
        .http
        .post(format!("{}/oauth/register", p.base))
        .json(&json!({"redirect_uris": ["http://[::1]/cb"], "client_name": "local"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let v: Json = res.json().await.unwrap();
    let local = OAuthClient {
        id: v["client_id"].as_str().unwrap().into(),
        redirect: "http://[::1]:7777/cb".into(),
    };
    let b = Browser::new(&p);
    let html = to_consent(
        &p,
        &b,
        &authorize_url(&p, &local, &s256(&verifier()), "s6"),
        (80, "consenter"),
    )
    .await;
    assert!(html.contains("http://[::1]:7777"), "{html}");
    let res = b
        .post_form(
            &consent,
            &[
                ("csrf", &csrf_of(&html)),
                ("decision", "allow"),
                ("tz", "UTC"),
            ],
            Some(&p.base),
        )
        .await;
    assert_eq!(res.status(), 200);
    let refresh = res.headers()["refresh"].to_str().unwrap().to_string();
    assert!(
        refresh.starts_with("0;url=http://[::1]:7777/cb?"),
        "{refresh}"
    );
    p.server.shutdown().await.unwrap();
}

/// The production bug (claude.ai from Vivaldi): Chromium posts a form from a `no-referrer` page
/// with `Origin: null` and `Sec-Fetch-Site: same-origin`. That consent goes through and its code
/// redeems; the same `null` from anywhere else is refused, and leaves the flow usable.
#[tokio::test(flavor = "multi_thread")]
async fn a_same_origin_null_origin_consent_issues_a_code() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let b = Browser::new(&p);
    let v = verifier();
    let html = to_consent(
        &p,
        &b,
        &authorize_url(&p, &c, &s256(&v), "st"),
        (82, "chromium"),
    )
    .await;
    let consent = format!("{}/oauth/consent", p.base);
    let csrf = csrf_of(&html);
    let form = [
        ("csrf", csrf.as_str()),
        ("decision", "allow"),
        ("tz", "UTC"),
    ];
    for site in [Some("cross-site"), Some("same-site"), Some("none"), None] {
        let mut headers = vec![("origin", "null")];
        headers.extend(site.map(|s| ("sec-fetch-site", s)));
        let res = b.post_form_with(&consent, &form, &headers).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{site:?}");
        let body = res.text().await.unwrap();
        assert!(
            body.contains("cross-site form submission refused"),
            "{body}"
        );
    }
    let res = b
        .post_form_with(
            &consent,
            &form,
            &[("origin", "null"), ("sec-fetch-site", "same-origin")],
        )
        .await;
    // An HTML page now (it sends the browser on): `same-origin`, so the client gets no referrer.
    assert_eq!(res.headers()["referrer-policy"], "same-origin");
    let to = continued(&res);
    assert!(to.starts_with(&format!("{CALLBACK}?")), "{to}");
    let q = query_of(&to);
    assert_eq!(q["state"], "st");
    let (status, body) = redeem(&p, &c, &q["code"], &v).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    p.server.shutdown().await.unwrap();
}

/// Every page with a form that posts back here is `Referrer-Policy: same-origin` (so the
/// browser sends its real `Origin`); JSON and redirects stay `no-referrer`. Each form (the
/// sign-in choice, consent, sign-out) also takes Chromium's `Origin: null` + `same-origin`.
#[tokio::test(flavor = "multi_thread")]
async fn form_pages_are_same_origin_and_their_forms_take_a_same_origin_null() {
    let dir = tempfile::tempdir().unwrap();
    let (p, _r) = start_email(dir.path(), |_| {}).await;
    let same_origin_null = [("origin", "null"), ("sec-fetch-site", "same-origin")];
    let policy = |res: &reqwest::Response| {
        res.headers()["referrer-policy"]
            .to_str()
            .unwrap()
            .to_string()
    };
    // JSON stays `no-referrer`.
    let res = p
        .http
        .get(format!("{}/.well-known/oauth-authorization-server", p.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(policy(&res), "no-referrer");

    // MCP: the sign-in choice page, *Continue with GitHub*, the consent page and its answer.
    let c = register(&p, CALLBACK).await;
    let b = Browser::new(&p);
    p.signs_in_next(83, "vivaldi");
    let res = b.get(&authorize_url(&p, &c, &s256(&verifier()), "s")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(policy(&res), "same-origin", "the sign-in choice page");
    let html = res.text().await.unwrap();
    assert!(html.contains("Continue with GitHub"), "{html}");
    let res = b
        .post_form_with(
            &format!("{}/auth/github", p.base),
            &[("csrf", &csrf_of(&html))],
            &same_origin_null,
        )
        .await;
    assert_eq!(policy(&res), "no-referrer", "the redirect to GitHub");
    let back = location(&b.get(&location(&res)).await);
    let res = b.get(&back).await;
    assert_eq!(res.status(), 200);
    assert_eq!(policy(&res), "same-origin", "the consent page");
    let html = res.text().await.unwrap();
    let res = b
        .post_form_with(
            &format!("{}/oauth/consent", p.base),
            &[
                ("csrf", &csrf_of(&html)),
                ("decision", "allow"),
                ("tz", "UTC"),
            ],
            &same_origin_null,
        )
        .await;
    assert!(query_of(&continued(&res)).contains_key("code"));

    // The dashboard: sign in the same way, the page, then the sign-out page and its form.
    let b = Browser::new(&p);
    p.signs_in_next(84, "dash");
    let res = b.get(&format!("{}/auth/login", p.base)).await;
    assert_eq!(policy(&res), "same-origin", "the dashboard's choice page");
    let html = res.text().await.unwrap();
    let res = b
        .post_form_with(
            &format!("{}/auth/github", p.base),
            &[("csrf", &csrf_of(&html))],
            &same_origin_null,
        )
        .await;
    let back = location(&b.get(&location(&res)).await);
    assert_eq!(location(&b.get(&back).await), format!("{}/", p.base));
    let res = b.get(&format!("{}/", p.base)).await;
    assert_eq!(res.status(), 200);
    assert!(
        res.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert_eq!(policy(&res), "same-origin", "the dashboard page");
    let res = b.get(&format!("{}/api/students", p.base)).await;
    assert_eq!(res.status(), 200);
    assert_eq!(policy(&res), "no-referrer", "the dashboard's JSON");
    let res = b.get(&format!("{}/auth/logout", p.base)).await;
    assert_eq!(policy(&res), "same-origin", "the sign-out page");
    let html = res.text().await.unwrap();
    let logout = format!("{}/auth/logout", p.base);
    let csrf = csrf_of(&html);
    let res = b
        .post_form_with(
            &logout,
            &[("csrf", &csrf)],
            &[("origin", "null"), ("sec-fetch-site", "cross-site")],
        )
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(b.jar.lock().unwrap().contains_key(auth::SESSION_COOKIE));
    let res = b
        .post_form_with(&logout, &[("csrf", &csrf)], &same_origin_null)
        .await;
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("Signed out"));
    assert!(!b.jar.lock().unwrap().contains_key(auth::SESSION_COOKIE));
    p.server.shutdown().await.unwrap();
}

/// Two consent POSTs for one flow, at once: one code.
#[tokio::test(flavor = "multi_thread")]
async fn a_doubled_consent_issues_one_code() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let b = Browser::new(&p);
    let html = to_consent(
        &p,
        &b,
        &authorize_url(&p, &c, &s256(&verifier()), "s"),
        (81, "double"),
    )
    .await;
    let cookie = b.cookie_header(&p.base).unwrap();
    let csrf = csrf_of(&html);
    let post = || {
        p.http
            .post(format!("{}/oauth/consent", p.base))
            .header("cookie", &cookie)
            .header("origin", &p.base)
            .form(&[
                ("csrf", csrf.as_str()),
                ("decision", "allow"),
                ("tz", "UTC"),
            ])
            .send()
    };
    let (r1, r2) = tokio::join!(post(), post());
    let statuses = [r1.unwrap().status(), r2.unwrap().status()];
    assert_eq!(
        statuses.iter().filter(|s| **s == StatusCode::OK).count(),
        1,
        "{statuses:?}"
    );
    assert!(statuses.iter().any(|s| s.is_client_error()), "{statuses:?}");
    p.server.shutdown().await.unwrap();
}

/// `state` and `resource` are required on the authorization request.
#[tokio::test(flavor = "multi_thread")]
async fn state_and_resource_are_required() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let full = authorize_url(&p, &c, &s256(&verifier()), "st");
    let without = |name: &str| {
        let mut u = url::Url::parse(&full).unwrap();
        let pairs: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(k, _)| k != name)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        u.query_pairs_mut().clear().extend_pairs(pairs);
        u.to_string()
    };
    let to = location(&p.http.get(without("state")).send().await.unwrap());
    assert!(to.starts_with(CALLBACK), "{to}");
    let q = query_of(&to);
    assert_eq!(q["error"], "invalid_request");
    assert!(!q.contains_key("state"));
    let to = location(&p.http.get(without("resource")).send().await.unwrap());
    let q = query_of(&to);
    assert_eq!(q["error"], "invalid_target");
    assert_eq!(q["state"], "st");
    assert_eq!(p.server.auth().unwrap().flows_in_progress(), 0);
    p.server.shutdown().await.unwrap();
}

/// The public host is taken from `Host` alone: forwarded headers change nothing, and a
/// malformed port is refused.
#[tokio::test(flavor = "multi_thread")]
async fn forwarded_headers_are_ignored_and_hosts_are_strict() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let port = p.server.addr().port();
    let res = p
        .http
        .get(format!("{}/.well-known/oauth-authorization-server", p.base))
        .header("x-forwarded-host", "evil.example")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-port", "8443")
        .header("forwarded", "host=evil.example;proto=https")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let v: Json = res.json().await.unwrap();
    assert_eq!(v["issuer"], p.base);
    // Another host claiming ours through a forwarded header is still another host.
    let evil = client_for(port, "evil.example");
    let res = evil
        .get(format!(
            "http://evil.example:{port}/.well-known/oauth-authorization-server"
        ))
        .header("x-forwarded-host", format!("{HOST}:{port}"))
        .header("forwarded", format!("host={HOST}:{port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    // A port that is not a number.
    let res = p
        .http
        .get(format!("{}/healthz", p.base))
        .header("host", format!("{HOST}:http"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    p.server.shutdown().await.unwrap();
}

/// A client that sends its request headers too slowly is disconnected.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_client_is_disconnected() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        cfg.public.as_mut().unwrap().limits.read_timeout = Duration::from_secs(1);
    })
    .await;
    let mut tcp = tokio::net::TcpStream::connect(p.server.addr())
        .await
        .unwrap();
    tcp.write_all(b"GET /healthz HTTP/1.1\r\nHost: keystone.test\r\nX-Slow: ")
        .await
        .unwrap();
    let mut buf = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), tcp.read_to_end(&mut buf)).await;
    assert!(read.is_ok(), "the connection is still open after 5 s");
    let text = String::from_utf8_lossy(&buf);
    assert!(
        text.is_empty() || text.starts_with("HTTP/1.1 408"),
        "{text}"
    );
    p.server.shutdown().await.unwrap();
}

// Round 2 of the security review: the client-address source, per-account caps, idle
// connections and shutdown. -----------------------------------------------------------------

/// Public mode does not start until the client-address source is chosen, in the library and
/// in the binary.
#[tokio::test(flavor = "multi_thread")]
async fn the_client_address_source_must_be_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let (gh, _fake) = start_github().await;
    for header in [None, Some(""), Some("  ")] {
        let mut cfg = HttpConfig::new(dir.path());
        cfg.addr = "127.0.0.1:0".parse().unwrap();
        let mut public = PublicConfig::new(HOST);
        public.github = Some(github_config(gh));
        public.client_ip_header = header.map(str::to_string);
        cfg.public = Some(public);
        let err = serve::start(cfg).await.err().expect("refused").to_string();
        assert!(err.contains("--client-ip-header"), "{err}");
        assert!(err.contains("share one rate limit"), "{err}");
    }
    assert!(rl_files(dir.path()).is_empty());
    // The binary, with a (dummy) GitHub app configured: refused before it listens.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--http",
            "--public-host",
            HOST,
            "--addr",
            "127.0.0.1:0",
            "--data",
        ])
        .arg(dir.path())
        .env("KEYSTONE_GITHUB_CLIENT_ID", "id")
        .env("KEYSTONE_GITHUB_CLIENT_SECRET", "secret")
        .env_remove("KEYSTONE_GITHUB_CLIENT_SECRET_FILE")
        .env_remove("KEYSTONE_CLIENT_IP_HEADER")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("needs --client-ip-header"), "{stderr}");
    // A bad --limit is refused too.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--http",
            "--public-host",
            HOST,
            "--client-ip-header",
            "none",
            "--limit",
            "flows=lots",
            "--data",
        ])
        .arg(dir.path())
        .env("KEYSTONE_GITHUB_CLIENT_ID", "id")
        .env("KEYSTONE_GITHUB_CLIENT_SECRET", "secret")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--limit flows="), "{stderr}");
}

/// One account cannot pile up grants or dashboard sessions: past its caps the oldest go (a
/// revoked grant's client becomes an unused client again), and its sign-ins are rate limited
/// once GitHub has said who it is.
#[tokio::test(flavor = "multi_thread")]
async fn one_account_cannot_pile_up_grants_or_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        let public = cfg.public.as_mut().unwrap();
        public.limits.grants_per_account = 3;
        public.limits.sessions_per_account = 2;
        public.limits.account_signins = Rate::new(8, Duration::from_secs(3600));
        public.limits.unused_client_s = 1;
        public.session_recheck = Duration::from_secs(3600);
    })
    .await;
    let auth = p.server.auth().unwrap().clone();
    let me = (90, "hoarder");
    // Four MCP sign-ins, each through its own client: the first grant is revoked.
    let mut clients = Vec::new();
    let mut tokens = Vec::new();
    for _ in 0..4 {
        let c = register(&p, CALLBACK).await;
        tokens.push(sign_in(&p, &c, me).await);
        clients.push(c);
    }
    assert_eq!(status_with_token(&p, &tokens[0].access).await.0, 401);
    assert_eq!(refresh(&p, &clients[0], &tokens[0].refresh).await.0, 400);
    for t in &tokens[1..] {
        assert_eq!(status_with_token(&p, &t.access).await.0, 200);
    }
    // The first client holds no grant any more: the unused-client cleanup takes it, and only
    // it (the others hold live grants).
    p.advance(2);
    let cleaned = auth.cleanup().await.unwrap();
    assert_eq!(cleaned.clients, 1, "{cleaned:?}");

    // Three dashboard sign-ins: the first session ends, and so does its open event stream.
    let first = Browser::new(&p);
    dashboard_login(&p, &first, me).await;
    let m = mcp(&p, &tokens[3].access).await;
    ok(&m, "add_concepts", concept("hoarded")).await;
    let mut stream = first
        .get(&format!("{}/api/students/gh-90/events", p.base))
        .await;
    assert_eq!(stream.status(), 200);
    let second = Browser::new(&p);
    dashboard_login(&p, &second, me).await;
    let third = Browser::new(&p);
    dashboard_login(&p, &third, me).await;
    let me_url = format!("{}/auth/me", p.base);
    assert_eq!(
        first.get(&me_url).await.status(),
        401,
        "the oldest session is gone"
    );
    assert_eq!(second.get(&me_url).await.status(), 200);
    assert_eq!(third.get(&me_url).await.status(), 200);
    ends_within(&mut stream, 5, "its session was evicted").await;

    // Seven sign-ins so far; the eighth passes, the ninth is refused after GitHub.
    let eighth = Browser::new(&p);
    dashboard_login(&p, &eighth, me).await;
    let ninth = Browser::new(&p);
    p.signs_in_next(me.0, me.1);
    let to_github = location(&ninth.get(&format!("{}/auth/login", p.base)).await);
    let back = location(&ninth.get(&to_github).await);
    let res = ninth.get(&back).await;
    assert_eq!(res.status(), 429);
    assert!(res.headers().contains_key("retry-after"));
    assert!(!ninth.jar.lock().unwrap().contains_key(auth::SESSION_COOKIE));
    // Another account is not affected.
    let other = Browser::new(&p);
    dashboard_login(&p, &other, (91, "other")).await;
    m.cancel().await.unwrap();
    p.server.shutdown().await.unwrap();
}

/// A connection that sends nothing, or nothing more after its response, is closed after the
/// read timeout; one with a request under way (an event stream) is not.
#[tokio::test(flavor = "multi_thread")]
async fn idle_connections_are_closed_but_streams_are_not() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        cfg.public.as_mut().unwrap().limits.read_timeout = Duration::from_secs(1);
    })
    .await;
    let addr = p.server.addr();
    let closes_within = |mut tcp: tokio::net::TcpStream, what: &'static str| async move {
        let mut buf = Vec::new();
        let t = std::time::Instant::now();
        let read = tokio::time::timeout(Duration::from_secs(5), tcp.read_to_end(&mut buf)).await;
        assert!(read.is_ok(), "{what}: still open after 5 s");
        assert!(
            t.elapsed() >= Duration::from_millis(500),
            "{what}: closed too early"
        );
        buf
    };
    // Silent from the start.
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let buf = closes_within(tcp, "a silent connection").await;
    assert!(buf.is_empty());
    // Silent after a complete keep-alive exchange.
    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    tcp.write_all(format!("GET /healthz HTTP/1.1\r\nHost: {HOST}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let buf = closes_within(tcp, "an idle keep-alive connection").await;
    assert!(String::from_utf8_lossy(&buf).starts_with("HTTP/1.1 200"));

    // An event stream outlives the read timeout.
    let c = register(&p, CALLBACK).await;
    let t = sign_in(&p, &c, (95, "streamer")).await;
    let m = mcp(&p, &t.access).await;
    ok(&m, "add_concepts", concept("streamed")).await;
    let b = Browser::new(&p);
    dashboard_login(&p, &b, (95, "streamer")).await;
    let mut stream = b
        .get(&format!("{}/api/students/gh-95/events", p.base))
        .await;
    assert_eq!(stream.status(), 200);
    let quiet = tokio::time::timeout(Duration::from_millis(2500), async {
        while let Ok(Some(_)) = stream.chunk().await {}
    })
    .await;
    assert!(quiet.is_err(), "the stream ended within 2.5 s");
    drop(stream);
    m.cancel().await.unwrap();
    p.server.shutdown().await.unwrap();
}

/// Shutdown does not wait for a request still sending its head or its body.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_does_not_wait_for_half_sent_requests() {
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let addr = p.server.addr();
    let mut head = tokio::net::TcpStream::connect(addr).await.unwrap();
    head.write_all(format!("GET /healthz HTTP/1.1\r\nHost: {HOST}\r\nX-Slow: ").as_bytes())
        .await
        .unwrap();
    let mut body = tokio::net::TcpStream::connect(addr).await.unwrap();
    body.write_all(
        format!(
            "POST /oauth/token HTTP/1.1\r\nHost: {HOST}\r\nContent-Type: \
             application/x-www-form-urlencoded\r\nContent-Length: 200\r\n\r\ngrant_type="
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    p.server.shutdown().await.unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(3),
        "shutdown took {:?}",
        t.elapsed()
    );
}

// Round 3 of the security review: MCP sessions per account. ----------------------------------

/// A raw `initialize` with a token; returns the response's status and session id.
async fn open_session(p: &Public, token: &str) -> (StatusCode, Option<String>) {
    let res = post_mcp(p, &[("authorization", &format!("Bearer {token}"))]).await;
    let id = res
        .headers()
        .get("mcp-session-id")
        .map(|v| v.to_str().unwrap().to_string());
    (res.status(), id)
}

/// A request on a session: a `ping` POST, or the GET event stream.
fn on_session(
    p: &Public,
    method: reqwest::Method,
    token: &str,
    id: &str,
) -> reqwest::RequestBuilder {
    let req = p
        .http
        .request(method.clone(), format!("{}/mcp", p.base))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", id)
        .header("mcp-protocol-version", "2025-06-18")
        .bearer_auth(token);
    if method == reqwest::Method::POST {
        req.header("content-type", "application/json")
            .body(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
    } else {
        req
    }
}

/// One account flooding `initialize` cannot take the server-wide session cap from another: its
/// own oldest sessions close (their streams end, their places are freed) at its cap.
#[tokio::test(flavor = "multi_thread")]
async fn one_account_cannot_fill_the_mcp_session_cap() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        cfg.http.max_sessions = 10;
        cfg.public.as_mut().unwrap().limits.mcp_sessions_per_account = 3;
    })
    .await;
    let c = register(&p, CALLBACK).await;
    let ta = sign_in(&p, &c, (110, "flooder")).await;
    let tb = sign_in(&p, &c, (111, "bystander")).await;

    // A's first session, with its event stream open.
    let (s, first) = open_session(&p, &ta.access).await;
    assert_eq!(s, 200);
    let first = first.unwrap();
    let res = on_session(&p, reqwest::Method::POST, &ta.access, &first)
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    let mut stream = on_session(&p, reqwest::Method::GET, &ta.access, &first)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), 200);

    // Then a flood, in sequence and at once: every one succeeds, A never holds more than 3.
    for _ in 0..12 {
        assert_eq!(open_session(&p, &ta.access).await.0, 200);
        assert!(p.server.mcp().sessions().await <= 3);
    }
    ends_within(&mut stream, 5, "the oldest session was closed").await;
    let res = on_session(&p, reqwest::Method::POST, &ta.access, &first)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404, "the oldest session is gone");
    let flood: Vec<_> = (0..40)
        .map(|_| {
            let http = p.http.clone();
            let url = format!("{}/mcp", p.base);
            let token = ta.access.clone();
            async move {
                http.post(url)
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .bearer_auth(token)
                    .body(INIT)
                    .send()
                    .await
                    .unwrap()
                    .status()
            }
        })
        .collect();
    let statuses = futures_join(flood).await;
    assert!(
        statuses.iter().all(|s| *s == 200 || *s == 503),
        "{statuses:?}"
    );
    assert!(
        p.server.mcp().sessions().await <= 3,
        "the cap holds after a burst"
    );

    // B still gets in.
    let (s, b) = open_session(&p, &tb.access).await;
    assert_eq!(s, 200);
    assert_eq!(p.server.mcp().sessions().await, 4);
    // Ending sessions frees exactly their places (no leak, no double release).
    let res = on_session(&p, reqwest::Method::DELETE, &tb.access, &b.unwrap())
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success());
    assert_eq!(p.server.mcp().sessions().await, 3);
    for _ in 0..3 {
        assert_eq!(open_session(&p, &tb.access).await.0, 200);
    }
    assert_eq!(p.server.mcp().sessions().await, 6);
    p.server.shutdown().await.unwrap();
}

/// A `DELETE /mcp` with the session header and no `Authorization` (as Gemini's connector sends).
async fn delete_without_token(p: &Public, id: &str) -> reqwest::Response {
    p.http
        .delete(format!("{}/mcp", p.base))
        .header("mcp-session-id", id)
        .header("mcp-protocol-version", "2025-06-18")
        .send()
        .await
        .unwrap()
}

/// A POST on a session with no `Authorization`.
async fn post_on_session_without_token(p: &Public, id: &str) -> reqwest::Response {
    p.http
        .post(format!("{}/mcp", p.base))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", id)
        .header("mcp-protocol-version", "2025-06-18")
        .body(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .send()
        .await
        .unwrap()
}

/// A DELETE with only the session header ends the session as its owner, with the same status an
/// authenticated DELETE gets.
#[tokio::test(flavor = "multi_thread")]
async fn a_delete_without_a_token_ends_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let t = sign_in(&p, &c, (120, "gemini")).await;

    // The baseline: an authenticated DELETE.
    let (s, id) = open_session(&p, &t.access).await;
    assert_eq!(s, 200);
    let authed = on_session(&p, reqwest::Method::DELETE, &t.access, &id.unwrap())
        .send()
        .await
        .unwrap();
    let authed_status = authed.status();
    assert!(authed_status.is_success(), "{authed_status}");

    // The same DELETE with no token.
    let (s, id) = open_session(&p, &t.access).await;
    assert_eq!(s, 200);
    let id = id.unwrap();
    let bare = delete_without_token(&p, &id).await;
    assert_eq!(bare.status(), authed_status);

    // The session is gone: a POST on it with the token is an unknown session.
    let res = on_session(&p, reqwest::Method::POST, &t.access, &id)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let body: Json = res.json().await.unwrap();
    assert_eq!(body["code"], "session_not_found");
    p.server.shutdown().await.unwrap();
}

/// A token-less DELETE of an unknown session id is 404, as with a token; not 401.
#[tokio::test(flavor = "multi_thread")]
async fn a_delete_without_a_token_for_an_unknown_session_is_404() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let res = delete_without_token(&p, "no-such-session").await;
    assert_eq!(res.status(), 404);
    let body: Json = res.json().await.unwrap();
    assert_eq!(body["code"], "session_not_found");
    p.server.shutdown().await.unwrap();
}

/// Without a session header, a token-less DELETE is still 401: only a session's DELETE is exempt.
#[tokio::test(flavor = "multi_thread")]
async fn a_delete_without_a_token_or_session_is_401() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let res = p
        .http
        .delete(format!("{}/mcp", p.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    p.server.shutdown().await.unwrap();
}

/// A POST on a live session without a token is still 401, and the session survives it.
#[tokio::test(flavor = "multi_thread")]
async fn a_post_without_a_token_is_401_and_the_session_survives() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let c = register(&p, CALLBACK).await;
    let t = sign_in(&p, &c, (121, "tokenless")).await;
    let (s, id) = open_session(&p, &t.access).await;
    assert_eq!(s, 200);
    let id = id.unwrap();

    let res = post_on_session_without_token(&p, &id).await;
    assert_eq!(res.status(), 401);
    let res = on_session(&p, reqwest::Method::POST, &t.access, &id)
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    p.server.shutdown().await.unwrap();
}

/// New MCP sessions are rate limited per account.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_session_starts_are_rate_limited_per_account() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        cfg.public.as_mut().unwrap().limits.mcp_inits = Rate::new(2, Duration::from_secs(3600));
    })
    .await;
    let c = register(&p, CALLBACK).await;
    let ta = sign_in(&p, &c, (120, "eager")).await;
    let tb = sign_in(&p, &c, (121, "calm")).await;
    assert_eq!(open_session(&p, &ta.access).await.0, 200);
    assert_eq!(open_session(&p, &ta.access).await.0, 200);
    let res = post_mcp(&p, &[("authorization", &format!("Bearer {}", ta.access))]).await;
    assert_eq!(res.status(), 429);
    assert!(res.headers().contains_key("retry-after"));
    let v: Json = res.json().await.unwrap();
    assert_eq!(v["code"], "rate_limited");
    assert_eq!(open_session(&p, &tb.access).await.0, 200, "per account");
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn account_request_limit_isolated_and_refills() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        cfg.public.as_mut().unwrap().limits.account_requests =
            Rate::new(1, Duration::from_millis(500));
    })
    .await;
    let c = register(&p, CALLBACK).await;
    let a = sign_in(&p, &c, (201, "accounta")).await;
    let b = sign_in(&p, &c, (202, "accountb")).await;
    assert_eq!(open_session(&p, &a.access).await.0, StatusCode::OK);
    let res = post_mcp(&p, &[("authorization", &format!("Bearer {}", a.access))]).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(res.headers().contains_key("retry-after"));
    assert_eq!(open_session(&p, &b.access).await.0, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert_eq!(open_session(&p, &a.access).await.0, StatusCode::OK);
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn unfinished_session_expires_but_initialized_session_survives() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, _| {
        cfg.public.as_mut().unwrap().limits.mcp_initialize_timeout = Duration::from_millis(200);
    })
    .await;
    let c = register(&p, CALLBACK).await;
    let a = sign_in(&p, &c, (203, "accountc")).await;
    let (_, abandoned) = open_session(&p, &a.access).await;
    let (_, initialized) = open_session(&p, &a.access).await;
    let abandoned = abandoned.unwrap();
    let initialized = initialized.unwrap();
    assert!(
        on_session(&p, reqwest::Method::POST, &a.access, &initialized)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(
        on_session(&p, reqwest::Method::POST, &a.access, &abandoned)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert!(
        on_session(&p, reqwest::Method::POST, &a.access, &initialized)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_public_constructor_sets_quotas_and_rejects_late_configuration() {
    use keystone::dashboard::ChangeFeed;
    use keystone::mcp::http::{HttpOptions, McpHttp};
    use keystone::mcp::{Ids, Syncer, Tools};
    use keystone::store::StoreManager;
    let dir = tempfile::tempdir().unwrap();
    let (gh_addr, _) = start_github().await;
    let mut config = PublicConfig::new(HOST);
    config.github = Some(github_config(gh_addr));
    config.client_ip_header = Some(IP_HEADER.into());
    config.limits.max_stores = 1;
    config.limits.store_concepts = 1;
    let auth = auth::Auth::start(&config, dir.path(), "UTC").unwrap();
    let manager = Arc::new(StoreManager::new(dir.path(), 2, Default::default()).unwrap());
    let tools = Arc::new(Tools::new(
        manager.clone(),
        ChangeFeed::new(),
        Arc::new(|| "2026-12-01T00:00:00Z".into()),
        Ids::new("test"),
        None,
        Syncer::disabled(),
    ));
    let http = McpHttp::public(tools.clone(), auth.clone(), HttpOptions::default()).unwrap();
    // Repeating the identical configuration is allowed.
    let second = McpHttp::public(tools.clone(), auth.clone(), HttpOptions::default()).unwrap();
    tools.open_student("first", None).await.unwrap();
    assert_eq!(
        tools.open_student("second", None).await.unwrap_err().code,
        "quota_exceeded"
    );
    let input = serde_json::from_value(json!({"concepts":[{"id":"a","name":"A"}]})).unwrap();
    tools.add_concepts("first", input).await.unwrap();
    let input = serde_json::from_value(json!({"concepts":[{"id":"b","name":"B"}]})).unwrap();
    assert_eq!(
        tools.add_concepts("first", input).await.unwrap_err().code,
        "quota_exceeded"
    );
    http.close();
    second.close();
    let other_dir = tempfile::tempdir().unwrap();
    let other = Arc::new(StoreManager::new(other_dir.path(), 2, Default::default()).unwrap());
    other.store("already-open").unwrap();
    let other_tools = Arc::new(Tools::new(
        other.clone(),
        ChangeFeed::new(),
        Arc::new(|| "2026-12-01T00:00:00Z".into()),
        Ids::new("test"),
        None,
        Syncer::disabled(),
    ));
    let err = match McpHttp::public(other_tools, auth.clone(), HttpOptions::default()) {
        Ok(_) => panic!("late configuration accepted"),
        Err(e) => e,
    };
    assert!(err.contains("before opening"), "{err}");
    auth.shutdown().await;
}

// T7.5: email sign-in through a fake Resend. ------------------------------------------------------

const RESEND_KEY: &str = "re_test_key";
const EMAIL_FROM: &str = "Keystone <sign-in@mail.keystone.test>";

/// A fake Resend: `POST /emails` with the bearer key, records every message it accepts.
#[derive(Default)]
struct FakeResend {
    sent: Mutex<Vec<Json>>,
    /// How long each send takes, in milliseconds.
    delay_ms: AtomicU64,
    fail: std::sync::atomic::AtomicBool,
}

async fn resend_emails(
    State(r): State<Arc<FakeResend>>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Json>,
) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some(&format!("Bearer {RESEND_KEY}"))
    {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"statusCode": 401, "name": "missing_api_key", "message": "no"})),
        )
            .into_response();
    }
    if r.fail.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let delay = r.delay_ms.load(Ordering::SeqCst);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    for field in ["from", "to", "subject", "text", "html"] {
        assert!(body.get(field).is_some(), "Resend needs `{field}`: {body}");
    }
    let n = {
        let mut sent = r.sent.lock().unwrap();
        sent.push(body);
        sent.len()
    };
    axum::Json(json!({"id": format!("00000000-0000-0000-0000-{n:012}")})).into_response()
}

impl FakeResend {
    fn count(&self) -> usize {
        self.sent.lock().unwrap().len()
    }

    fn sent_to(&self, address: &str) -> usize {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m["to"][0] == address)
            .count()
    }

    /// Waits until more than `before` messages were sent; returns the code of the last one to
    /// `to`.
    async fn code_for(&self, to: &str, before: usize) -> String {
        for _ in 0..200 {
            if self.count() > before {
                let sent = self.sent.lock().unwrap();
                let m = sent
                    .iter()
                    .rev()
                    .find(|m| m["to"][0] == to)
                    .expect("a message to this address");
                return code_in(m);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no email was sent to {to}");
    }

    /// Waits until exactly `n` messages were sent, and checks that no more follow.
    async fn settles_at(&self, n: usize) {
        for _ in 0..200 {
            if self.count() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(self.count(), n, "emails sent");
    }
}

fn code_in(m: &Json) -> String {
    let text = m["text"].as_str().unwrap();
    let i = text.find("code is ").unwrap() + 8;
    let code = text[i..i + 6].to_string();
    assert!(code.bytes().all(|b| b.is_ascii_digit()), "{text}");
    assert!(m["html"].as_str().unwrap().contains(&code));
    assert!(m["subject"].as_str().unwrap().contains(&code));
    assert_eq!(m["from"], EMAIL_FROM);
    code
}

async fn start_resend() -> (SocketAddr, Arc<FakeResend>) {
    let r = Arc::new(FakeResend::default());
    let app = Router::new()
        .route("/emails", post(resend_emails))
        .with_state(r.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, r)
}

fn email_config(addr: SocketAddr) -> keystone::mcp::auth::EmailConfig {
    keystone::mcp::auth::EmailConfig {
        api_key: Secret::new(RESEND_KEY),
        from: EMAIL_FROM.into(),
        api_base: format!("http://{addr}"),
    }
}

/// A public server with GitHub and email sign-in; `f` adjusts the public configuration.
async fn start_email(dir: &Path, f: impl FnOnce(&mut PublicConfig)) -> (Public, Arc<FakeResend>) {
    let (addr, r) = start_resend().await;
    let p = start_with(dir, HOST, |cfg, _| {
        let public = cfg.public.as_mut().unwrap();
        public.email = Some(email_config(addr));
        f(public);
    })
    .await;
    (p, r)
}

/// Starts a sign-in at `start_url` and asks for a code for `address`; returns the flow's CSRF
/// token and the code page's response.
async fn ask_code(
    p: &Public,
    b: &Browser,
    start_url: &str,
    address: &str,
) -> (String, reqwest::Response) {
    let res = b.get(start_url).await;
    assert_eq!(res.status(), 200, "the choice page");
    assert!(b.jar.lock().unwrap().contains_key(auth::FLOW_COOKIE));
    let html = res.text().await.unwrap();
    assert!(html.contains("Email me a code"), "{html}");
    let csrf = csrf_of(&html);
    let res = b
        .post_form(
            &format!("{}/auth/email", p.base),
            &[("csrf", &csrf), ("email", address)],
            Some(&p.base),
        )
        .await;
    (csrf, res)
}

async fn enter_code(p: &Public, b: &Browser, csrf: &str, code: &str) -> reqwest::Response {
    b.post_form(
        &format!("{}/auth/email/verify", p.base),
        &[("csrf", csrf), ("code", code)],
        Some(&p.base),
    )
    .await
}

/// The whole email leg: the choice page, the code, the code page. Returns the response to the
/// correct code (the consent page for MCP, a redirect for the dashboard).
async fn email_leg(
    p: &Public,
    r: &FakeResend,
    b: &Browser,
    start_url: &str,
    address: &str,
) -> reqwest::Response {
    let before = r.count();
    let (csrf, res) = ask_code(p, b, start_url, address).await;
    assert_eq!(res.status(), 200);
    let html = res.text().await.unwrap();
    assert!(html.contains("Check your email"), "{html}");
    let to = keystone::mcp::auth::email::normalize(address).unwrap();
    let code = r.code_for(&to, before).await;
    enter_code(p, b, &csrf, &code).await
}

fn em(address: &str) -> String {
    keystone::mcp::auth::email::store_id(&keystone::mcp::auth::email::normalize(address).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_email_send_is_visible_on_healthz() {
    let dir = tempfile::tempdir().unwrap();
    let (p, resend) = start_email(dir.path(), |_| {}).await;
    resend.fail.store(true, Ordering::SeqCst);
    let login = format!("{}/auth/login", p.base);
    let (_, response) = ask_code(&p, &Browser::new(&p), &login, "failure@uni.example").await;
    assert_eq!(response.status(), 200);
    for _ in 0..100 {
        let health: Json = p
            .http
            .get(format!("{}/healthz", p.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if health["email_send_failures"] == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("failed email send was not counted");
}

/// Done when: an email sign-in completes end to end through rmcp's OAuth client and lands in
/// `em-<hash>.rl`.
#[tokio::test(flavor = "multi_thread")]
async fn rmcp_client_signs_in_by_email_and_lands_in_its_own_store() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |_| {}).await;
    let challenge = post_mcp(&p, &[]).await.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_string();
    let mut m = AuthorizationManager::new(format!("{}/mcp", p.base).as_str())
        .await
        .unwrap();
    m.with_client(p.http.clone()).unwrap();
    let found = m
        .resolve_metadata_from_challenge(Some(&challenge))
        .await
        .unwrap();
    m.set_metadata(found.metadata);
    m.register_client(
        "rmcp test client",
        "http://localhost:4567/callback",
        &["keystone"],
    )
    .await
    .unwrap();
    let url = m.get_authorization_url(&["keystone"]).await.unwrap();

    let b = Browser::new(&p);
    // The choice page offers both legs.
    let choice = b.get(&url).await.text().await.unwrap();
    assert!(choice.contains("Continue with GitHub") && choice.contains("Email me a code"));
    b.forget();
    let res = email_leg(&p, &r, &b, &url, "  Ann@School.EDU ").await;
    assert_eq!(res.status(), 200);
    let html = res.text().await.unwrap();
    let id = em("Ann@School.EDU");
    assert_eq!(id, em("Ann@school.edu"), "the domain part is lower-cased");
    assert!(
        html.contains("Allow <!--email_off-->rmcp test client<!--/email_off-->"),
        "the consent page: {html}"
    );
    assert!(
        html.contains(
            "Signed in with email as <strong><!--email_off-->Ann@school.edu<!--/email_off--></strong>"
        ),
        "{html}"
    );
    assert!(html.contains(&id), "{html}");
    let back = decide(&p, &b, &html, "allow", "Asia/Kolkata").await;
    let q = query_of(&back);
    m.exchange_code_for_token_with_issuer(
        &q["code"],
        &q["state"],
        q.get("iss").map(String::as_str),
    )
    .await
    .unwrap();
    let token = m.get_access_token().await.unwrap();
    let client = mcp(&p, &token).await;
    let added = ok(&client, "add_concepts", concept("fractions")).await;
    assert_eq!(
        added["new_concepts"][0]["links"]["page"],
        format!("{}/students/{id}?concept=fractions", p.base)
    );
    m.refresh_token().await.unwrap();
    let again = mcp(&p, &m.get_access_token().await.unwrap()).await;
    assert_eq!(
        ok(&again, "progress", json!({})).await["concepts"]["total"],
        1
    );
    client.cancel().await.unwrap();
    again.cancel().await.unwrap();
    p.server.shutdown().await.unwrap();
    assert_eq!(rl_files(dir.path()), [format!("{id}.rl")]);
    let (tz, concepts) = read_store(&dir.path().join(format!("{id}.rl")));
    assert_eq!((tz.as_str(), concepts.len()), ("Asia/Kolkata", 1));
    // The address is kept on the account (for a deletion confirmation).
    let bytes = std::fs::read(dir.path().join(".auth/auth.rl")).unwrap();
    assert!(bytes.windows(14).any(|w| w == b"Ann@school.edu"));
}

/// Done when: the dashboard login works the same way.
#[tokio::test(flavor = "multi_thread")]
async fn the_dashboard_signs_in_by_email() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |_| {}).await;
    let b = Browser::new(&p);
    let res = email_leg(
        &p,
        &r,
        &b,
        &format!("{}/auth/login?next=/students", p.base),
        "bea@uni.example",
    )
    .await;
    assert_eq!(location(&res), format!("{}/students", p.base));
    assert!(!b.jar.lock().unwrap().contains_key(auth::FLOW_COOKIE));
    let me: Json = b
        .get(&format!("{}/auth/me", p.base))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(me["student"], em("bea@uni.example"));
    assert_eq!(me["login"], "bea@uni.example");
    let page = b
        .get(&format!("{}/auth/logout", p.base))
        .await
        .text()
        .await
        .unwrap();
    assert!(
        page.contains("<strong><!--email_off-->bea@uni.example<!--/email_off--></strong>"),
        "{page}"
    );
    p.server.shutdown().await.unwrap();
}

/// Done when: a wrong code, an expired code, a reused code and the sixth attempt are each
/// refused.
#[tokio::test(flavor = "multi_thread")]
async fn wrong_expired_reused_and_sixth_codes_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |c| {
        c.lifetimes.email_code = 120;
        c.limits.email_sends_per_flow = 20;
        c.limits.email_sends_per_address = Rate::new(100, Duration::from_millis(1));
    })
    .await;
    let login = format!("{}/auth/login", p.base);
    let other = |code: &str| {
        let n: u32 = code.parse().unwrap();
        format!("{:06}", (n + 1) % 1_000_000)
    };
    let wrong = auth::email::WRONG_CODE;

    // Wrong, then right: a wrong code is refused (and costs an attempt); spaces are ignored.
    let b = Browser::new(&p);
    let before = r.count();
    let (csrf, _) = ask_code(&p, &b, &login, "cat@uni.example").await;
    let code = r.code_for("cat@uni.example", before).await;
    let res = enter_code(&p, &b, &csrf, &other(&code)).await;
    assert_eq!(res.status(), 400);
    assert!(res.text().await.unwrap().contains(wrong));
    let res = enter_code(&p, &b, &csrf, "12a456").await;
    assert_eq!(res.status(), 400, "not six digits");
    let res = enter_code(&p, &b, &csrf, &format!("{} {}", &code[..3], &code[3..])).await;
    assert_eq!(location(&res), format!("{}/", p.base), "spaces are ignored");
    // Reused: the same code again, in the same browser, is refused and signs nobody in.
    let session = b.jar.lock().unwrap()[auth::SESSION_COOKIE].clone();
    b.forget();
    let res = enter_code(&p, &b, &csrf, &code).await;
    assert_eq!(res.status(), 400);
    assert!(!b.jar.lock().unwrap().contains_key(auth::SESSION_COOKIE));

    // Single use, raced: the right code sent twice at once signs in exactly once.
    let b = Browser::new(&p);
    let before = r.count();
    let (csrf, _) = ask_code(&p, &b, &login, "cat@uni.example").await;
    let code = r.code_for("cat@uni.example", before).await;
    let (x, y) = tokio::join!(
        enter_code(&p, &b, &csrf, &code),
        enter_code(&p, &b, &csrf, &code)
    );
    let found = [x.status(), y.status()]
        .iter()
        .filter(|s| **s == StatusCode::FOUND)
        .count();
    assert_eq!(found, 1, "{} {}", x.status(), y.status());

    // A new code replaces the flow's old one: ask again in the same flow until the new code
    // differs, then the old one is refused and the new one works.
    let b = Browser::new(&p);
    let before = r.count();
    let (csrf, _) = ask_code(&p, &b, &login, "cat@uni.example").await;
    let old = r.code_for("cat@uni.example", before).await;
    let mut newest = old.clone();
    for _ in 0..10 {
        let before = r.count();
        let res = b
            .post_form(
                &format!("{}/auth/email", p.base),
                &[("csrf", &csrf), ("email", "cat@uni.example")],
                Some(&p.base),
            )
            .await;
        assert_eq!(res.status(), 200);
        newest = r.code_for("cat@uni.example", before).await;
        if newest != old {
            break;
        }
    }
    assert_ne!(newest, old, "ten new codes all equal to the old one");
    assert_eq!(
        enter_code(&p, &b, &csrf, &old).await.status(),
        400,
        "replaced"
    );
    let res = enter_code(&p, &b, &csrf, &newest).await;
    assert_eq!(res.status(), StatusCode::FOUND);
    assert_ne!(b.jar.lock().unwrap()[auth::SESSION_COOKIE], session);

    // Expired: past its lifetime (the flow is still live), the right code is refused.
    let b = Browser::new(&p);
    let before = r.count();
    let (csrf, _) = ask_code(&p, &b, &login, "dan@uni.example").await;
    let code = r.code_for("dan@uni.example", before).await;
    p.advance(121);
    let res = enter_code(&p, &b, &csrf, &code).await;
    assert_eq!(res.status(), 400);
    assert!(res.text().await.unwrap().contains(wrong));

    // The sixth attempt: five wrong codes burn it, and then even the right one is refused.
    let b = Browser::new(&p);
    let before = r.count();
    let (csrf, _) = ask_code(&p, &b, &login, "eve@uni.example").await;
    let code = r.code_for("eve@uni.example", before).await;
    for _ in 0..5 {
        let res = enter_code(&p, &b, &csrf, &other(&code)).await;
        assert_eq!(res.status(), 400);
        assert!(res.text().await.unwrap().contains(wrong));
    }
    let res = enter_code(&p, &b, &csrf, &code).await;
    assert_eq!(res.status(), 400, "the sixth attempt, with the right code");
    assert!(!b.jar.lock().unwrap().contains_key(auth::SESSION_COOKIE));

    // A form without the flow's CSRF token or from another origin is refused.
    let res = enter_code(&p, &b, "forged", &code).await;
    assert_eq!(res.status(), 403);
    let res = b
        .post_form(
            &format!("{}/auth/email/verify", p.base),
            &[("csrf", &csrf), ("code", &code)],
            Some("https://evil.example"),
        )
        .await;
    assert_eq!(res.status(), 403);
    p.server.shutdown().await.unwrap();
}

/// Done when: the send limits hold per address, per IP and globally.
#[tokio::test(flavor = "multi_thread")]
async fn email_send_limits_hold_per_address_per_ip_and_per_day() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |c| {
        c.limits.email_sends_per_address = Rate::new(2, Duration::from_secs(3600));
        c.limits.email_sends_per_ip = Rate::new(3, Duration::from_secs(3600));
        c.limits.email_sends_per_day = 6;
    })
    .await;
    let login = format!("{}/auth/login", p.base);
    let send = |ip: &str, address: &str| {
        let b = Browser::at(&p, ip);
        let login = login.clone();
        let address = address.to_string();
        let p = &p;
        async move {
            let (_, res) = ask_code(p, &b, &login, &address).await;
            let status = res.status();
            let retry = res.headers().get("retry-after").is_some();
            (status, retry, res.text().await.unwrap())
        }
    };
    // Per address: three asks from three networks, two emails; the third looks the same.
    let mut pages = Vec::new();
    for ip in ["10.1.0.1", "10.1.0.2", "10.1.0.3"] {
        let (status, _, html) = send(ip, "fay@uni.example").await;
        assert_eq!(status, 200);
        pages.push(html);
    }
    r.settles_at(2).await;
    assert_eq!(r.sent_to("fay@uni.example"), 2);
    assert!(pages[2].contains("Check your email"));

    // Per client address: the fourth ask from one network is a 429.
    for (i, address) in ["g1@uni.example", "g2@uni.example", "g3@uni.example"]
        .iter()
        .enumerate()
    {
        let (status, _, _) = send("10.2.0.1", address).await;
        assert_eq!(status, 200, "ask {i}");
    }
    let (status, retry, _) = send("10.2.0.1", "g4@uni.example").await;
    assert_eq!(status, 429);
    assert!(retry, "Retry-After");
    r.settles_at(5).await;
    assert_eq!(r.sent_to("g4@uni.example"), 0);

    // Globally: the sixth email of the day goes, the seventh is refused, the next day it goes.
    assert_eq!(send("10.3.0.1", "h1@uni.example").await.0, 200);
    r.settles_at(6).await;
    let (status, _, html) = send("10.3.0.2", "h2@uni.example").await;
    assert_eq!(status, 503, "{html}");
    assert!(html.contains("today"), "{html}");
    p.advance(86_400);
    assert_eq!(send("10.3.0.3", "h2@uni.example").await.0, 200);
    r.settles_at(7).await;
    p.server.shutdown().await.unwrap();
}

/// A response's status, headers (but the date, length and cookies) and body with the CSRF
/// token and the address blanked: what may not differ between two addresses.
async fn snapshot(
    res: reqwest::Response,
    csrf: &str,
    address: &str,
) -> (StatusCode, Vec<(String, String)>, String) {
    let status = res.status();
    let mut headers: Vec<(String, String)> = res
        .headers()
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "date" | "content-length" | "set-cookie"))
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
        .collect();
    headers.sort();
    let body = res.text().await.unwrap();
    (status, headers, blank(&body, csrf, address))
}

/// The parts of the code page that depend on the request, blanked: the CSRF token and the
/// address typed, in both spellings the page carries it: raw in the text (inside the
/// `email_off` comments) and with its `@` entity-encoded in the resend field's value.
fn blank(html: &str, csrf: &str, address: &str) -> String {
    html.replace(csrf, "CSRF")
        .replace(address, "ADDRESS")
        .replace(&address.replace('@', "&#64;"), "ADDRESS")
}

/// Done when: responses do not reveal whether an address is registered (or allowed, or at its
/// own send limit), and the send does not wait on Resend.
#[tokio::test(flavor = "multi_thread")]
async fn responses_do_not_reveal_whether_an_address_is_registered() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |c| {
        c.limits.email_sends_per_address = Rate::new(2, Duration::from_secs(3600));
    })
    .await;
    let login = format!("{}/auth/login", p.base);
    // Registered: ivy completes a sign-in, so she has an account.
    let res = email_leg(&p, &r, &Browser::new(&p), &login, "ivy@uni.example").await;
    assert_eq!(res.status(), StatusCode::FOUND);
    // Resend now takes 3 s per email; the page must not wait for it.
    r.delay_ms.store(3000, Ordering::SeqCst);
    let mut seen = Vec::new();
    for address in [
        "ivy@uni.example",
        "new@uni.example",
        "new@uni.example",
        "new@uni.example",
    ] {
        let b = Browser::new(&p);
        let started = std::time::Instant::now();
        let (csrf, res) = ask_code(&p, &b, &login, address).await;
        let (status, headers) = (res.status(), res.headers().clone());
        let html = res.text().await.unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(2500),
            "{address}: the response waited for the email"
        );
        let mut headers: Vec<(String, String)> = headers
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "date" | "content-length" | "set-cookie"))
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
            .collect();
        headers.sort();
        seen.push((status, headers, blank(&html, &csrf, address)));
    }
    // Registered, unregistered, and unregistered past its own send limit: the same response.
    for other in &seen[1..] {
        assert_eq!(&seen[0], other);
    }
    // Both got codes (open sign-up); the last ask, past the address's limit, sent nothing.
    r.settles_at(4).await;
    assert_eq!(r.sent_to("ivy@uni.example"), 2);
    assert_eq!(r.sent_to("new@uni.example"), 2);
    p.server.shutdown().await.unwrap();
    // An address that never completed a sign-in is not stored.
    let bytes = std::fs::read(dir.path().join(".auth/auth.rl")).unwrap();
    assert!(bytes.windows(15).any(|w| w == b"ivy@uni.example"));
    assert!(!bytes.windows(15).any(|w| w == b"new@uni.example"));
}

/// Done when: the allowlist works by address and by domain (and GitHub entries still work
/// beside them, through the choice page's GitHub button).
#[tokio::test(flavor = "multi_thread")]
async fn the_allowlist_admits_email_addresses_and_domains() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |c| {
        let mut allow = Allowlist::default();
        allow.add_emails("ann@School.edu, @uni.example").unwrap();
        allow.add("100").unwrap();
        c.allow = allow;
    })
    .await;
    let login = format!("{}/auth/login", p.base);
    // By address (normalised the same way as at sign-in) and by domain.
    for address in ["ann@SCHOOL.edu", "bob@UNI.example"] {
        let res = email_leg(&p, &r, &Browser::new(&p), &login, address).await;
        assert_eq!(res.status(), StatusCode::FOUND, "{address}");
    }
    // Not listed (another address at a listed address's domain, a subdomain): the same page,
    // no email, and no code works.
    let mut listed_page = None;
    for address in ["carol@school.edu", "dan@sub.uni.example", "eve@uni.example"] {
        let b = Browser::new(&p);
        let (csrf, res) = ask_code(&p, &b, &login, address).await;
        assert_eq!(res.status(), 200);
        let page = blank(&res.text().await.unwrap(), &csrf, address);
        match &listed_page {
            None => listed_page = Some(page),
            Some(first) => assert_eq!(first, &page),
        }
        if address != "eve@uni.example" {
            let res = enter_code(&p, &b, &csrf, "123456").await;
            assert_eq!(res.status(), 400, "{address}");
        }
    }
    r.settles_at(3).await;
    assert_eq!(r.sent_to("eve@uni.example"), 1);
    assert_eq!(
        r.sent_to("carol@school.edu") + r.sent_to("dan@sub.uni.example"),
        0
    );
    // Wrong codes: the full verify response is the same for an allowed address (eve, who got
    // a code) and one that is not (carol, who got none), after one wrong code, after the fifth
    // (which burns the code) and after the sixth.
    let (be, bc) = (Browser::new(&p), Browser::new(&p));
    let before = r.count();
    let (csrf_e, _) = ask_code(&p, &be, &login, "eve@uni.example").await;
    let real = r.code_for("eve@uni.example", before).await;
    let guess = format!("{:06}", (real.parse::<u32>().unwrap() + 1) % 1_000_000);
    let (csrf_c, _) = ask_code(&p, &bc, &login, "carol@school.edu").await;
    for attempt in 1..=6 {
        let e = snapshot(
            enter_code(&p, &be, &csrf_e, &guess).await,
            &csrf_e,
            "eve@uni.example",
        )
        .await;
        let c = snapshot(
            enter_code(&p, &bc, &csrf_c, &guess).await,
            &csrf_c,
            "carol@school.edu",
        )
        .await;
        assert_eq!(e.0, StatusCode::BAD_REQUEST, "attempt {attempt}");
        assert_eq!(e, c, "attempt {attempt}");
    }
    r.settles_at(4).await;
    // GitHub through the choice page: id 100 is listed, id 200 is not.
    for (id, status) in [(100, StatusCode::FOUND), (200, StatusCode::FORBIDDEN)] {
        let b = Browser::new(&p);
        p.signs_in_next(id, "someone");
        let res = b.get(&login).await;
        let html = res.text().await.unwrap();
        let res = b
            .post_form(
                &format!("{}/auth/github", p.base),
                &[("csrf", &csrf_of(&html))],
                Some(&p.base),
            )
            .await;
        let to_github = location(&res);
        assert!(to_github.starts_with(&format!("http://{}/login/oauth/authorize?", p.gh_addr)));
        let back = location(&b.get(&to_github).await);
        assert_eq!(b.get(&back).await.status(), status, "gh {id}");
    }
    p.server.shutdown().await.unwrap();
}

/// Email sign-in alone is enough for public mode; GitHub's routes then say so, and the
/// configuration is checked.
#[tokio::test(flavor = "multi_thread")]
async fn email_only_public_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |c| c.github = None).await;
    let b = Browser::new(&p);
    let res = b.get(&format!("{}/auth/login", p.base)).await;
    let html = res.text().await.unwrap();
    assert!(
        html.contains("Email me a code") && !html.contains("Continue with GitHub"),
        "{html}"
    );
    let res = b
        .post_form(
            &format!("{}/auth/github", p.base),
            &[("csrf", &csrf_of(&html))],
            Some(&p.base),
        )
        .await;
    assert_eq!(res.status(), 404);
    assert_eq!(
        b.get(&format!("{}/oauth/github/callback?code=x&state=y", p.base))
            .await
            .status(),
        404
    );
    b.forget();
    let res = email_leg(
        &p,
        &r,
        &b,
        &format!("{}/auth/login", p.base),
        "zoe@uni.example",
    )
    .await;
    assert_eq!(res.status(), StatusCode::FOUND);
    p.server.shutdown().await.unwrap();

    // The binary: email flags are for public mode only, and half an email configuration fails.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args(["serve", "--http", "--email-from", EMAIL_FROM, "--data"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("for --public-host only"));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--http",
            "--public-host",
            HOST,
            "--client-ip-header",
            "none",
        ])
        .args(["--addr", "127.0.0.1:0", "--data"])
        .arg(dir.path())
        .env_remove("KEYSTONE_GITHUB_CLIENT_ID")
        .env_remove("KEYSTONE_GITHUB_CLIENT_SECRET")
        .env_remove("KEYSTONE_GITHUB_CLIENT_SECRET_FILE")
        .env_remove("KEYSTONE_RESEND_API_KEY_FILE")
        .env("KEYSTONE_RESEND_API_KEY", "re_x")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--email-from"));
}

/// The email code store on its own: single use, five attempts, replaced by a new code.
#[test]
fn the_email_code_store_is_single_use_and_bounded() {
    use auth::store::EmailCheck;
    let dir = tempfile::tempdir().unwrap();
    let store = AuthStore::open(dir.path().join("auth.rl"), 1000).unwrap();
    let check = |flow: &str, account: &str, h: &str, now: i64| {
        store.check_email_code(flow, account, h, 5, now).unwrap()
    };
    assert_eq!(check("f1", "em-a", "h1", 1000), EmailCheck::NoCode);
    store
        .put_email_code("f1", "em-a", "h1", 1600, 1000)
        .unwrap();
    assert_eq!(check("f1", "em-a", "h1", 1001), EmailCheck::Ok);
    assert_eq!(
        check("f1", "em-a", "h1", 1002),
        EmailCheck::NoCode,
        "reused"
    );
    // Two flows for one account: each has its own code, and neither can replace or burn the
    // other's.
    store
        .put_email_code("f1", "em-a", "h1", 1600, 1000)
        .unwrap();
    store
        .put_email_code("f2", "em-a", "h2", 1600, 1000)
        .unwrap();
    assert_eq!(
        check("f2", "em-a", "h1", 1001),
        EmailCheck::Wrong { left: 4 },
        "f1's code does not work in f2"
    );
    for left in [3, 2, 1] {
        assert_eq!(check("f2", "em-a", "x", 1001), EmailCheck::Wrong { left });
    }
    assert_eq!(check("f2", "em-a", "x", 1001), EmailCheck::Burned);
    assert_eq!(check("f2", "em-a", "h2", 1001), EmailCheck::NoCode, "sixth");
    assert_eq!(
        check("f1", "em-a", "h1", 1001),
        EmailCheck::Ok,
        "f1 untouched"
    );
    // A new code replaces the flow's old one; the right hash for another account is refused.
    store
        .put_email_code("f3", "em-a", "h2", 1600, 1000)
        .unwrap();
    store
        .put_email_code("f3", "em-a", "h3", 1600, 1000)
        .unwrap();
    assert_eq!(
        check("f3", "em-a", "h2", 1001),
        EmailCheck::Wrong { left: 4 },
        "replaced"
    );
    assert_eq!(
        check("f3", "em-b", "h3", 1001),
        EmailCheck::Wrong { left: 3 }
    );
    assert_eq!(check("f3", "em-a", "h3", 1001), EmailCheck::Ok);
    store.put_email_code("f4", "em-b", "h", 1600, 1000).unwrap();
    assert_eq!(check("f4", "em-b", "h", 1600), EmailCheck::Expired);
    store.put_email_code("f5", "em-c", "h", 1600, 1000).unwrap();
    assert_eq!(store.cleanup(1601, 3600).unwrap().email_codes, 1);
    store
        .upsert_email_account("em-c", "c@uni.example", 1000)
        .unwrap();
    store.checkpoint().unwrap();
}

/// Review round 1: pending codes belong to their flow. Two flows for one address (a student
/// and someone typing their address): neither replaces, guesses at or burns the other's code,
/// and each verifies only its own.
#[tokio::test(flavor = "multi_thread")]
async fn one_flow_cannot_replace_or_burn_another_flows_code() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |_| {}).await;
    let login = format!("{}/auth/login", p.base);
    let (student, other) = (Browser::at(&p, "10.9.0.1"), Browser::at(&p, "10.9.0.2"));
    let before = r.count();
    let (csrf_s, _) = ask_code(&p, &student, &login, "kim@uni.example").await;
    let mine = r.code_for("kim@uni.example", before).await;
    // The other flow asks for the same address: a code of its own, sent to the same inbox.
    let before = r.count();
    let (csrf_o, _) = ask_code(&p, &other, &login, "kim@uni.example").await;
    let theirs = r.code_for("kim@uni.example", before).await;
    // The student's code does not work in the other flow (and costs that flow an attempt) ...
    assert_eq!(enter_code(&p, &other, &csrf_o, &mine).await.status(), 400);
    // ... and five wrong guesses there burn only that flow's code.
    let wrong = |c: &str| format!("{:06}", (c.parse::<u32>().unwrap() + 7) % 1_000_000);
    let mut guess = wrong(&theirs);
    if guess == mine {
        guess = wrong(&guess);
    }
    for _ in 0..4 {
        assert_eq!(enter_code(&p, &other, &csrf_o, &guess).await.status(), 400);
    }
    assert_eq!(
        enter_code(&p, &other, &csrf_o, &theirs).await.status(),
        400,
        "the other flow's code is burned"
    );
    // The other flow's code does not work in the student's flow either; the student's own code
    // still does, after everything the other flow did.
    // (Two independent 6-digit codes are equal one time in a million.)
    assert_ne!(theirs, mine);
    assert_eq!(
        enter_code(&p, &student, &csrf_s, &theirs).await.status(),
        400
    );
    let res = enter_code(&p, &student, &csrf_s, &mine).await;
    assert_eq!(location(&res), format!("{}/", p.base));
    let me: Json = student
        .get(&format!("{}/auth/me", p.base))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(me["student"], em("kim@uni.example"));
    p.server.shutdown().await.unwrap();
}

/// Review round 1: case variants of an address are one student with one send budget; a flow
/// asks for at most a few codes.
#[tokio::test(flavor = "multi_thread")]
async fn case_variants_are_one_account_with_one_send_budget() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |c| {
        c.limits.email_sends_per_address = Rate::new(2, Duration::from_secs(3600));
    })
    .await;
    let login = format!("{}/auth/login", p.base);
    assert_eq!(em("Lee@Uni.example"), em("lee@uni.example"));
    assert_eq!(em("LEE@UNI.EXAMPLE"), em("lee@uni.example"));
    assert_ne!(
        em("lee+maths@uni.example"),
        em("lee@uni.example"),
        "+tags are kept"
    );
    // Two variants sign in as one student; the email goes to the address as typed.
    let mut students = Vec::new();
    for (i, typed) in ["Lee@Uni.example", "lEE@uni.EXAMPLE"].iter().enumerate() {
        let b = Browser::at(&p, &format!("10.8.0.{i}"));
        let res = email_leg(&p, &r, &b, &login, typed).await;
        assert_eq!(res.status(), StatusCode::FOUND, "{typed}");
        let me: Json = b
            .get(&format!("{}/auth/me", p.base))
            .await
            .json()
            .await
            .unwrap();
        students.push(me["student"].as_str().unwrap().to_string());
    }
    assert_eq!(students, [em("lee@uni.example"), em("lee@uni.example")]);
    assert_eq!(
        r.sent_to("Lee@uni.example") + r.sent_to("lEE@uni.example"),
        2
    );
    // The budget is shared: a third variant gets the usual page and no email.
    let (_, res) = ask_code(&p, &Browser::at(&p, "10.8.0.9"), &login, "LEE@uni.example").await;
    assert_eq!(res.status(), 200);
    r.settles_at(2).await;

    // Per flow: three codes, then the flow is done.
    let b = Browser::at(&p, "10.8.1.1");
    let (csrf, res) = ask_code(&p, &b, &login, "max@uni.example").await;
    assert_eq!(res.status(), 200);
    for n in 2..=4 {
        let res = b
            .post_form(
                &format!("{}/auth/email", p.base),
                &[("csrf", &csrf), ("email", "max@uni.example")],
                Some(&p.base),
            )
            .await;
        let want = if n <= 3 { 200 } else { 429 };
        assert_eq!(res.status(), want, "ask {n} in one flow");
    }
    p.server.shutdown().await.unwrap();
}

// The operator page, names and sign-in config (#74) ---------------------------------------------

/// Signs `b` in through the dashboard's GitHub leg (a GitHub-only server goes straight to
/// GitHub) and lands it back at `/` with a session cookie.
async fn dashboard_sign_in(p: &Public, b: &Browser) {
    let to_github = location(&b.get(&format!("{}/auth/login", p.base)).await);
    let back = location(&b.get(&to_github).await);
    assert_eq!(location(&b.get(&back).await), format!("{}/", p.base));
    assert!(
        b.jar.lock().unwrap().contains_key(auth::SESSION_COOKIE),
        "a dashboard session was started"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_page_is_stealth_for_everyone_but_the_operator() {
    let dir = tempfile::tempdir().unwrap();
    // Two student files, so the operator's list has someone else to show.
    for id in ["gh-100", "gh-200"] {
        std::fs::write(dir.path().join(format!("{id}.rl")), b"").unwrap();
    }
    let p = start_with(dir.path(), HOST, |cfg, _| {
        cfg.public.as_mut().unwrap().operator = Some("gh-100".into());
    })
    .await;
    let api = |path: &str| format!("{}{path}", p.base);

    // The reference: an unknown path, signed out.
    let out = Browser::new(&p);
    let unknown = out.get(&api("/nope")).await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    let unknown_body = unknown.text().await.unwrap();
    assert!(unknown_body.contains("no such page"), "{unknown_body}");
    for path in ["/operator", "/operator/"] {
        let res = out.get(&api(path)).await;
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "signed-out {path} is no redirect"
        );
        assert!(res.headers().get("location").is_none(), "signed-out {path}");
        assert_eq!(res.text().await.unwrap(), unknown_body, "signed-out {path}");
    }

    // The operator: the page shell (both spellings) and everyone's ids.
    p.signs_in_next_named(100, "op", Some("The Operator"));
    let op = Browser::new(&p);
    dashboard_sign_in(&p, &op).await;
    for path in ["/operator", "/operator/"] {
        let res = op.get(&api(path)).await;
        assert_eq!(res.status(), StatusCode::OK, "the operator's {path}");
        assert!(
            res.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/html"),
            "the operator's {path}"
        );
    }
    let students: Json = op.get(&api("/api/students")).await.json().await.unwrap();
    assert_eq!(students["students"], json!(["gh-100", "gh-200"]));
    // Only the operator's /auth/me carries the operator field (#74 review).
    let me: Json = op.get(&api("/auth/me")).await.json().await.unwrap();
    assert_eq!(me["operator"], json!(true));

    // Another signed-in student: /operator is the SPA shell fallthrough, byte for byte like
    // any unknown path signed-in — status, content-type and body all match, so nothing at
    // the HTTP layer distinguishes it (#74 review). Their /api/students is still only their
    // own id, and their /auth/me has no operator field at all.
    p.signs_in_next(200, "bob");
    let bob = Browser::new(&p);
    dashboard_sign_in(&p, &bob).await;
    let unknown_in = bob.get(&api("/definitely-not-a-route")).await;
    let (unknown_status, unknown_type, unknown_shell) = (
        unknown_in.status(),
        unknown_in.headers()["content-type"]
            .to_str()
            .unwrap()
            .to_string(),
        unknown_in.text().await.unwrap(),
    );
    assert_eq!(
        unknown_status,
        StatusCode::OK,
        "the signed-in unknown-route reference"
    );
    for path in ["/operator", "/operator/"] {
        let res = bob.get(&api(path)).await;
        assert_eq!(
            res.status(),
            unknown_status,
            "signed-in non-operator {path}"
        );
        assert_eq!(
            res.headers()["content-type"].to_str().unwrap(),
            unknown_type,
            "signed-in non-operator {path}"
        );
        assert_eq!(
            res.text().await.unwrap(),
            unknown_shell,
            "signed-in non-operator {path}"
        );
    }
    let me: Json = bob.get(&api("/auth/me")).await.json().await.unwrap();
    assert!(
        me.get("operator").is_none(),
        "a non-operator's /auth/me is exactly the pre-feature shape: {me}"
    );
    let students: Json = bob.get(&api("/api/students")).await.json().await.unwrap();
    assert_eq!(students["students"], json!(["gh-200"]));
    p.server.shutdown().await.unwrap();
}

/// With no operator configured, a signed-in `/operator` is the same shell fallthrough as any
/// unknown route, and `/auth/me` never carries the field (#74 review).
#[tokio::test(flavor = "multi_thread")]
async fn operator_page_without_an_operator_configured_is_just_an_unknown_route() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gh-100.rl"), b"").unwrap();
    let p = start(dir.path()).await;
    let api = |path: &str| format!("{}{path}", p.base);
    p.signs_in_next(100, "op");
    let b = Browser::new(&p);
    dashboard_sign_in(&p, &b).await;
    let unknown = b.get(&api("/definitely-not-a-route")).await;
    let (status, ctype, shell) = (
        unknown.status(),
        unknown.headers()["content-type"]
            .to_str()
            .unwrap()
            .to_string(),
        unknown.text().await.unwrap(),
    );
    for path in ["/operator", "/operator/"] {
        let res = b.get(&api(path)).await;
        assert_eq!(res.status(), status, "no-operator-configured {path}");
        assert_eq!(
            res.headers()["content-type"].to_str().unwrap(),
            ctype,
            "no-operator-configured {path}"
        );
        assert_eq!(
            res.text().await.unwrap(),
            shell,
            "no-operator-configured {path}"
        );
    }
    let me: Json = b.get(&api("/auth/me")).await.json().await.unwrap();
    assert!(me.get("operator").is_none(), "{me}");
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_me_names_the_person() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let api = |path: &str| format!("{}{path}", p.base);

    // A profile name is shown, and refreshed on the next sign-in.
    p.signs_in_next_named(100, "alice", Some("Alice Liddell"));
    let alice = Browser::new(&p);
    dashboard_sign_in(&p, &alice).await;
    let me: Json = alice.get(&api("/auth/me")).await.json().await.unwrap();
    assert_eq!(me["student"], "gh-100");
    assert_eq!(me["login"], "alice");
    assert_eq!(me["name"], "Alice Liddell");
    p.signs_in_next_named(100, "alice", Some("Alice Changed"));
    let again = Browser::new(&p);
    dashboard_sign_in(&p, &again).await;
    let me: Json = again.get(&api("/auth/me")).await.json().await.unwrap();
    assert_eq!(me["name"], "Alice Changed", "refreshed at sign-in");

    // A null profile name, and a response with no name field at all (an account from before
    // names were stored reads the same way), fall back to the login.
    p.signs_in_next_named(101, "bob", None);
    let bob = Browser::new(&p);
    dashboard_sign_in(&p, &bob).await;
    let me: Json = bob.get(&api("/auth/me")).await.json().await.unwrap();
    assert_eq!(me["name"], "bob");

    p.signs_in_next(102, "carol");
    let carol = Browser::new(&p);
    dashboard_sign_in(&p, &carol).await;
    let me: Json = carol.get(&api("/auth/me")).await.json().await.unwrap();
    assert_eq!(me["name"], "carol");
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_email_account_s_name_is_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let (p, r) = start_email(dir.path(), |_| {}).await;
    let b = Browser::new(&p);
    let res = email_leg(
        &p,
        &r,
        &b,
        &format!("{}/auth/login", p.base),
        "ann@school.edu",
    )
    .await;
    assert_eq!(location(&res), format!("{}/", p.base));
    let me: Json = b
        .get(&format!("{}/auth/me", p.base))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(me["student"], em("ann@school.edu"));
    assert_eq!(me["login"], "ann@school.edu");
    assert_eq!(me["name"], "ann@school.edu");
    assert!(
        me.get("operator").is_none(),
        "no operator configured here: {me}"
    );
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_config_reports_the_configured_methods() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let res = p
        .http
        .get(format!("{}/auth/config", p.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "signed-out, like /auth/me");
    assert!(
        res.headers()["cache-control"]
            .to_str()
            .unwrap()
            .contains("no-store"),
        "no-store, like /auth/me"
    );
    let cfg: Json = res.json().await.unwrap();
    assert_eq!(cfg, json!({"github": true, "email": false}));
    // A wrong host is refused like every other auth route.
    let res = p
        .http
        .get(format!("{}/auth/config", p.base))
        .header("host", "elsewhere.test")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    p.server.shutdown().await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (p, _r) = start_email(dir.path(), |_| {}).await;
    let cfg: Json = p
        .http
        .get(format!("{}/auth/config", p.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg, json!({"github": true, "email": true}));
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_restores_auth_store_and_live_session() {
    let dir = tempfile::tempdir().unwrap();
    let custom_auth = dir.path().join(".private-auth").join("shared-auth.rl");
    let backup_dir = dir.path().join("backups");
    let p = start_with(dir.path(), HOST, move |cfg, _| {
        cfg.backup_dir = Some(backup_dir);
        cfg.public.as_mut().unwrap().auth_store = Some(custom_auth);
    })
    .await;
    let auth = p.server.auth().unwrap();
    auth.store()
        .upsert_account("gh-42", 42, "test-user", None, 10)
        .unwrap();
    let (token, _) = auth.store().create_session("gh-42", 1000, 10, 0).unwrap();
    let snapshot = keystone::backup::snapshot(
        p.server.manager(),
        Some(auth),
        &dir.path().join("manual-backups"),
        14,
    )
    .unwrap();
    let manifest: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(snapshot.join("manifest.json")).unwrap())
            .unwrap();
    assert!(
        manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == ".auth/auth.rl")
    );
    let restored = dir.path().join("restored");
    keystone::backup::restore(&snapshot, &restored).unwrap();
    let restored_auth =
        keystone::mcp::auth::store::AuthStore::open(restored.join(".auth/auth.rl"), 10).unwrap();
    assert_eq!(
        restored_auth.session(&token, 11).unwrap().unwrap().0,
        "gh-42"
    );
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_skips_pending_store_only_after_auth_revocation_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path()).await;
    let auth = p.server.auth().unwrap();
    auth.store()
        .upsert_account("gh-42", 42, "test-user", None, 10)
        .unwrap();
    let (token, _) = auth.store().create_session("gh-42", 1000, 10, 0).unwrap();
    p.server.manager().store("ann").unwrap();
    p.server.manager().store("gh-42").unwrap();

    // A durable marker by itself is not proof that credentials were revoked. Keep failing
    // closed until account deletion's auth transaction has completed.
    let deletion_lease = p.server.manager().begin_deletion("gh-42").unwrap();
    drop(deletion_lease);
    let root = dir.path().join("backups");
    assert!(keystone::backup::snapshot(p.server.manager(), Some(auth), &root, 14).is_err());

    auth.store().delete_account("gh-42").unwrap();
    auth.store().checkpoint().unwrap();
    let snapshot = keystone::backup::snapshot(p.server.manager(), Some(auth), &root, 14).unwrap();
    let manifest: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(snapshot.join("manifest.json")).unwrap())
            .unwrap();
    let paths: Vec<_> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(paths.contains(&"ann.rl"));
    assert!(!paths.contains(&"gh-42.rl"));
    assert!(paths.contains(&".auth/auth.rl"));

    let restored = dir.path().join("restored");
    keystone::backup::restore(&snapshot, &restored).unwrap();
    let restored_manager =
        keystone::store::StoreManager::new(&restored, 1, keystone::schema::StoreConfig::default())
            .unwrap();
    assert_eq!(restored_manager.students().unwrap(), vec!["ann"]);
    let restored_auth =
        keystone::mcp::auth::store::AuthStore::open(restored.join(".auth/auth.rl"), 10).unwrap();
    assert!(restored_auth.session(&token, 11).unwrap().is_none());
    p.server.shutdown().await.unwrap();
}

#[test]
fn delete_account_credentials_are_isolated_and_atomic() {
    use auth::store::{ClientInfo, CodeGrant, Redeem, TokenTtl};
    let dir = tempfile::tempdir().unwrap();
    let store = AuthStore::open(dir.path().join("auth.rl"), 1000).unwrap();
    for (id, n) in [("gh-1", 1), ("gh-2", 2)] {
        store.upsert_account(id, n, id, None, 1000).unwrap();
    }
    store
        .create_client(
            &ClientInfo {
                id: "kc_1".into(),
                name: "c".into(),
                redirect_uris: vec![CALLBACK.into()],
                kind: "dcr".into(),
            },
            1000,
            10,
        )
        .unwrap();
    let v = verifier();
    let make_code = |account: &str| {
        store
            .create_code(
                &CodeGrant {
                    client: "kc_1".into(),
                    redirect_uri: CALLBACK.into(),
                    challenge: s256(&v),
                    resource: "https://k.example/mcp".into(),
                    scope: "keystone".into(),
                    account: account.into(),
                    tz: None,
                },
                2000,
            )
            .unwrap()
    };
    let ttl = TokenTtl {
        access: 3600,
        refresh: 86400,
        grant: 86400,
        grace: 0,
        max_grants: 0,
    };
    let redeem = Redeem {
        client: "kc_1",
        redirect_uri: CALLBACK,
        verifier: &v,
        resource: Some("https://k.example/mcp"),
    };
    let token1 = store
        .redeem_code(&make_code("gh-1"), &redeem, ttl, 1010)
        .unwrap();
    let token2 = store
        .redeem_code(&make_code("gh-2"), &redeem, ttl, 1010)
        .unwrap();
    let pending = make_code("gh-1");
    let (session1, _) = store.create_session("gh-1", 2000, 1000, 0).unwrap();
    let (session2, _) = store.create_session("gh-2", 2000, 1000, 0).unwrap();
    store
        .put_email_code("flow1", "gh-1", "hash1", 2000, 1000)
        .unwrap();
    store
        .put_email_code("flow2", "gh-2", "hash2", 2000, 1000)
        .unwrap();
    store.delete_account("gh-1").unwrap();
    assert_eq!(
        store
            .check_email_code("flow1", "gh-1", "hash1", 5, 1011)
            .unwrap(),
        auth::store::EmailCheck::NoCode
    );
    assert_eq!(
        store
            .check_email_code("flow2", "gh-2", "hash2", 5, 1011)
            .unwrap(),
        auth::store::EmailCheck::Ok
    );
    assert!(store.session(&session1, 1011).unwrap().is_none());
    assert!(store.access(&token1.access, 1011).unwrap().is_none());
    assert!(
        store
            .refresh(&token1.refresh, "kc_1", None, ttl, 1011)
            .is_err()
    );
    assert!(store.redeem_code(&pending, &redeem, ttl, 1011).is_err());
    assert!(store.session(&session2, 1011).unwrap().is_some());
    assert!(store.access(&token2.access, 1011).unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn account_delete_requires_session_csrf_and_exact_name() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |_, _| {}).await;
    let b = Browser::new(&p);
    let url = format!("{}/auth/account/delete", p.base);
    assert_eq!(b.post_form(&url, &[], Some(&p.base)).await.status(), 401);
    let cookie = dashboard_login(&p, &b, (101, "alice")).await;
    let other = Browser::new(&p);
    dashboard_login(&p, &other, (102, "bob")).await;
    let client = register(&p, CALLBACK).await;
    let stale_access = sign_in(&p, &client, (101, "alice")).await.access;
    let opened = post_mcp(&p, &[("authorization", &format!("Bearer {stale_access}"))]).await;
    assert!(opened.status().is_success(), "{}", opened.status());
    let old_mcp_session = opened
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    p.server.manager().store("gh-101").unwrap();
    p.server.manager().store("gh-102").unwrap();
    let me: Json = b
        .get(&format!("{}/auth/me", p.base))
        .await
        .json()
        .await
        .unwrap();
    let csrf = me["csrf"].as_str().unwrap();
    assert_eq!(b.get(&url).await.status(), 200);
    assert_eq!(
        b.post_form(
            &url,
            &[("csrf", "bad"), ("confirmation", "alice")],
            Some(&p.base)
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        b.post_form(
            &url,
            &[("csrf", csrf), ("confirmation", "Alice")],
            Some(&p.base)
        )
        .await
        .status(),
        400
    );
    assert_eq!(
        b.post_form(
            &url,
            &[("csrf", csrf), ("confirmation", "alice")],
            Some("https://evil.example")
        )
        .await
        .status(),
        403
    );
    let deleted = b
        .post_form(
            &url,
            &[("csrf", csrf), ("confirmation", "alice")],
            Some(&p.base),
        )
        .await;
    assert_eq!(deleted.status(), 200);
    assert!(
        deleted
            .text()
            .await
            .unwrap()
            .contains("14 days after upload")
    );
    assert!(!dir.path().join("gh-101.rl").exists());
    assert!(dir.path().join("gh-102.rl").exists());
    assert_eq!(
        other.get(&format!("{}/auth/me", p.base)).await.status(),
        200
    );
    let stale = p
        .http
        .get(format!("{}/auth/me", p.base))
        .header("cookie", format!("{}={cookie}", auth::SESSION_COOKIE))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 401);
    assert!(!dir.path().join(".deletions/gh-101").exists());
    assert_eq!(status_with_token(&p, &stale_access).await.0, 401);
    // The deleted account can sign in again immediately, in the same process, with a new
    // session and an empty study store.
    let fresh_access = sign_in(&p, &client, (101, "alice")).await.access;
    let old_session = post_mcp(
        &p,
        &[
            ("authorization", &format!("Bearer {fresh_access}")),
            ("mcp-session-id", &old_mcp_session),
            ("mcp-protocol-version", "2025-06-18"),
        ],
    )
    .await;
    assert_eq!(old_session.status(), StatusCode::NOT_FOUND);
    assert!(!dir.path().join("gh-101.rl").exists());
    let fresh_mcp = mcp(&p, &fresh_access).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let fresh_progress = call_raw(&fresh_mcp, "progress", json!({})).await;
    assert_ne!(fresh_progress.is_error, Some(true));
    let fresh = Browser::new(&p);
    dashboard_login(&p, &fresh, (101, "alice")).await;
    assert_eq!(
        fresh.get(&format!("{}/auth/me", p.base)).await.status(),
        200
    );
    assert!(dir.path().join("gh-101.rl").exists());
    p.server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn account_delete_refuses_an_expired_cookie() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |_, _| {}).await;
    let browser = Browser::new(&p);
    dashboard_login(&p, &browser, (111, "expired")).await;
    p.server.manager().store("gh-111").unwrap();
    let me: Json = browser
        .get(&format!("{}/auth/me", p.base))
        .await
        .json()
        .await
        .unwrap();
    p.advance(7 * 86_400 + 1);
    let response = browser
        .post_form(
            &format!("{}/auth/account/delete", p.base),
            &[
                ("csrf", me["csrf"].as_str().unwrap()),
                ("confirmation", "expired"),
            ],
            Some(&p.base),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!dir.path().join(".deletions/gh-111").exists());
    assert!(dir.path().join("gh-111.rl").exists());
    p.server.shutdown().await.unwrap();
}
