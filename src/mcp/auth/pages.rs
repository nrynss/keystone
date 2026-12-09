//! The few server-rendered pages of the sign-in: the sign-in choice page (GitHub or an emailed
//! code), the code page, the consent page, error pages and the sign-out page. Every value is HTML-escaped; each page carries a CSP that allows only its own
//! inline style and script (by hash) and only its own forms.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use url::Url;

use super::github::GithubUser;
use super::oauth::AuthzRequest;
use super::{Identity, Settings};

const STYLE: &str = "body{font:16px/1.5 system-ui,sans-serif;max-width:36rem;margin:3rem auto;\
padding:0 1rem;color:#1d1d1f}h1{font-size:1.4rem}code,.host{font-family:ui-monospace,monospace;\
background:#f2f2f2;padding:0 .2em}.warn{background:#fff4e5;border-left:4px solid #e8a33d;\
padding:.5rem .8rem}.err{color:#b00020}label{display:block;margin:1rem 0 .3rem}\
input{font:inherit;padding:.3rem;width:100%;box-sizing:border-box}\
.actions{margin-top:1.5rem;display:flex;gap:1rem}button{font:inherit;padding:.5rem 1.2rem}";

/// Fills the zone field with the browser's zone when the page asks for it (`data-auto`).
const SCRIPT: &str = "var t=document.getElementById('tz');if(t&&t.dataset.auto==='1'){try{\
var z=Intl.DateTimeFormat().resolvedOptions().timeZone;if(z){t.value=z}}catch(e){}}";

fn csp_hash(s: &str) -> String {
    format!("'sha256-{}'", STANDARD.encode(Sha256::digest(s.as_bytes())))
}

/// HTML-escapes text and attribute values.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn page(status: StatusCode, title: &str, body: &str, form_action: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{} - Keystone</title><style>{STYLE}</style></head><body>{body}\
         <script>{SCRIPT}</script></body></html>",
        esc(title)
    );
    let csp = format!(
        "default-src 'none'; style-src {}; script-src {}; form-action {form_action}; \
         frame-ancestors 'none'; base-uri 'none'",
        csp_hash(STYLE),
        csp_hash(SCRIPT)
    );
    let mut res = (status, html).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// An error page (shown instead of redirecting when the client or its redirect URI cannot be
/// trusted).
pub fn error(status: StatusCode, message: &str) -> Response {
    page(
        status,
        "Sign-in problem",
        &format!(
            "<h1>Keystone could not sign you in</h1><p>{}</p>",
            esc(message)
        ),
        "'none'",
    )
}

/// 429 with `Retry-After`, as a page.
pub fn too_many(wait: u64, what: &str) -> Response {
    let mut res = error(
        StatusCode::TOO_MANY_REQUESTS,
        &format!("{what}; try again in {wait} s"),
    );
    if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, v);
    }
    res
}

/// The sign-in choice page: *Continue with GitHub* (when GitHub is configured) or an address
/// to email a code to. `github_origin` is GitHub's authorize origin, which the GitHub button's
/// redirect needs in `form-action`.
pub fn choose(
    settings: &Settings,
    csrf: &str,
    github: bool,
    github_origin: Option<String>,
    problem: Option<&str>,
    email: &str,
) -> Response {
    let base = esc(&settings.base);
    let csrf = esc(csrf);
    let gh = if github {
        format!(
            "<form method=\"post\" action=\"{base}/auth/github\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
             <div class=\"actions\"><button type=\"submit\">Continue with GitHub</button></div>\
             </form><p>or</p>"
        )
    } else {
        String::new()
    };
    let problem = problem
        .map(|p| format!("<p class=\"err\">{}</p>", esc(p)))
        .unwrap_or_default();
    let body = format!(
        "<h1>Sign in to Keystone</h1>{gh}\
         <form method=\"post\" action=\"{base}/auth/email\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <label for=\"email\">Your email address</label>\
         <input id=\"email\" name=\"email\" type=\"email\" value=\"{email}\" maxlength=\"254\" \
         autocomplete=\"email\" autocapitalize=\"off\" spellcheck=\"false\" required>\
         {problem}\
         <div class=\"actions\"><button type=\"submit\">Email me a code</button></div></form>\
         <p>A GitHub account and an email address are separate students here, each with its own \
         study record.</p>",
        email = esc(email),
    );
    let action = match github_origin {
        Some(o) if github => format!("'self' {o}"),
        _ => "'self'".to_string(),
    };
    page(StatusCode::OK, "Sign in", &body, &action)
}

