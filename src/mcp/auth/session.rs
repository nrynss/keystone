//! The dashboard's browser sign-in: the same sign-in flow as MCP (GitHub or an emailed code),
//! ending in a session cookie (`__Host-keystone-session`: `HttpOnly`, `Secure`, `SameSite=Lax`,
//! host-only, path `/`).
//!
//! * `GET /auth/login?next=/path`: signs in, then redirects to `next` (a path on
//!   this server only).
//! * `GET /auth/me`: `{"student", "name", "login", "csrf"}` for the signed-in browser, else
//!   401, plus `"operator": true` only when the viewer is the configured operator (#74) —
//!   the field is absent for everyone else, so their answer is exactly the pre-feature
//!   shape. `name` is the person's name to show them (#74): the sanitised GitHub profile name,
//!   falling back to the login when none is stored, and the address itself for an email
//!   account (whose login is its address).
//! * `GET /auth/config`: `{"github", "email"}` — which sign-in methods this server actually
//!   has configured, so the public pages never claim a method that is off (#74).
//! * `GET /auth/logout`: a page with a sign-out form; `POST /auth/logout` (form field `csrf`,
//!   and this server's `Origin` when the browser sends one) ends the session.
//!
//! The dashboard is read-only, so signing out is the only write a session can make. Its CSRF
//! token is derived from the session cookie (base64url of SHA-256 over a fixed label and the
//! cookie value): nothing extra is stored, and a page on another site can read neither.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::{RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Form};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{Auth, ClientKey, FlowKind, SESSION_COOKIE, cookie, ct_eq, hash, pages, set_cookie};
use crate::dashboard::{SignIn, Viewer};

/// The CSRF token of a session.
pub fn csrf_token(session: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"keystone-dashboard-csrf\0");
    h.update(session.as_bytes());
    URL_SAFE_NO_PAD.encode(h.finalize())
}

/// A safe place to go after signing in: a path on this server (`/...`, not `//...`, no
/// backslash or control character), else `/`.
fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && n.len() <= 2000
                && !n.contains('\\')
                && !n.chars().any(char::is_control) =>
        {
            n.to_string()
        }
        _ => "/".to_string(),
    }
}

/// `GET /auth/login[?next=/path]`.
pub async fn login(
    State(auth): State<Arc<Auth>>,
    Extension(client): Extension<ClientKey>,
    RawQuery(q): RawQuery,
) -> Response {
    let next = url::form_urlencoded::parse(q.as_deref().unwrap_or("").as_bytes())
        .find(|(k, _)| k == "next")
        .map(|(_, v)| v.into_owned());
    super::email::begin(
        &auth,
        client,
        FlowKind::Dashboard {
            next: safe_next(next.as_deref()),
        },
    )
}

