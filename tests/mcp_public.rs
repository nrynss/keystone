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

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use keystone::dashboard::json::rows;
use keystone::mcp::auth::{
    self, AuthClock, AuthStore, GithubConfig, GithubEndpoints, PublicConfig, Secret, s256,
};
use keystone::queries;
use keystone::schema;
use keystone::serve::{self, HttpConfig, HttpServer};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{Peer, RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::auth::AuthorizationManager;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value as Json, json};

const HOST: &str = "keystone.test";
const GH_CLIENT_ID: &str = "test-gh-client";
const GH_SECRET: &str = "test-gh-secret";
const CALLBACK: &str = "https://client.example/callback";

// The fake GitHub ---------------------------------------------------------------------------------

/// A fake GitHub user: (numeric id, login).
type GhUser = (u64, String);

#[derive(Default)]
struct FakeGithub {
    /// Who signs in next: (numeric id, login).
    user: Mutex<(u64, String)>,
    /// GitHub code -> (user, PKCE challenge).
    codes: Mutex<HashMap<String, (GhUser, String)>>,
    /// GitHub access token -> user.
    tokens: Mutex<HashMap<String, (u64, String)>>,
    n: AtomicU64,
    /// The client metadata document served at /client.json.
    cimd: Mutex<Option<Json>>,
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
    match gh.tokens.lock().unwrap().get(token) {
        Some((id, login)) => {
            axum::Json(json!({"id": id, "login": login, "type": "User"})).into_response()
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn gh_cimd(State(gh): State<Arc<FakeGithub>>) -> Response {
    match gh.cimd.lock().unwrap().clone() {
        Some(doc) => axum::Json(doc).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn start_github() -> (SocketAddr, Arc<FakeGithub>) {
    let gh = Arc::new(FakeGithub::default());
    let app = Router::new()
        .route("/login/oauth/authorize", get(gh_authorize))
        .route("/login/oauth/access_token", post(gh_token))
        .route("/user", get(gh_user))
        .route("/client.json", get(gh_cimd))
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
    let port = free_port();
    let base = format!("http://{host}:{port}");
    let offset = Arc::new(AtomicI64::new(0));
    let clock = {
        let offset = offset.clone();
        AuthClock::new(move || AuthClock::system().now() + offset.load(Ordering::SeqCst))
    };
    let mut public = PublicConfig::new(host);
    public.base_url = Some(base.clone());
    public.github = Some(github_config(gh_addr));
    public.clock = clock;
    let mut cfg = HttpConfig::new(dir);
    cfg.addr = SocketAddr::from(([127, 0, 0, 1], port));
    cfg.public = Some(public);
    f(&mut cfg, gh_addr);
    let server = serve::start(cfg).await.unwrap();
    Public {
        server,
        base,
        offset,
        gh_addr,
        gh,
        http: client_for(port, host),
    }
}

impl Public {
    fn advance(&self, secs: i64) {
        self.offset.fetch_add(secs, Ordering::SeqCst);
    }

    fn signs_in_next(&self, id: u64, login: &str) {
        *self.gh.user.lock().unwrap() = (id, login.to_string());
    }
}

// A browser: follows nothing by itself, keeps keystone.test's cookies. ----------------------------

struct Browser {
    http: reqwest::Client,
    host: String,
    jar: Mutex<HashMap<String, String>>,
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
        let mut req = self.http.get(url);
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
        let mut req = self.http.post(url).form(form);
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

    fn forget(&self) {
        self.jar.lock().unwrap().clear();
    }
}

fn location(res: &reqwest::Response) -> String {
    assert_eq!(res.status(), StatusCode::FOUND, "{res:?}");
    res.headers()["location"].to_str().unwrap().to_string()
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
    location(&res)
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

type Client = RunningService<RoleClient, ()>;

async fn mcp(p: &Public, token: &str) -> Client {
    let cfg =
        StreamableHttpClientTransportConfig::with_uri(format!("{}/mcp", p.base)).auth_header(token);
    let transport = StreamableHttpClientTransport::with_client(p.http.clone(), cfg);
    tokio::time::timeout(Duration::from_secs(30), ().serve(transport))
        .await
        .expect("initialize timed out")
        .unwrap()
}

async fn call_raw(peer: &Peer<RoleClient>, name: &str, args: Json) -> CallToolResult {
    tokio::time::timeout(
        Duration::from_secs(60),
        peer.call_tool(
            CallToolRequestParams::new(name.to_string())
                .with_arguments(args.as_object().unwrap().clone()),
        ),
    )
    .await
    .expect("tool call timed out")
    .unwrap()
}

async fn ok(peer: &Peer<RoleClient>, name: &str, args: Json) -> Json {
    let r = call_raw(peer, name, args).await;
    let v = r.structured_content.clone().expect("structured content");
    assert_eq!(r.is_error, Some(false), "{name}: {v}");
    v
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

fn rl_files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let n = e.unwrap().file_name().into_string().unwrap();
            n.ends_with(".rl").then_some(n)
        })
        .collect();
    v.sort();
    v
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
    let added = ok(&client, "add_concepts", concept("fractions")).await;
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
    let back = location(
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

    // t1's refresh token again: reuse. The family is revoked, the newest tokens included.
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

    // A's MCP session with B's token: the session is pinned to A.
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
    let text = res.text().await.unwrap();
    assert!(text.contains("belongs to another student"), "{text}");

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
    let to_login = location(&browser.get(&api("/students/gh-100")).await);
    assert!(
        to_login.starts_with(&api("/auth/login?next=")),
        "{to_login}"
    );
    p.signs_in_next(100, "alice");
    let to_github = location(&browser.get(&to_login).await);
    let back = location(&browser.get(&to_github).await);
    let home = location(&browser.get(&back).await);
    assert_eq!(home, api("/students/gh-100"));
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
    p.server.shutdown().await.unwrap();
}

/// Client ID Metadata Documents, from a trusted origin only.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_id_metadata_document_client_signs_in() {
    let dir = tempfile::tempdir().unwrap();
    let p = start_with(dir.path(), HOST, |cfg, gh| {
        cfg.public.as_mut().unwrap().cimd_origins = vec![format!("http://{gh}")];
    })
    .await;
    let client_id = format!("http://{}/client.json", p.gh_addr);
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
    // From an untrusted origin, or a document whose client_id differs: an error page.
    let res = b
        .get(&authorize_url(
            &p,
            &OAuthClient {
                id: "https://untrusted.example/client.json".into(),
                redirect: c.redirect.clone(),
            },
            &s256(&v),
            "m",
        ))
        .await;
    assert_eq!(res.status(), 400);
    p.server.shutdown().await.unwrap();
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
    // Two hours: the access token and the unredeemed code are gone; the refresh token stays.
    p.advance(2 * 3600);
    let c1 = auth.cleanup().await.unwrap();
    assert_eq!(
        c1.codes, 2,
        "the redeemed code (kept to spot reuse) and the unredeemed one: {c1:?}"
    );
    assert!(c1.access >= 1, "{c1:?}");
    assert_eq!(c1.grants, 0, "{c1:?}");
    let (s, body) = refresh(&p, &c, &t.refresh).await;
    assert_eq!(s, 200, "{body}");
    // Two days: the unused client goes; the client holding a grant stays.
    p.advance(2 * 86_400);
    let c2 = auth.cleanup().await.unwrap();
    assert_eq!(c2.clients, 1, "{c2:?}");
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
    store.upsert_account("gh-1", 1, "one", 1000).unwrap();
    store
        .create_client(
            &ClientInfo {
                id: "kc_1".into(),
                name: "c".into(),
                redirect_uris: vec![CALLBACK.into()],
                kind: "dcr".into(),
            },
            1000,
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
    assert!(store.session("kss_nothing", 1000).unwrap().is_none());
    let s = store.create_session("gh-1", 2000, 1000).unwrap();
    assert_eq!(store.session(&s, 1500).unwrap().unwrap().0, "gh-1");
    assert!(store.session(&s, 2000).unwrap().is_none());
    store.delete_session(&s).unwrap();
    assert!(store.revoke("ksa_unknown", None).is_ok_and(|r| !r));
    store.checkpoint().unwrap();
}