/// The page that takes the emailed code. It reads the same whether or not a code was really
/// sent (an address that may not sign in, or that has used up its sends, gets this page too).
pub fn code_entry(
    settings: &Settings,
    csrf: &str,
    address: &str,
    minutes: i64,
    problem: Option<&str>,
) -> Response {
    let base = esc(&settings.base);
    let csrf = esc(csrf);
    let problem = problem
        .map(|p| format!("<p class=\"err\">{}</p>", esc(p)))
        .unwrap_or_default();
    let body = format!(
        "<h1>Check your email</h1>\
         <p>If <strong>{address}</strong> may sign in here, a 6-digit code is on its way to it. \
         The code works once, for {minutes} minutes, in this browser only.</p>\
         <form method=\"post\" action=\"{base}/auth/email/verify\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <label for=\"code\">Code</label>\
         <input id=\"code\" name=\"code\" inputmode=\"numeric\" pattern=\"[0-9 ]*\" \
         maxlength=\"12\" autocomplete=\"one-time-code\" required>{problem}\
         <div class=\"actions\"><button type=\"submit\">Sign in</button></div></form>\
         <form method=\"post\" action=\"{base}/auth/email\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <input type=\"hidden\" name=\"email\" value=\"{address}\">\
         <div class=\"actions\"><button type=\"submit\">Send a new code</button></div></form>",
        address = esc(address),
    );
    page(StatusCode::OK, "Enter your code", &body, "'self'")
}

/// The origin of a redirect URI as a CSP source (`https://claude.ai`, `http://localhost:3118`),
/// or `None` when CSP cannot name it: an IPv6 address (host sources have no IPv6 syntax) or an
/// opaque origin.
pub fn csp_source(redirect_uri: &str) -> Option<String> {
    let u = Url::parse(redirect_uri).ok()?;
    if matches!(u.host(), Some(url::Host::Ipv6(_)) | None) {
        return None;
    }
    let o = u.origin().ascii_serialization();
    (o != "null").then_some(o)
}

/// The page that sends the browser on to `to` when a redirect cannot be used (see
/// [`csp_source`]): a refresh, and a link for when it is blocked.
pub fn continue_to(to: &str) -> Response {
    let mut res = page(
        StatusCode::OK,
        "Returning to the app",
        &format!(
            "<h1>Returning to the app</h1><p><a href=\"{to}\">Continue</a></p>",
            to = esc(to)
        ),
        "'none'",
    );
    if let Ok(v) = HeaderValue::from_str(&format!("0;url={to}")) {
        res.headers_mut().insert("refresh", v);
    }
    res
}

/// The refusal for a GitHub account that is not on the allowlist.
pub fn not_allowed(user: &GithubUser) -> Response {
    page(
        StatusCode::FORBIDDEN,
        "Not invited",
        &format!(
            "<h1>This Keystone server is invitation-only</h1><p>You signed in with GitHub as \
             <strong>@{login}</strong> (user id {id}), which is not on this server's list of \
             students. Nothing was created for this account. Ask whoever runs this server to \
             add you.</p>",
            login = esc(&user.login),
            id = user.id,
        ),
        "'none'",
    )
}