/// Starts a session for `account` (after the GitHub callback) and redirects to `next`.
pub(super) async fn start_session(
    auth: &Auth,
    account: &str,
    next: &str,
    admission: Option<std::fs::File>,
) -> Response {
    let now = auth.now();
    let ttl = auth.settings.lifetimes.session;
    let store = auth.store.clone();
    let account = account.to_string();
    let max = auth.limits.sessions_per_account;
    let value = match tokio::task::spawn_blocking(move || {
        let _admission = admission;
        store.create_session(&account, now + ttl, now, max)
    })
    .await
    {
        Ok(Ok((v, ended))) => {
            // The account's oldest sessions, past its cap: their open streams end too.
            for h in ended {
                let _ = auth.logouts.send(h);
            }
            v
        }
        Ok(Err(e)) => {
            tracing::error!(error = %e, "session creation failed");
            return pages::error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
        Err(e) => {
            tracing::error!(error = %e, "session task failed");
            return pages::error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    let mut res = (
        StatusCode::FOUND,
        [(header::LOCATION, format!("{}{next}", auth.settings.base))],
    )
        .into_response();
    let h = res.headers_mut();
    h.append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, &value, ttl));
    h.append(header::SET_COOKIE, set_cookie(super::FLOW_COOKIE, "", 0));
    res
}

/// The name to show a signed-in person: their stored profile name (sanitised again here, so a
/// name stored by any path is shown stripped), else their login — which for an email account
/// is the address itself. `None` only for an account with neither, which a completed sign-in
/// never produces; the internal student id is never used as a name.
fn display_name(login: &Option<String>, stored_name: &Option<String>) -> Option<String> {
    super::github::sanitise_name(stored_name.as_deref()).or_else(|| login.clone())
}

impl Auth {
    /// Whether this account is the configured operator (`/operator`, #74).
    pub fn is_operator(&self, account: &str) -> bool {
        self.settings.operator.as_deref() == Some(account)
    }

    /// The account, login and display name of the browser's session, if it has a live one.
    pub async fn viewer_of(
        &self,
        headers: &HeaderMap,
    ) -> Option<(String, Option<String>, Option<String>, String)> {
        let value = cookie(headers, SESSION_COOKIE)?;
        if value.is_empty() || value.len() > 128 {
            return None;
        }
        let store = self.store.clone();
        let now = self.now();
        let v = value.clone();
        let found = tokio::task::spawn_blocking(move || store.session(&v, now))
            .await
            .ok()?
            .map_err(|e| tracing::error!(error = %e, "session lookup failed"))
            .ok()??;
        let (account, login, stored_name) = found;
        if !self.account_allowed(&account, login.as_deref()) {
            return None;
        }
        let name = display_name(&login, &stored_name);
        Some((account, login, name, value))
    }
}

/// `GET /auth/me`. The `operator` field is present (and `true`) only for the configured
/// operator (#74), so the `/operator` page can tell them apart client-side while a
/// non-operator's answer reveals nothing.
pub async fn me(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Response {
    match auth.viewer_of(&headers).await {
        Some((student, login, name, value)) => {
            let mut body = json!({
                "student": student,
                "name": name,
                "login": login,
                "csrf": csrf_token(&value),
            });
            if auth.is_operator(&student) {
                body["operator"] = json!(true);
            }
            axum::Json(body).into_response()
        }
        None => unauthenticated(),
    }
}

/// `GET /auth/config`: which sign-in methods are configured on this server, from the same
/// settings the sign-in choice (`begin`) uses. No account data; the auth router's `Host`
/// check and `no-store` apply, as for `/auth/me`.
pub async fn config(State(auth): State<Arc<Auth>>) -> Response {
    axum::Json(json!({
        "github": auth.github.is_some(),
        "email": auth.resend.is_some(),
    }))
    .into_response()
}

fn unauthenticated() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({ "code": "unauthenticated", "error": "sign in at /auth/login" })),
    )
        .into_response()
}

/// `GET /auth/logout`: the sign-out form.
pub async fn logout_page(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Response {
    match auth.viewer_of(&headers).await {
        Some((_, login, _, value)) => {
            pages::logout(&auth.settings, login.as_deref(), &csrf_token(&value))
        }
        None => pages::signed_out(&auth.settings),
    }
}

#[derive(Deserialize)]
pub struct LogoutForm {
    csrf: String,
}

/// `POST /auth/logout`.
pub async fn logout(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    form: Result<Form<LogoutForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    if !auth.settings.origin_allowed(&headers) {
        return pages::error(StatusCode::FORBIDDEN, "cross-site form submission refused");
    }
    let Some(value) = cookie(&headers, SESSION_COOKIE).filter(|v| !v.is_empty()) else {
        return pages::signed_out(&auth.settings);
    };
    let Ok(Form(form)) = form else {
        return pages::error(StatusCode::BAD_REQUEST, "malformed sign-out form");
    };
    if !ct_eq(&form.csrf, &csrf_token(&value)) {
        return pages::error(
            StatusCode::FORBIDDEN,
            "the sign-out form is stale; reload it",
        );
    }
    let store = auth.store.clone();
    let v = value.clone();
    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || store.delete_session(&v)).await {
        tracing::error!(error = %e, "session delete failed");
    }
    // Open event streams of this session end now.
    let _ = auth.logouts.send(hash(&value));
    let mut res = pages::signed_out(&auth.settings);
    res.headers_mut()
        .append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, "", 0));
    res
}

