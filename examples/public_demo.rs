//! A throwaway public-mode server for the Playwright check of Keystone's own sign-in forms
//! (`web/e2e/public.spec.ts`).
//!
//! ```sh
//! timeout 120 cargo run --example public_demo -- 8443
//! ```
//!
//! Serves public mode for the host `keystone.test` on a free loopback port, plain HTTP, with
//! GitHub and email sign-in both on, so the sign-in choice page is shown. The argument is the
//! port of the TLS proxy in front (the browser test runs one, as production has one): the base
//! URL is `https://keystone.test:PORT`, and GitHub's authorize page, which only the browser
//! loads, is `https://github.test:PORT/login/oauth/authorize` (the proxy answers it by sending
//! the browser straight back with a code). GitHub's token and user endpoints are fakes in this
//! process that sign everyone in as `demo`; the email sender accepts and drops every message.
//! Prints `public on https://keystone.test:PORT at 127.0.0.1:N` to stderr once it is listening,
//! and stops when stdin closes. It is not part of the product.

use std::io::Read;
use std::net::SocketAddr;

use axum::Router;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use keystone::mcp::auth::{
    CLIENT_IP_NONE, EmailConfig, GithubConfig, GithubEndpoints, PublicConfig, Secret,
};
use keystone::serve::{self, HttpConfig};
use serde_json::json;

const HOST: &str = "keystone.test";

async fn gh_token() -> Response {
    axum::Json(json!({"access_token": "gho_demo", "token_type": "bearer", "scope": ""}))
        .into_response()
}

async fn gh_user() -> Response {
    axum::Json(json!({"id": 1, "login": "demo", "name": "Demo Student", "type": "User"}))
        .into_response()
}

async fn resend() -> Response {
    axum::Json(json!({"id": "dropped"})).into_response()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let proxy: u16 = std::env::args()
        .nth(1)
        .ok_or("usage: public_demo PROXY_PORT")?
        .parse()?;
    let base = format!("https://{HOST}:{proxy}");

    let fakes = Router::new()
        .route("/login/oauth/access_token", post(gh_token))
        .route("/user", get(gh_user))
        .route("/emails", post(resend));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let fake = listener.local_addr()?;
    tokio::spawn(async move { axum::serve(listener, fakes).await });

    let dir = tempfile::tempdir()?;
    let mut public = PublicConfig::new(HOST);
    public.base_url = Some(base.clone());
    public.github = Some(GithubConfig {
        client_id: "demo-gh-client".into(),
        client_secret: Secret::new("demo-gh-secret"),
        endpoints: GithubEndpoints {
            // Loaded by the browser only, and answered by the test's proxy.
            authorize: format!("https://github.test:{proxy}/login/oauth/authorize"),
            token: format!("http://{fake}/login/oauth/access_token"),
            user: format!("http://{fake}/user"),
        },
    });
    public.email = Some(EmailConfig {
        api_key: Secret::new("re_demo"),
        from: "Keystone <keystone@keystone.test>".into(),
        api_base: format!("http://{fake}"),
    });
    // The demo user (`gh-1`) is the operator, so the e2e tests can open /operator as it.
    public.operator = Some("gh-1".into());
    public.client_ip_header = Some(CLIENT_IP_NONE.into());
    let mut cfg = HttpConfig::new(dir.path());
    cfg.addr = SocketAddr::from(([127, 0, 0, 1], 0));
    cfg.public = Some(public);
    let server = serve::start(cfg).await?;
    // The demo user's own (empty) store, so its dashboard and the operator list have a student.
    server
        .manager()
        .with_connection("gh-1", |_| Ok(()))
        .unwrap();
    eprintln!("public on {base} at {}", server.addr());

    // Until stdin closes (the test ends, or `timeout` kills the parent).
    tokio::task::spawn_blocking(|| {
        let mut sink = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut sink);
    })
    .await?;
    server.shutdown().await?;
    Ok(())
}
