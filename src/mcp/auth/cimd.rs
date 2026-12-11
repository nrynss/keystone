//! OAuth Client ID Metadata Documents (draft-ietf-oauth-client-id-metadata-document-00, the MCP
//! spec's preferred registration): a client whose `client_id` is an HTTPS URL, whose metadata
//! (name, redirect URIs) Keystone fetches from that URL.
//!
//! Fetching a URL a stranger names is a server-side request forgery risk, so Keystone fetches
//! only under the URL prefixes the operator trusts (`--cimd-origin https://claude.ai/oauth/`:
//! an origin and a path ending in `/`; none by default, and then CIMD is not advertised and
//! clients fall back to Dynamic Client Registration). Each fetch: `https` (plain `http` only for
//! a configured loopback prefix, for tests), no redirects, 5 s, at most 64 KiB, a JSON content
//! type, and the document's `client_id` must equal the requested `client_id` exactly (the same
//! spelling that is then stored: nothing is normalised). Documents are cached in memory for
//! their `max-age` (at least a minute, at most an hour, 5 minutes without one); a failed fetch
//! is remembered for 30 s; a full cache forgets its least recently used entry. Fetches are
//! single flight per URL (a burst of authorization requests for one client costs one fetch, and
//! a slow client does not hold up another), and at most a few run at once.
//!
//! The prefix check is on the parsed path, so a `client_id` whose path could mean something
//! else to the server that serves it is refused: percent-encoded `/`, `\`, `.` or `%`
//! (double encoding), a backslash, a `;` (path parameters, which some servers strip before
//! routing: `..;/x.json`), or a `.` or `..` segment (`https://claude.ai/oauth/..%2fother.json`).
//!
//! Error pages say only that a document could not be fetched or used; the transport error and
//! the URL go to the debug log.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use url::Url;

use super::store::ClientInfo;

/// Largest metadata document.
const MAX_DOCUMENT: usize = 64 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_TTL_S: i64 = 300;
const MIN_TTL_S: i64 = 60;
const MAX_TTL_S: i64 = 3600;
/// How long a failed fetch is remembered.
const FAILED_TTL_S: i64 = 30;
/// Most cached documents (the origins are trusted, so this is a guard, not a limit).
const MAX_CACHED: usize = 256;
/// Most fetches at once (of different URLs).
const MAX_FETCHES: usize = 8;

/// Whether a URL path says only what it seems to: no percent-encoded `/`, `\`, `.` or `%`, no
/// backslash, no `;`, and no `.` or `..` segment. Another server may decode or strip those after
/// Keystone's prefix check and serve a document from outside the trusted prefix.
pub fn plain_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !["%2f", "%5c", "%2e", "%25"]
        .iter()
        .any(|e| lower.contains(e))
        && !path.contains('\\')
        && !path.contains(';')
        && !path.split('/').any(|seg| seg == "." || seg == "..")
}