/// Confirmation page for deletion of the currently signed-in account.
pub async fn delete_page(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Response {
    match auth.viewer_of(&headers).await {
        Some((_, _, Some(name), value)) => {
            pages::delete_account(&auth.settings, &name, &csrf_token(&value))
        }
        _ => unauthenticated(),
    }
}

#[derive(Deserialize)]
pub struct DeleteForm {
    csrf: String,
    confirmation: String,
}

/// Mark first, revoke credentials, then remove the closed store. A marker remains until startup
/// recovery so a request authenticated before deletion cannot recreate the store.
pub async fn delete_account(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    form: Result<Form<DeleteForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    if !auth.settings.origin_allowed(&headers) {
        return pages::error(StatusCode::FORBIDDEN, "cross-site form submission refused");
    }
    let Some((account, _, Some(name), value)) = auth.viewer_of(&headers).await else {
        return unauthenticated();
    };
    let Ok(Form(form)) = form else {
        return pages::error(StatusCode::BAD_REQUEST, "malformed deletion form");
    };
    if !ct_eq(&form.csrf, &csrf_token(&value)) {
        return pages::error(
            StatusCode::FORBIDDEN,
            "the deletion form is stale; reload it",
        );
    }
    if form.confirmation != name {
        return pages::error(StatusCode::BAD_REQUEST, "the name or email did not match");
    }
    let Some(manager) = auth.deletion_manager.get().cloned() else {
        return pages::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "account deletion is unavailable",
        );
    };
    let store = auth.store.clone();
    let publication_manager = manager.clone();
    let manager_for_status = manager.clone();
    let account_for_status = account.clone();
    let auth_for_flows = auth.clone();
    let session_value = value.clone();
    let result = tokio::task::spawn_blocking(move || -> crate::Result<Vec<String>> {
        let _publication = publication_manager.snapshot_publication_delete_lease()?;
        let lease = manager.acquire_deletion_lease(&account)?;
        let session_now = auth_for_flows.now();
        if !store
            .session(&session_value, session_now)?
            .is_some_and(|(owner, _, _)| owner == account)
        {
            return Err(crate::Error::AccountDeleting);
        }
        manager.mark_deletion(&lease)?;
        // Upstream callbacks may not have revealed their account yet, so these in-flight
        // proofs cannot be safely selected by account. Existing authenticated sessions are
        // untouched; browsers with a pending sign-in simply start that sign-in again.
        auth_for_flows.flows.clear();
        let hashes = store.delete_account(&account)?;
        store.checkpoint()?;
        let invalidated_generation = auth_for_flows.invalidate_account_sessions(&account);
        manager.remove_deleted_store_with_lease(&lease)?;
        manager.clear_deletion_with_lease(lease)?;
        let _ = auth_for_flows
            .account_deletions
            .send((account.clone(), invalidated_generation));
        Ok(hashes)
    })
    .await;
    match result {
        Ok(Ok(hashes)) => {
            for h in hashes {
                let _ = auth.logouts.send(h);
            }
            let mut response = pages::account_deleted(&auth.settings);
            response
                .headers_mut()
                .append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, "", 0));
            response
        }
        Ok(Err(e)) => {
            tracing::error!(error = %e, "account deletion pending recovery");
            if matches!(e, crate::Error::AccountDeleting) {
                return unauthenticated();
            }
            if matches!(e, crate::Error::StoreInUse)
                && manager_for_status
                    .deletion_pending(&account_for_status)
                    .is_ok_and(|pending| !pending)
            {
                return pages::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Deletion is busy. Please retry shortly.",
                );
            }
            pages::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Deletion is pending. Please contact the operator if it does not complete.",
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "account deletion task failed");
            pages::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Deletion is pending. Please contact the operator if it does not complete.",
            )
        }
    }
}

impl SignIn for Auth {
    fn host_allowed(&self, req: &Request) -> bool {
        self.settings.host_allowed(req)
    }