/// The consent page: who is asking (client name; for a dynamically registered client, marked as
/// self-declared and unverified), where the answer goes (the redirect URI's full origin, with a
/// warning for a loopback address), who is signed in, and the time zone a new study record will
/// use.
pub fn consent(
    settings: &Settings,
    req: &AuthzRequest,
    user: &Identity,
    csrf: &str,
    tz: &str,
    problem: Option<&str>,
) -> Response {
    let target = Url::parse(&req.redirect_uri).ok();
    let shown_origin = target
        .as_ref()
        .map(|u| match u.port() {
            // The full origin, port included even when it is the scheme's default.
            Some(_) => u.origin().ascii_serialization(),
            None => format!(
                "{}:{}",
                u.origin().ascii_serialization(),
                u.port_or_known_default().unwrap_or(0)
            ),
        })
        .unwrap_or_default();
    let loopback = target.as_ref().is_some_and(|u| {
        matches!(u.host(), Some(url::Host::Domain(d)) if d.eq_ignore_ascii_case("localhost"))
            || matches!(u.host(), Some(url::Host::Ipv4(a)) if a.is_loopback())
            || matches!(u.host(), Some(url::Host::Ipv6(a)) if a.is_loopback())
    });
    let warn = if loopback {
        "<p class=\"warn\">This app receives the answer on <strong>your own computer</strong>. \
         Any program on this computer could be pretending to be it: allow it only if you just \
         connected Keystone from an app here (Claude Code, for example).</p>"
    } else {
        ""
    };
    let kind = if req.client.kind == "cimd" {
        format!(
            " (identified by <span class=\"host\">{}</span>)",
            esc(&req.client.id)
        )
    } else {
        " <em>(an unverified, self-declared name: any app can register under any name, so \
         check where you are sent back to)</em>"
            .to_string()
    };
    let problem = problem
        .map(|p| format!("<p class=\"err\">{}</p>", esc(p)))
        .unwrap_or_default();
    let auto = if problem.is_empty() { "1" } else { "0" };
    let body = format!(
        "<h1>Allow {name} to use your Keystone study record?</h1>\
         <p><strong>{name}</strong>{kind} is asking to read and change your study record \
         (concepts, questions, answers and mastery) through Keystone's study tools.</p>\
         <p>If you allow it, you are sent back to <span class=\"host\">{host}</span>.</p>{warn}\
         <p>Signed in with {via} as <strong>{login}</strong> (account <code>{account}</code>).</p>\
         <form method=\"post\" action=\"{base}/oauth/consent\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <label for=\"tz\">Your time zone (used when your study record is created; an existing \
         record keeps its own)</label>\
         <input id=\"tz\" name=\"tz\" value=\"{tz}\" data-auto=\"{auto}\" maxlength=\"64\" \
         autocomplete=\"off\" spellcheck=\"false\">{problem}\
         <div class=\"actions\"><button type=\"submit\" name=\"decision\" value=\"allow\">Allow\
         </button><button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button></div>\
         </form>",
        name = esc(&req.client.name),
        host = esc(&shown_origin),
        via = match user {
            Identity::Github(_) => "GitHub",
            Identity::Email(_) => "email",
        },
        login = esc(&user.label()),
        account = esc(&user.store_id()),
        base = esc(&settings.base),
        csrf = esc(csrf),
        tz = esc(tz),
    );
    // The form posts here, then redirects to the client: both must be allowed by form-action.
    // A target CSP cannot name gets a page that sends the browser on instead (`continue_to`).
    let action = match csp_source(&req.redirect_uri) {
        Some(origin) => format!("'self' {origin}"),
        None => "'self'".to_string(),
    };
    page(StatusCode::OK, "Allow access", &body, &action)
}

/// The sign-out page (a form, so signing out is a POST with a CSRF token).
pub fn logout(settings: &Settings, login: Option<&str>, csrf: &str) -> Response {
    // A GitHub login is shown as `@login`, an email account's label (its address) as it is.
    let who = login
        .map(|l| {
            let at = if l.contains('@') { "" } else { "@" };
            format!(" as <strong>{at}{}</strong>", esc(l))
        })
        .unwrap_or_default();
    page(
        StatusCode::OK,
        "Sign out",
        &format!(
            "<h1>Sign out of Keystone</h1><p>You are signed in{who}.</p>\
             <form method=\"post\" action=\"{base}/auth/logout\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
             <div class=\"actions\"><button type=\"submit\">Sign out</button></div></form>",
            base = esc(&settings.base),
            csrf = esc(csrf)
        ),
        "'self'",
    )
}

/// After signing out.
pub fn signed_out(settings: &Settings) -> Response {
    page(
        StatusCode::OK,
        "Signed out",
        &format!(
            "<h1>Signed out</h1><p><a href=\"{}/auth/login\">Sign in again</a></p>",
            esc(&settings.base)
        ),
        "'none'",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csp_sources() {
        assert_eq!(
            csp_source("http://localhost:3118/cb").as_deref(),
            Some("http://localhost:3118")
        );
        assert_eq!(
            csp_source("https://claude.ai/api/mcp/auth_callback").as_deref(),
            Some("https://claude.ai")
        );
        assert_eq!(csp_source("http://[::1]:9/cb"), None);
    }

    #[test]
    fn escapes() {
        assert_eq!(
            esc("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
    }
}
