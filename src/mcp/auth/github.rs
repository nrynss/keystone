//! GitHub as the upstream sign-in: an OAuth web-application flow with PKCE (the `oauth2`
//! crate over `reqwest`), then `GET /user` for the account's numeric id.
//!
//! Keystone keeps nothing from GitHub but the numeric user id (the account identity, which never
//! changes) and two labels: the login (which can change) and the profile `name`, shown to the
//! person themselves as who they are (#74), sanitised by [`sanitise_name`] and never used as an
//! identifier. The GitHub access token is used for that one `GET /user` and dropped; no scope
//! is requested, so it can read only public profile data.

use std::fmt;
use std::time::Duration;

use oauth2::basic::BasicClient;
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet,
    EndpointSet, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, TokenResponse, TokenUrl,
};
use serde::Deserialize;

/// GitHub's endpoints. Tests point these at a fake provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubEndpoints {
    pub authorize: String,
    pub token: String,
    pub user: String,
}

impl Default for GithubEndpoints {
    fn default() -> Self {
        Self {
            authorize: "https://github.com/login/oauth/authorize".into(),
            token: "https://github.com/login/oauth/access_token".into(),
            user: "https://api.github.com/user".into(),
        }
    }
}

/// A secret that never prints.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The upstream GitHub OAuth app: its client id and secret (from the environment or a file,
/// never the repository) and its endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubConfig {
    pub client_id: String,
    pub client_secret: Secret,
    pub endpoints: GithubEndpoints,
}

/// Environment variables for the GitHub OAuth app.
pub const ENV_CLIENT_ID: &str = "KEYSTONE_GITHUB_CLIENT_ID";
pub const ENV_CLIENT_SECRET: &str = "KEYSTONE_GITHUB_CLIENT_SECRET";
pub const ENV_CLIENT_SECRET_FILE: &str = "KEYSTONE_GITHUB_CLIENT_SECRET_FILE";

impl GithubConfig {
    /// From `KEYSTONE_GITHUB_CLIENT_ID` and either `KEYSTONE_GITHUB_CLIENT_SECRET` or
    /// `KEYSTONE_GITHUB_CLIENT_SECRET_FILE` (`secret_file` overrides both, e.g. a Docker
    /// secret). `Ok(None)` when no client id is set; an error when it is set half-way.
    pub fn from_env(
        get: impl Fn(&str) -> Option<String>,
        secret_file: Option<&std::path::Path>,
    ) -> Result<Option<Self>, String> {
        let id = get(ENV_CLIENT_ID).filter(|v| !v.trim().is_empty());
        let file = secret_file
            .map(|p| p.to_path_buf())
            .or_else(|| get(ENV_CLIENT_SECRET_FILE).map(Into::into));
        let secret = match file {
            Some(path) => Some(
                std::fs::read_to_string(&path)
                    .map_err(|e| {
                        format!(
                            "cannot read the GitHub client secret file {}: {e}",
                            path.display()
                        )
                    })?
                    .trim()
                    .to_string(),
            ),
            None => get(ENV_CLIENT_SECRET).map(|s| s.trim().to_string()),
        }
        .filter(|s| !s.is_empty());
        match (id, secret) {
            (None, None) => Ok(None),
            (Some(id), Some(secret)) => Ok(Some(Self {
                client_id: id.trim().to_string(),
                client_secret: Secret(secret),
                endpoints: GithubEndpoints::default(),
            })),
            (Some(_), None) => Err(format!(
                "{ENV_CLIENT_ID} is set but no client secret is ({ENV_CLIENT_SECRET} or \
                 {ENV_CLIENT_SECRET_FILE})"
            )),
            (None, Some(_)) => Err(format!(
                "a GitHub client secret is set but {ENV_CLIENT_ID} is not"
            )),
        }
    }
}

/// The GitHub account that signed in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GithubUser {
    /// The stable numeric user id: the account identity.
    pub id: u64,
    /// The login: a label only (it can change, and a freed login can be taken by someone else).
    pub login: String,
    /// The profile name GitHub reports (`null` for many accounts), sanitised by
    /// [`GithubUser::sanitised`] as it arrives: a label only, never an identifier. Absent on a
    /// response that does not carry one.
    #[serde(default)]
    pub name: Option<String>,
}

/// The longest stored profile name, in characters.
const MAX_NAME_CHARS: usize = 100;