    fn viewer<'a>(
        &'a self,
        headers: &'a HeaderMap,
    ) -> Pin<Box<dyn Future<Output = Option<Viewer>> + Send + 'a>> {
        Box::pin(async move {
            self.viewer_of(headers)
                .await
                .map(|(student, login, name, value)| Viewer {
                    student,
                    login,
                    name,
                    session: Some(hash(&value)),
                })
        })
    }

    fn session_ended(self: Arc<Self>, viewer: Viewer) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let Some(h) = viewer.session else {
                return std::future::pending().await;
            };
            let mut logouts = self.logouts.subscribe();
            loop {
                tokio::select! {
                    m = logouts.recv() => match m {
                        Ok(gone) if gone == h => return,
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    },
                    _ = tokio::time::sleep(self.session_recheck) => {}
                    _ = self.stop.cancelled() => return,
                }
                let store = self.store.clone();
                let now = self.now();
                let hh = h.clone();
                let live =
                    tokio::task::spawn_blocking(move || store.session_live_by_hash(&hh, now))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(false);
                if !live || !self.account_allowed(&viewer.student, viewer.login.as_deref()) {
                    return;
                }
            }
        })
    }

    fn is_operator(&self, account: &str) -> bool {
        Auth::is_operator(self, account)
    }

    fn check_request(&self, account: &str) -> Result<(), u64> {
        self.check_account_request(account)
    }

    fn account_admission<'a>(
        &'a self,
        account: &'a str,
        headers: &'a HeaderMap,
    ) -> Pin<Box<dyn Future<Output = Option<std::fs::File>> + Send + 'a>> {
        Box::pin(async move {
            let value = cookie(headers, SESSION_COOKIE)?;
            if value.is_empty() || value.len() > 128 {
                return None;
            }
            let manager = self.deletion_manager.get()?.clone();
            let store = self.store.clone();
            let account = account.to_string();
            let expected_account = account.clone();
            let admitted_account = account.clone();
            let now = self.now();
            let found = tokio::task::spawn_blocking(move || {
                let lease = manager.account_admission_lease(&admitted_account).ok()?;
                if manager.deletion_pending(&admitted_account).ok()? {
                    return None;
                }
                let (owner, login, _) = store.session(&value, now).ok()??;
                (owner == expected_account).then_some((lease, login))
            })
            .await
            .ok()??;
            let (lease, login) = found;
            if self.account_allowed(&account, login.as_deref()) {
                Some(lease)
            } else {
                None
            }
        })
    }

    fn streams_per_account(&self) -> usize {
        self.limits.streams_per_account
    }

    fn login_url(&self, next: &str) -> String {
        let next: String =
            url::form_urlencoded::byte_serialize(safe_next(Some(next)).as_bytes()).collect();
        format!("{}/auth/login?next={next}", self.settings.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_stays_on_this_server() {
        assert_eq!(
            safe_next(Some("/students/gh-1?concept=a")),
            "/students/gh-1?concept=a"
        );
        for bad in [
            "//evil.example",
            "https://evil.example",
            "/\\evil",
            "evil",
            "/a\nb",
        ] {
            assert_eq!(safe_next(Some(bad)), "/", "{bad}");
        }
        assert_eq!(safe_next(None), "/");
    }

    #[test]
    fn display_names_prefer_the_profile_name() {
        let named = Some("Ann Lee".into());
        let login = Some("ann".into());
        assert_eq!(display_name(&login, &named), Some("Ann Lee".into()));
        // No stored name (including an account from before names were stored): the login.
        assert_eq!(display_name(&login, &None), Some("ann".into()));
        assert_eq!(
            display_name(&Some("ann@x.edu".into()), &None),
            Some("ann@x.edu".into())
        );
        // A stored name that sanitises to nothing also falls back, never to an internal id.
        assert_eq!(
            display_name(&login, &Some("\u{200b}".into())),
            Some("ann".into())
        );
        assert_eq!(display_name(&None, &None), None);
    }

    #[test]
    fn csrf_is_bound_to_the_session() {
        assert_ne!(csrf_token("a"), csrf_token("b"));
        assert_eq!(csrf_token("a"), csrf_token("a"));
    }
}