/// Checks a configured trusted prefix (`https://claude.ai/oauth/`): `https` (or `http` with a
/// loopback host), no query, fragment or user info, and a path ending in `/` (a bare origin is
/// the prefix `/`).
pub fn parse_prefix(prefix: &str) -> Result<Url, String> {
    let url = Url::parse(prefix).map_err(|e| format!("bad --cimd-origin `{prefix}`: {e}"))?;
    let loopback = matches!(
        url.host(),
        Some(url::Host::Ipv4(a)) if a.is_loopback()
    ) || matches!(url.host(), Some(url::Host::Ipv6(a)) if a.is_loopback())
        || url.host_str() == Some("localhost");
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !scheme_ok
        || url.host().is_none()
        || !url.path().ends_with('/')
        || Url::query(&url).is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(format!(
            "--cimd-origin `{prefix}` must be an https URL prefix ending in `/`, such as \
             https://claude.ai/oauth/ (or http on a loopback host)"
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
    /// The plural method list (SEP-3149 transition): when present it is
    /// authoritative over the singular preference above (see
    /// [`Document::accepts_public_client`]).
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

impl Document {
    /// Whether this document can be used as a public client: our token
    /// endpoint accepts only `none` (PKCE, no client authentication), so
    /// `none` must be among the document's *effective* methods — the plural
    /// `token_endpoint_auth_methods_supported` when the document publishes
    /// it (even empty, or even when the singular preference differs), else
    /// the singular `token_endpoint_auth_method`, else the default `none`.
    ///
    /// ChatGPT's document (`https://chatgpt.com/oauth/client.json`, fetched
    /// 2026-12-11) declares singular `private_key_jwt` but plural
    /// `["none", "private_key_jwt"]`: it is accepted here and registered as
    /// a `none` client (the server selects `none`, the one method both
    /// sides share; our AS metadata advertises only `["none"]`). Accepting
    /// it needs no JWT verification — the client then authenticates with
    /// `none` and PKCE like any public client (#78).
    fn accepts_public_client(&self) -> bool {
        match &self.token_endpoint_auth_methods_supported {
            Some(methods) => methods.iter().any(|m| m == "none"),
            None => self
                .token_endpoint_auth_method
                .as_deref()
                .is_none_or(|m| m == "none"),
        }
    }
}

struct Cached {
    client: Result<ClientInfo, String>,
    until_s: i64,
    /// Last use, in cache ticks (a full cache forgets the least recently used).
    used: u64,
}

#[derive(Default)]
struct Cache {
    map: HashMap<String, Cached>,
    tick: u64,
}

/// The fetcher and its cache.
pub struct Cimd {
    prefixes: Vec<Url>,
    http: reqwest::Client,
    cache: Mutex<Cache>,
    /// The fetch under way for each URL (single flight per URL).
    flights: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Fetches at once.
    fetches: tokio::sync::Semaphore,
}

impl Cimd {
    pub fn new(prefixes: Vec<Url>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT)
            .user_agent(concat!("keystone/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(Self {
            prefixes,
            http,
            cache: Mutex::default(),
            flights: Mutex::default(),
            fetches: tokio::sync::Semaphore::new(MAX_FETCHES),
        })
    }

    /// Whether metadata documents are accepted at all (advertised in the AS metadata).
    pub fn enabled(&self) -> bool {
        !self.prefixes.is_empty()
    }

    fn cached(&self, client_id: &str, now_s: i64) -> Option<Result<ClientInfo, String>> {
        let mut cache = self.lock();
        cache.tick += 1;
        let tick = cache.tick;
        let c = cache.map.get_mut(client_id).filter(|c| c.until_s > now_s)?;
        c.used = tick;
        Some(c.client.clone())
    }

    fn remember(
        &self,
        client_id: &str,
        client: Result<ClientInfo, String>,
        until_s: i64,
        now_s: i64,
    ) {
        let mut cache = self.lock();
        if cache.map.len() >= MAX_CACHED && !cache.map.contains_key(client_id) {
            cache.map.retain(|_, c| c.until_s > now_s);
            while cache.map.len() >= MAX_CACHED {
                let lru = cache
                    .map
                    .iter()
                    .min_by_key(|(_, c)| c.used)
                    .map(|(k, _)| k.clone());
                match lru {
                    Some(k) => cache.map.remove(&k),
                    None => break,
                };
            }
        }
        cache.tick += 1;
        let used = cache.tick;
        cache.map.insert(
            client_id.to_string(),
            Cached {
                client,
                until_s,
                used,
            },
        );
    }

    /// The client a metadata-document `client_id` names, fetched (or cached), and whether it was
    /// fetched just now. `Err` says why it is refused, for the error page.
    pub async fn client(&self, client_id: &str, now_s: i64) -> Result<(ClientInfo, bool), String> {
        let url = Url::parse(client_id).map_err(|_| "client_id is not a valid URL".to_string())?;
        if url.as_str() != client_id {
            return Err("a URL client_id must be written in its normal form".into());
        }
        if url.path() == "/" || url.fragment().is_some() || !url.username().is_empty() {
            return Err("a URL client_id needs a path and no fragment or user info".into());
        }
        if !plain_path(url.path()) {
            return Err(
                "a URL client_id's path may not hold encoded slashes, backslashes, dots or \
                 percent signs, semicolons, or dot segments"
                    .into(),
            );
        }
        let trusted = self
            .prefixes
            .iter()
            .any(|p| p.origin() == url.origin() && url.path().starts_with(p.path()));
        if !trusted {
            return Err(format!(
                "client metadata documents are accepted only under trusted URL prefixes; {} is \
                 not under one",
                url.origin().ascii_serialization()
            ));
        }
        if let Some(c) = self.cached(client_id, now_s) {
            return c.map(|c| (c, false));
        }
        let flight = self
            .flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(client_id.to_string())
            .or_default()
            .clone();
        let _flight = flight.lock().await;
        // Another request may have fetched it while this one waited.
        if let Some(c) = self.cached(client_id, now_s) {
            return c.map(|c| (c, false));
        }
        // This request fetches. However it ends (a dropped request included), the flight entry
        // goes, so the map holds only fetches under way.
        let _done = FlightDone {
            cimd: self,
            id: client_id,
        };
        let fetched = match self.fetches.acquire().await {
            Ok(_slot) => self.fetch(&url, client_id).await,
            Err(_) => Err("the metadata fetcher is closed".into()),
        };
        let (result, ttl) = match fetched {
            Ok((client, ttl)) => (Ok(client), ttl),
            Err(e) => (Err(e), FAILED_TTL_S),
        };
        // Waiters find the cache now; the next miss starts a new flight.
        self.remember(client_id, result.clone(), now_s + ttl, now_s);
        result.map(|c| (c, true))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn fetch(&self, url: &Url, client_id: &str) -> Result<(ClientInfo, i64), String> {
        let fail = |e: String| format!("cannot fetch the client metadata document: {e}");
        // Transport and parse errors can quote the URL or the document: log them, show a
        // fixed reason.
        let hidden = |what: &'static str| {
            move |e: &dyn std::fmt::Display| {
                tracing::debug!(error = %e, url = %url, "client metadata document: {what}");
                fail(what.to_string())
            }
        };
        let mut res = self
            .http
            .get(url.as_str())
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| hidden("the request failed")(&e))?;
        if !res.status().is_success() {
            return Err(fail(format!("HTTP {}", res.status())));
        }
        let json = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .map(|m| m.trim().to_ascii_lowercase())
            .is_some_and(|m| m == "application/json" || m.ends_with("+json"));
        if !json {
            return Err(fail("its content type is not JSON".into()));
        }
        let ttl = res
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .and_then(max_age)
            .unwrap_or(DEFAULT_TTL_S)
            .clamp(MIN_TTL_S, MAX_TTL_S);
        let mut body = Vec::new();
        while let Some(chunk) = res
            .chunk()
            .await
            .map_err(|e| hidden("reading it failed")(&e))?
        {
            if body.len() + chunk.len() > MAX_DOCUMENT {
                return Err(fail("larger than 64 KiB".into()));
            }
            body.extend_from_slice(&chunk);
        }
        let doc: Document = serde_json::from_slice(&body)
            .map_err(|e| hidden("it is not valid client metadata")(&e))?;
        if doc.client_id != client_id {
            return Err("the metadata document's client_id does not match its URL".into());
        }
        if !doc.accepts_public_client() {
            return Err(
                "only public clients (token_endpoint_auth_method(s) including none) are supported"
                    .into(),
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

/// Ends a flight: drops its entry from the map when the fetching request ends, however it ends.
struct FlightDone<'a> {
    cimd: &'a Cimd,
    id: &'a str,
}

impl Drop for FlightDone<'_> {
    fn drop(&mut self) {
        self.cimd
            .flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(self.id);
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
    fn prefixes_must_be_https_or_loopback_and_end_in_a_slash() {
        assert!(parse_prefix("https://claude.ai").is_ok());
        assert!(parse_prefix("https://claude.ai/oauth/").is_ok());
        assert!(parse_prefix("http://127.0.0.1:9000/").is_ok());
        assert!(parse_prefix("http://claude.ai/").is_err());
        assert!(parse_prefix("https://claude.ai/x").is_err());
        assert!(parse_prefix("https://claude.ai/x/?q=1").is_err());
        assert!(parse_prefix("claude.ai").is_err());
    }

    #[test]
    fn client_id_paths_must_be_plain() {
        assert!(plain_path("/oauth/client.json"));
        for bad in [
            "/oauth/..%2fother.json",
            "/oauth/%2E%2E/other.json",
            "/oauth/%5cother.json",
            "/oauth/a%2Fb",
            "/oauth/../other.json",
            "/oauth/./x",
            "/oauth\\x",
            "/oauth/..;/x.json",
            "/oauth/%252e%252e/x.json",
        ] {
            assert!(!plain_path(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_dropped_fetch_leaves_no_flight_behind() {
        // Port 9 (discard) on loopback: refused or silent; either way the fetch is cut short.
        let c = Cimd::new(vec![parse_prefix("http://127.0.0.1:9/").unwrap()]).unwrap();
        let id = "http://127.0.0.1:9/client.json";
        let _ = tokio::time::timeout(Duration::from_millis(50), c.client(id, 0)).await;
        assert!(c.flights.lock().unwrap().is_empty());
        let err = c.client(id, 0).await.unwrap_err();
        assert!(!err.contains("127.0.0.1"), "the URL is not echoed: {err}");
        assert!(c.flights.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn encoded_traversal_cannot_leave_a_prefix() {
        let c = Cimd::new(vec![parse_prefix("https://claude.ai/oauth/").unwrap()]).unwrap();
        for id in [
            "https://claude.ai/oauth/..%2fother.json",
            "https://claude.ai/oauth/%2e%2e/other.json",
            "https://claude.ai/other.json",
            "https://claude.ai/oauthx/a.json",
        ] {
            assert!(c.client(id, 0).await.is_err(), "{id}");
        }
    }

    #[test]
    fn cache_control() {
        assert_eq!(max_age("public, max-age=600"), Some(600));
        assert_eq!(max_age("no-store"), Some(0));
        assert_eq!(max_age("public"), None);
    }

    /// The effective-method rule (#78 step 1b): the plural list, when a
    /// document publishes one, is authoritative over the singular
    /// preference; `none` among the effective methods is what acceptance
    /// as a public client turns on. Documents are parsed from JSON as
    /// fetched, so unknown fields (`jwks_uri`, the signing alg) ride along
    /// exactly as a real document carries them.
    #[test]
    fn a_document_is_a_public_client_when_none_is_effective() {
        let doc = |extra: &str| -> Document {
            let body = format!(
                r#"{{"client_id":"https://chatgpt.com/oauth/client.json",
                    "redirect_uris":["https://chatgpt.com/connector_platform_oauth_redirect"]{extra}}}"#
            );
            serde_json::from_str(&body).expect("a metadata document")
        };
        // ChatGPT's live shape (fetched 2026-12-11): singular preference
        // `private_key_jwt`, plural `["none", "private_key_jwt"]`.
        let chatgpt = doc(r#","token_endpoint_auth_method":"private_key_jwt",
               "token_endpoint_auth_methods_supported":["none","private_key_jwt"],
               "token_endpoint_auth_signing_alg":"RS256",
               "jwks_uri":"https://chatgpt.com/oauth/jwks.json""#);
        assert!(chatgpt.accepts_public_client(), "ChatGPT-shaped document");
        for (extra, accepted, why) in [
            // (ii) Plural without `none`: rejected.
            (
                r#","token_endpoint_auth_method":"private_key_jwt",
                   "token_endpoint_auth_methods_supported":["private_key_jwt"]"#,
                false,
                "plural [private_key_jwt] only",
            ),
            // (iii) No plural, singular `none`: the pre-existing acceptance.
            (
                r#","token_endpoint_auth_method":"none""#,
                true,
                "singular none, no plural",
            ),
            // (iv) Plural present but empty: rejected.
            (
                r#","token_endpoint_auth_methods_supported":[]"#,
                false,
                "plural []",
            ),
            // (v) Plural is authoritative over a differing singular.
            (
                r#","token_endpoint_auth_method":"private_key_jwt",
                   "token_endpoint_auth_methods_supported":["none"]"#,
                true,
                "plural [none] + singular private_key_jwt",
            ),
            // Plural present without `none` beats even a singular `none`.
            (
                r#","token_endpoint_auth_method":"none",
                   "token_endpoint_auth_methods_supported":["private_key_jwt"]"#,
                false,
                "plural [private_key_jwt] + singular none",
            ),
            // Singular absent, plural offers `none`: accepted.
            (
                r#","token_endpoint_auth_methods_supported":["none","private_key_jwt"]"#,
                true,
                "no singular + plural with none",
            ),
            // Neither field: the default method is `none`, as before.
            ("", true, "no method fields"),
            // A shared-secret singular with no plural: rejected, as before.
            (
                r#","token_endpoint_auth_method":"client_secret_basic""#,
                false,
                "singular client_secret_basic",
            ),
        ] {
            assert_eq!(doc(extra).accepts_public_client(), accepted, "{why}");
        }
    }
}