/// Makes a GitHub profile name safe to show its owner: strips control, bidi, zero-width and
/// other Unicode format characters (the same class [`super::email`] refuses in an address:
/// they change how text displays without changing what it looks like), collapses whitespace to
/// single spaces, trims, and caps the length. `None` when nothing usable remains, so the caller
/// falls back to the login. Strip, never refuse: a person cannot be turned away for the name
/// on their own GitHub profile.
pub(crate) fn sanitise_name(name: Option<&str>) -> Option<String> {
    let raw = name?;
    let mut out = String::new();
    let mut len = 0usize;
    let mut spaced = false;
    for c in raw.chars() {
        if c.is_control() || super::email::is_format(c) {
            continue;
        }
        if c.is_whitespace() {
            spaced = true;
            continue;
        }
        // The separating space is pushed only when a character still fits after it, so the
        // result never exceeds the cap and never ends in a space.
        if spaced && !out.is_empty() && len < MAX_NAME_CHARS - 1 {
            out.push(' ');
            len += 1;
        }
        spaced = false;
        out.push(c);
        len += 1;
        if len >= MAX_NAME_CHARS {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

impl GithubUser {
    /// The store id of a GitHub account: `gh-` and its numeric id (`gh-583231`). Always a valid
    /// store id (`store::validate_student_id`), never derived from the login.
    pub fn store_id(&self) -> String {
        store_id(self.id)
    }

    /// This user with its profile name sanitised for display ([`sanitise_name`]).
    pub fn sanitised(mut self) -> Self {
        self.name = sanitise_name(self.name.as_deref());
        self
    }
}

/// The store id of the GitHub account with numeric id `id`.
pub fn store_id(id: u64) -> String {
    format!("gh-{id}")
}

type Client = BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

/// The upstream client.
pub struct Github {
    client: Client,
    authorize: String,
    user_url: String,
    http: reqwest::Client,
}

/// Timeout for each request to GitHub (claude.ai gives the whole sign-in 10 s per endpoint, but
/// the GitHub leg is driven by the browser, so this only bounds a stuck upstream).
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(10);

impl Github {
    pub fn new(cfg: &GithubConfig, callback: &str) -> Result<Self, String> {
        let bad = |what: &str, e: &dyn fmt::Display| format!("bad GitHub {what} URL: {e}");
        let client = BasicClient::new(ClientId::new(cfg.client_id.clone()))
            .set_client_secret(ClientSecret::new(cfg.client_secret.expose().to_string()))
            .set_auth_uri(
                AuthUrl::new(cfg.endpoints.authorize.clone()).map_err(|e| bad("authorize", &e))?,
            )
            .set_token_uri(
                TokenUrl::new(cfg.endpoints.token.clone()).map_err(|e| bad("token", &e))?,
            )
            .set_redirect_uri(
                RedirectUrl::new(callback.to_string()).map_err(|e| bad("callback", &e))?,
            )
            // GitHub documents the secret as a form parameter.
            .set_auth_type(AuthType::RequestBody);
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(UPSTREAM_TIMEOUT)
            .user_agent(concat!("keystone/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(Self {
            client,
            authorize: cfg.endpoints.authorize.clone(),
            user_url: cfg.endpoints.user.clone(),
            http,
        })
    }

    /// GitHub's authorize endpoint (its origin goes in the choice page's `form-action`).
    pub fn authorize_endpoint(&self) -> &str {
        &self.authorize
    }

    /// The URL to send the browser to, with `state` and a fresh PKCE challenge; returns the URL
    /// and the verifier to keep for [`Github::finish`].
    pub fn authorize_url(&self, state: &str) -> (String, String) {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let state = state.to_string();
        let (url, _) = self
            .client
            .authorize_url(move || CsrfToken::new(state))
            .set_pkce_challenge(challenge)
            .url();
        (url.to_string(), verifier.secret().clone())
    }

    /// Exchanges GitHub's code (with the PKCE verifier) and reads the signed-in user.
    pub async fn finish(&self, code: &str, verifier: &str) -> Result<GithubUser, String> {
        let http = self.http.clone();
        let send = move |req: oauth2::HttpRequest| {
            let http = http.clone();
            async move { send(&http, req).await }
        };
        let token = self
            .client
            .exchange_code(AuthorizationCode::new(code.to_string()))
            .set_pkce_verifier(PkceCodeVerifier::new(verifier.to_string()))
            .request_async(&send)
            .await
            .map_err(|e| format!("GitHub refused the code: {}", describe(&e)))?;
        let res = self
            .http
            .get(&self.user_url)
            .bearer_auth(token.access_token().secret())
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|e| format!("GitHub user request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("GitHub user request returned {}", res.status()));
        }
        // serde's error names a position, never the body's content.
        let user: GithubUser = res
            .json()
            .await
            .map_err(|e| format!("unexpected GitHub user response: {}", e.without_url()))?;
        if user.id == 0 || user.login.is_empty() || user.login.len() > 100 {
            return Err("unexpected GitHub user response".into());
        }
        Ok(user.sanitised())
    }
}

/// What went wrong with GitHub's token endpoint, without anything GitHub sent back: an error
/// code is one of GitHub's documented values, and a body or description never reaches the log.
fn describe(
    e: &oauth2::RequestTokenError<UpstreamError, oauth2::basic::BasicErrorResponse>,
) -> String {
    match e {
        oauth2::RequestTokenError::ServerResponse(r) => {
            let code: String = r
                .error()
                .to_string()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(40)
                .collect();
            format!("error code {code}")
        }
        oauth2::RequestTokenError::Request(_) => "the request failed".into(),
        oauth2::RequestTokenError::Parse(_, _) => "an unreadable response".into(),
        oauth2::RequestTokenError::Other(_) => "an unexpected response".into(),
    }
}

/// `oauth2`'s HTTP request sent with `reqwest`.
async fn send(
    http: &reqwest::Client,
    req: oauth2::HttpRequest,
) -> Result<oauth2::HttpResponse, UpstreamError> {
    let (parts, body) = req.into_parts();
    let res = http
        .request(parts.method, parts.uri.to_string())
        .headers(parts.headers)
        .body(body)
        .send()
        .await
        .map_err(|e| UpstreamError(e.to_string()))?;
    let status = res.status();
    let headers = res.headers().clone();
    let body = res
        .bytes()
        .await
        .map_err(|e| UpstreamError(e.to_string()))?;
    let mut out = oauth2::HttpResponse::new(body.to_vec());
    *out.status_mut() = status;
    *out.headers_mut() = headers;
    Ok(out)
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UpstreamError(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_ids_come_from_the_numeric_id() {
        let u = GithubUser {
            id: 583231,
            login: "Octocat".into(),
            name: None,
        };
        assert_eq!(u.store_id(), "gh-583231");
        assert!(crate::store::validate_student_id(&u.store_id()).is_ok());
        assert!(crate::store::validate_student_id(&store_id(u64::MAX)).is_ok());
    }

    #[test]
    fn profile_names_are_sanitised_for_display() {
        assert_eq!(sanitise_name(Some("Octo Cat")), Some("Octo Cat".into()));
        assert_eq!(sanitise_name(Some("  Ann   Lee\n")), Some("Ann Lee".into()));
        // Controls, bidi overrides and zero-width characters are stripped, not refused.
        assert_eq!(
            sanitise_name(Some("A\u{202e}nn\u{200b}a\u{0007}")),
            Some("Anna".into())
        );
        assert_eq!(sanitise_name(Some("\u{200e}\u{0001}")), None);
        assert_eq!(sanitise_name(Some("   ")), None);
        assert_eq!(sanitise_name(None), None);
        let long = "é".repeat(150);
        assert_eq!(sanitise_name(Some(&long)).unwrap().chars().count(), 100);
        // At the boundary the separating space must not push past the cap or trail the
        // result: a 99-character word, a space and a long word fit exactly 100 characters,
        // the last being the second word's first letter.
        let boundary = format!("{} {}", "a".repeat(99), "b".repeat(50));
        let capped = sanitise_name(Some(&boundary)).unwrap();
        assert_eq!(capped.chars().count(), 100);
        assert!(!capped.ends_with(' '), "{capped:?}");
        assert!(capped.ends_with('b'), "{capped:?}");
        let u = GithubUser {
            id: 1,
            login: "ann".into(),
            name: Some("A\u{2066}nn".into()),
        }
        .sanitised();
        assert_eq!(u.name, Some("Ann".into()));
    }

    #[test]
    fn config_from_env_needs_both_halves() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(GithubConfig::from_env(env(&[]), None), Ok(None));
        assert!(GithubConfig::from_env(env(&[(ENV_CLIENT_ID, "id")]), None).is_err());
        assert!(GithubConfig::from_env(env(&[(ENV_CLIENT_SECRET, "s")]), None).is_err());
        let c = GithubConfig::from_env(
            env(&[(ENV_CLIENT_ID, "id"), (ENV_CLIENT_SECRET, "s")]),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.client_secret.expose(), "s");
        assert!(!format!("{c:?}").contains("\"s\""));
    }
}
