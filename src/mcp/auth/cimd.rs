//! OAuth Client ID Metadata Documents (draft-ietf-oauth-client-id-metadata-document-00, the MCP
//! spec's preferred registration): a client whose `client_id` is an HTTPS URL, whose metadata
//! (name, redirect URIs) Keystone fetches from that URL.
//!
//! Fetching a URL a stranger names is a server-side request forgery risk, so Keystone fetches
//! only from the origins the operator trusts (`--cimd-origin`, none by default; then CIMD is not
//! advertised and clients fall back to Dynamic Client Registration). Each fetch: `https` (plain
//! `http` only for a configured loopback origin, for tests), no redirects, 5 s, at most 64 KiB,
//! and the document's `client_id` must equal the URL exactly. Documents are cached in memory
//! for their `max-age` (capped at an hour, 5 minutes without one).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use url::Url;

use super::store::ClientInfo;

/// Largest metadata document.
const MAX_DOCUMENT: usize = 64 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_TTL_S: i64 = 300;
const MAX_TTL_S: i64 = 3600;
/// Most cached documents (the origins are trusted, so this is a guard, not a limit).
const MAX_CACHED: usize = 256;

/// Checks a configured trusted origin (`https://claude.ai`): a bare `https` origin, or `http`
/// with a loopback host.
pub fn parse_origin(origin: &str) -> Result<Url, String> {
    let url = Url::parse(origin).map_err(|e| format!("bad --cimd-origin `{origin}`: {e}"))?;
    let loopback = matches!(
        url.host(),
        Some(url::Host::Ipv4(a)) if a.is_loopback()
    ) || matches!(url.host(), Some(url::Host::Ipv6(a)) if a.is_loopback())
        || url.host_str() == Some("localhost");
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !scheme_ok
        || url.host().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(format!(
            "--cimd-origin `{origin}` must be an origin such as https://claude.ai (https, or http \
             on a loopback host)"
        ));
    }
    Ok(url)
}

/// Whether `client_id` is shaped like a metadata-document URL (an `https` URL with a path), so
/// it is never looked up as a registered id.
pub fn is_url_client_id(client_id: &str) -> bool {
    client_id.starts_with("https://") || client_id.starts_with("http://")
}

#[derive(Deserialize)]
struct Document {
    client_id: String,
    client_name: Option<String>,
    redirect_uris: Vec<String>,
    token_endpoint_auth_method: Option<String>,
}

struct Cached {
    client: ClientInfo,
    until_s: i64,
}

/// The fetcher and its cache.
pub struct Cimd {
    origins: Vec<Url>,
    http: reqwest::Client,
    cache: Mutex<HashMap<String, Cached>>,
}

impl Cimd {
    pub fn new(origins: Vec<Url>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT)
            .user_agent(concat!("keystone/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(Self {
            origins,
            http,
            cache: Mutex::default(),
        })
    }

    /// Whether metadata documents are accepted at all (advertised in the AS metadata).
    pub fn enabled(&self) -> bool {
        !self.origins.is_empty()
    }

    /// The client a metadata-document `client_id` names, fetched (or cached). `Err` says why it
    /// is refused, for the error page.
    pub async fn client(&self, client_id: &str, now_s: i64) -> Result<ClientInfo, String> {
        let url = Url::parse(client_id).map_err(|_| "client_id is not a valid URL".to_string())?;
        if url.path() == "/" || url.fragment().is_some() || !url.username().is_empty() {
            return Err("a URL client_id needs a path and no fragment or user info".into());
        }
        if !self.origins.iter().any(|o| o.origin() == url.origin()) {
            return Err(format!(
                "client metadata documents are accepted only from trusted origins; {} is not one",
                url.origin().ascii_serialization()
            ));
        }
        if let Some(c) = self.lock().get(client_id)
            && c.until_s > now_s
        {
            return Ok(c.client.clone());
        }
        let (client, ttl) = self.fetch(&url).await?;
        let mut cache = self.lock();
        if cache.len() >= MAX_CACHED {
            cache.retain(|_, c| c.until_s > now_s);
            if cache.len() >= MAX_CACHED {
                cache.clear();
            }
        }
        cache.insert(
            client_id.to_string(),
            Cached {
                client: client.clone(),
                until_s: now_s + ttl,
            },
        );
        Ok(client)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn fetch(&self, url: &Url) -> Result<(ClientInfo, i64), String> {
        let fail = |e: String| format!("cannot fetch the client metadata document: {e}");
        let mut res = self
            .http
            .get(url.as_str())
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| fail(e.to_string()))?;
        if !res.status().is_success() {
            return Err(fail(format!("HTTP {}", res.status())));
        }
        let ttl = res
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .and_then(max_age)
            .unwrap_or(DEFAULT_TTL_S)
            .clamp(0, MAX_TTL_S);
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| fail(e.to_string()))? {
            if body.len() + chunk.len() > MAX_DOCUMENT {
                return Err(fail("larger than 64 KiB".into()));
            }
            body.extend_from_slice(&chunk);
        }
        let doc: Document =
            serde_json::from_slice(&body).map_err(|e| fail(format!("not valid metadata: {e}")))?;
        if doc.client_id != url.as_str() {
            return Err("the metadata document's client_id does not match its URL".into());
        }
        if doc
            .token_endpoint_auth_method
            .as_deref()
            .is_some_and(|m| m != "none")
        {
            return Err(
                "only public clients (token_endpoint_auth_method none) are supported".into(),
            );
        }
        let redirect_uris = super::oauth::check_redirect_uris(&doc.redirect_uris)?;
        let name = super::oauth::check_client_name(doc.client_name.as_deref())?;
        Ok((
            ClientInfo {
                id: doc.client_id,
                name,
                redirect_uris,
                kind: "cimd".into(),
            },
            ttl,
        ))
    }
}

fn max_age(cache_control: &str) -> Option<i64> {
    cache_control.split(',').find_map(|d| {
        let d = d.trim();
        if d.eq_ignore_ascii_case("no-store") || d.eq_ignore_ascii_case("no-cache") {
            return Some(0);
        }
        d.strip_prefix("max-age=")?.trim().parse().ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_must_be_https_or_loopback() {
        assert!(parse_origin("https://claude.ai").is_ok());
        assert!(parse_origin("http://127.0.0.1:9000").is_ok());
        assert!(parse_origin("http://claude.ai").is_err());
        assert!(parse_origin("https://claude.ai/x").is_err());
        assert!(parse_origin("claude.ai").is_err());
    }

    #[test]
    fn cache_control() {
        assert_eq!(max_age("public, max-age=600"), Some(600));
        assert_eq!(max_age("no-store"), Some(0));
        assert_eq!(max_age("public"), None);
    }
}
