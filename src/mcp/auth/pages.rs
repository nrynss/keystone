//! The few server-rendered pages of the sign-in: the sign-in choice page (GitHub or an emailed
//! code), the code page, the consent page, error pages and the sign-out page. Every value is HTML-escaped; each page carries a CSP that allows only its own
//! inline style and script (by hash) and only its own forms.
//!
//! The pages wear the dashboard's dress (`docs/design/landing-page.md`): the token values from
//! `web/src/app.css`, copied here because a server-rendered page may load nothing from elsewhere,
//! light and dark by the browser's `prefers-color-scheme` unless the student chose one on the
//! dashboard (the same stored choice, and the same theme switch, restored before first paint), and
//! the brand mark from `web/src/routes/+layout.svelte`, inline. Only token pairs the dashboard's
//! contrast gate measures (`web/src/lib/theme.test.ts`) are drawn: text on ground, surface and
//! sunken; dim on surface and raised; accent on surface; `on-accent` on accent; warn on
//! warn-soft; stop on surface.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use url::Url;

use super::github::GithubUser;
use super::oauth::AuthzRequest;
use super::{Identity, Settings};

const STYLE: &str = ":root{color-scheme:light;--ground:#f3efe7;--surface:#fffdf8;--raised:#faf6ee;\
--sunken:#e9e3d6;--line:#cfc6b2;--text:#1f1b16;--dim:#5a5247;--accent:#8c3f12;\
--on-accent:#ffffff;--warn:#7a5000;--warn-soft:#f2e5c6;--stop:#a73530;\
--radius-control:6px;--radius-panel:10px;\
--font-ui:system-ui,-apple-system,\"Segoe UI\",Roboto,sans-serif;\
--font-numeric:ui-monospace,\"SFMono-Regular\",Menlo,Consolas,monospace}\
@media (prefers-color-scheme:dark){:root{color-scheme:dark;--ground:#151310;--surface:#1d1a16;\
--raised:#25211c;--sunken:#100e0c;--line:#3d362c;--text:#efe9dd;--dim:#b3a994;\
--accent:#e39a62;--on-accent:#1a120b;--warn:#dcae52;--warn-soft:#3b2f17;--stop:#e8827a}}\
:root[data-theme=light]{color-scheme:light;--ground:#f3efe7;--surface:#fffdf8;--raised:#faf6ee;\
--sunken:#e9e3d6;--line:#cfc6b2;--text:#1f1b16;--dim:#5a5247;--accent:#8c3f12;\
--on-accent:#ffffff;--warn:#7a5000;--warn-soft:#f2e5c6;--stop:#a73530}\
:root[data-theme=dark]{color-scheme:dark;--ground:#151310;--surface:#1d1a16;\
--raised:#25211c;--sunken:#100e0c;--line:#3d362c;--text:#efe9dd;--dim:#b3a994;\
--accent:#e39a62;--on-accent:#1a120b;--warn:#dcae52;--warn-soft:#3b2f17;--stop:#e8827a}\
.theme{display:grid;place-items:center;width:2rem;height:2rem;padding:0;margin-left:.5rem;border:1px solid var(--line);\
border-radius:var(--radius-control);background:var(--surface);color:var(--text);cursor:pointer;flex:none}\
*{box-sizing:border-box}body{margin:0;background:var(--ground);color:var(--text);\
font-family:var(--font-ui);font-size:16px;line-height:1.5;padding:1rem .75rem}\
.panel{max-width:36rem;margin:1.5rem auto;background:var(--surface);border:1px solid var(--line);\
border-radius:var(--radius-panel);padding:1.5rem}\
.brand{display:flex;align-items:center;gap:.5rem;font-weight:650;color:var(--text);text-decoration:none}\
.brand svg{color:var(--accent);flex:none}\
.top{position:relative;display:flex;align-items:center;gap:1rem;max-width:80rem;margin:0 auto;padding:.65rem 1rem;border-bottom:1px solid var(--line)}\
.top-menu-toggle{display:none;margin-left:auto;cursor:pointer;font-weight:600;padding:.35rem .6rem}\
.top nav{display:flex;gap:.8rem;align-items:center;margin-left:auto;flex-wrap:wrap}\
.top nav a{color:var(--text);font-weight:550}\
.top nav a[aria-current]{color:var(--accent);text-underline-offset:.25em}\
.top .signin{padding:.4rem .8rem;border-radius:var(--radius-control);background:var(--accent);color:var(--on-accent);text-decoration:none}\
@media (max-width:767px){body.has-nav-toggle .top-menu-toggle{display:block}body.has-nav-toggle .top nav{display:none}body.has-nav-toggle .top.nav-open nav{display:grid;position:absolute;right:.75rem;top:3.5rem;z-index:10;padding:.75rem 1rem;background:var(--surface);border:1px solid var(--line);border-radius:var(--radius-panel);min-width:12rem}}\
h1{font-size:1.5rem;line-height:1.25;font-weight:650;margin:0 0 .75rem}\
h2{font-size:1.05rem;line-height:1.3;font-weight:600;margin:1.25rem 0 .35rem}\
p{margin:.6rem 0}a{color:var(--accent)}\
.hint{color:var(--dim)}code,.host{font-family:var(--font-numeric);background:var(--sunken);\
color:var(--text);padding:.1em .35em;border-radius:4px;overflow-wrap:anywhere}\
.warn{background:var(--warn-soft);color:var(--warn);border:1px solid var(--line);\
border-left:4px solid var(--warn);border-radius:var(--radius-control);padding:.7rem .9rem}\
.err{color:var(--stop);font-weight:600;margin:.4rem 0 0}\
label{display:block;font-weight:600;margin:1rem 0 .3rem}\
input{font:inherit;color:var(--text);background:var(--sunken);border:1px solid var(--line);\
border-radius:var(--radius-control);padding:.5rem .6rem;width:100%}\
.actions{margin-top:1.25rem;display:flex;flex-wrap:wrap;gap:.75rem}\
button{font:inherit;font-weight:600;padding:.55rem 1.2rem;border-radius:var(--radius-control);\
border:1px solid var(--line);background:var(--raised);color:var(--dim);cursor:pointer}\
button.primary{background:var(--accent);color:var(--on-accent);border-color:var(--accent)}\
a.button{display:inline-block;font-weight:600;text-decoration:none;padding:.55rem 1.2rem;\
border-radius:var(--radius-control);border:1px solid var(--accent);background:var(--accent);\
color:var(--on-accent)}\
.options{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,15rem),1fr));gap:1rem}\
.option{border:1px solid var(--line);border-radius:var(--radius-panel);padding:1rem}\
.option h2{margin-top:0}.option .actions{margin-top:1rem}\
:focus-visible{outline:2px solid var(--accent);outline-offset:2px}\
@media (max-width:480px){.panel{padding:1rem;margin:.5rem auto}}";

/// The brand mark and name, as in the dashboard header (`web/src/routes/+layout.svelte`): the
/// arch path inline, decorative, so it adds no heading and loads nothing.
const BRAND: &str = "<a class=\"brand\" href=\"/\"><svg viewBox=\"0 0 24 24\" width=\"22\" height=\"22\" \
aria-hidden=\"true\" focusable=\"false\">\
<path d=\"M3 21V12a9 9 0 0 1 18 0v9h-5v-8.5a4 4 0 0 0-8 0V21z\" fill=\"currentColor\"/></svg>\
<span>Keystone</span></a>";

/// Fills the zone field with the browser's zone when the page asks for it (`data-auto`).
const SCRIPT: &str = "var t=document.getElementById('tz');if(t&&t.dataset.auto==='1'){try{\
var z=Intl.DateTimeFormat().resolvedOptions().timeZone;if(z){t.value=z}}catch(e){}}\
var h=document.querySelector('.top'),b=document.querySelector('.top-menu-toggle'),n=h&&h.querySelector('nav');if(h&&b&&n){document.body.classList.add('has-nav-toggle');\
function close(){h.classList.remove('nav-open');b.setAttribute('aria-expanded','false')}\
b.addEventListener('click',function(){var o=b.getAttribute('aria-expanded')==='true';if(o)close();else{h.classList.add('nav-open');b.setAttribute('aria-expanded','true')}});\
h.addEventListener('keydown',function(e){if(e.key==='Escape'&&b.getAttribute('aria-expanded')==='true'){close();b.focus()}});\
n.querySelectorAll('a').forEach(function(a){a.addEventListener('click',close)})}\
var tb=document.querySelector('.theme');if(tb){var K='chaaya-theme',d=document.documentElement;\
function mode(){var m=null;try{m=localStorage.getItem(K)}catch(e){}return m==='light'||m==='dark'?m:'system'}\
function show(){var m=mode();tb.setAttribute('aria-label','Theme: '+m+'. Change theme');tb.title='Theme: '+m+'. Click to cycle system, light and dark.'}\
show();tb.addEventListener('click',function(){var sys=matchMedia('(prefers-color-scheme: dark)').matches?'dark':'light',opp=sys==='dark'?'light':'dark',m=mode(),\
nx=m==='system'?opp:m===opp?sys:'system';try{if(nx==='system')localStorage.setItem(K,'system');else localStorage.setItem(K,nx)}catch(e){}\
if(nx==='system')delete d.dataset.theme;else d.dataset.theme=nx;show()})}";

/// Restores the theme chosen on the dashboard (`@nrynss/chaaya`'s `themeScript`, same storage
/// key) before first paint, so a student who picked dark there does not land on a light page.
const THEME_HEAD: &str = "(function(){var m=null;try{m=localStorage.getItem(\"chaaya-theme\")}catch(e){}\
if(m===\"light\"||m===\"dark\"){document.documentElement.dataset.theme=m}})()";

fn csp_hash(s: &str) -> String {
    format!("'sha256-{}'", STANDARD.encode(Sha256::digest(s.as_bytes())))
}

/// Wraps already-escaped text in Cloudflare's email-obfuscation opt-out comments, so
/// Scrape Shield leaves an address it would otherwise rewrite to `[email protected]`
/// (these pages' CSP blocks the script that would decode it back, leaving the
/// confirmation on the delete page unusable and addresses unreadable). The comments
/// never render. Takes escaped text: callers `esc()` first, as everywhere here.
fn email_off(escaped: &str) -> String {
    format!("<!--email_off-->{escaped}<!--/email_off-->")
}

/// The attribute form of [`email_off`] for an already-escaped address echoed in a
/// `value="…"`: opt-out comments inside an attribute value would become part of the
/// value, so the `@` is entity-encoded instead. The HTML parser decodes `&#64;` back
/// to `@` (the displayed and submitted value is the address), while the raw markup
/// holds no `local@domain` pattern for the obfuscator to match.
fn email_off_attr(escaped: &str) -> String {
    escaped.replace('@', "&#64;")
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
         <title>{} - Keystone</title><script>{THEME_HEAD}</script><style>{STYLE}</style></head><body>\
         <header class=\"top\">{BRAND}<button class=\"top-menu-toggle\" type=\"button\" aria-expanded=\"false\" aria-controls=\"auth-nav\">Menu</button><nav id=\"auth-nav\" aria-label=\"Main\">\
         <a href=\"/#how-it-works\">How it works</a><a href=\"/#connect\">Connect</a>\
         <a href=\"/relate\">Built on Relate</a><a href=\"/help\">Help</a><a href=\"/privacy\">Privacy</a>\
         <a href=\"https://github.com/nrynss/keystone\">GitHub</a>{sign_in}</nav><button class=\"theme\" type=\"button\" aria-label=\"Change theme\">\
<svg viewBox=\"0 0 24 24\" width=\"18\" height=\"18\" aria-hidden=\"true\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\">\
<circle cx=\"12\" cy=\"12\" r=\"8.5\"/><path d=\"M12 3.5a8.5 8.5 0 0 1 0 17z\" fill=\"currentColor\"/></svg></button></header>\
         <main class=\"panel\">{body}</main>\
         <script>{SCRIPT}</script></body></html>",
        esc(title),
        sign_in = if title == "Sign in" {
            "<span class=\"signin\" aria-current=\"page\">Sign in</span>"
        } else {
            "<a class=\"signin\" href=\"/auth/login\">Sign in</a>"
        }
    );
    let csp = format!(
        "default-src 'none'; style-src {}; script-src {}; form-action {form_action}; \
         frame-ancestors 'none'; base-uri 'none'",
        csp_hash(STYLE),
        format!("{} {}", csp_hash(THEME_HEAD), csp_hash(SCRIPT))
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
    // `same-origin`, as the auth layer's headers give every HTML page: a form a page posts back
    // here then carries the page's real `Origin` instead of `null` (see `dashboard::referrer_policy`).
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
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
            email_off(&esc(message))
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
/// to email a code to, as two peer options. `github_origin` is GitHub's authorize origin, which
/// the GitHub button's redirect needs in `form-action`.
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
            "<section class=\"option\"><h2>GitHub</h2>\
             <p class=\"hint\">Use your GitHub account.</p>\
             <form method=\"post\" action=\"{base}/auth/github\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
             <div class=\"actions\"><button class=\"primary\" type=\"submit\">Continue with \
             GitHub</button></div></form></section>"
        )
    } else {
        String::new()
    };
    let described = if problem.is_some() {
        " aria-describedby=\"email-error\""
    } else {
        ""
    };
    let problem = problem
        .map(|p| {
            format!(
                "<p class=\"err\" id=\"email-error\" role=\"alert\">{}</p>",
                email_off(&esc(p))
            )
        })
        .unwrap_or_default();
    let body = format!(
        "<h1>Sign in to Keystone</h1><div class=\"options\">{gh}<section class=\"option\">\
         <h2>Email</h2>\
         <form method=\"post\" action=\"{base}/auth/email\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <label for=\"email\">Your email address</label>\
         <input id=\"email\" name=\"email\" type=\"email\" value=\"{email}\" maxlength=\"254\" \
         autocomplete=\"email\" autocapitalize=\"off\" spellcheck=\"false\" required{described}>\
         {problem}\
         <div class=\"actions\"><button class=\"primary\" type=\"submit\">Email me a \
         code</button></div></form></section></div>\
         <p class=\"hint\">A GitHub account and an email address are separate students here, \
         each with its own study record.</p>",
        email = email_off_attr(&esc(email)),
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
    let described = if problem.is_some() {
        " aria-describedby=\"code-error\""
    } else {
        ""
    };
    let problem = problem
        .map(|p| {
            format!(
                "<p class=\"err\" id=\"code-error\" role=\"alert\">{}</p>",
                email_off(&esc(p))
            )
        })
        .unwrap_or_default();
    let body = format!(
        "<h1>Check your email</h1>\
         <p>If <strong>{address}</strong> may sign in here, a 6-digit code is on its way to it. \
         The code works once, for {minutes} minutes, in this browser only.</p>\
         <form method=\"post\" action=\"{base}/auth/email/verify\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <label for=\"code\">Code</label>\
         <input id=\"code\" name=\"code\" inputmode=\"numeric\" pattern=\"[0-9 ]*\" \
         maxlength=\"12\" autocomplete=\"one-time-code\" required{described}>{problem}\
         <div class=\"actions\"><button class=\"primary\" type=\"submit\">Sign in</button>\
         </div></form>\
         <form method=\"post\" action=\"{base}/auth/email\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <input type=\"hidden\" name=\"email\" value=\"{address_attr}\">\
         <div class=\"actions\"><button type=\"submit\">Send a new code</button></div></form>",
        address = email_off(&esc(address)),
        address_attr = email_off_attr(&esc(address)),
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

/// The return address shown on the consent page: the redirect URI's origin, without the scheme's
/// default port (`https://claude.ai:443` shows as `https://claude.ai` and `http://[::1]:80` as
/// `http://[::1]`, scheme-relative), while a non-default port stays. Path, query and userinfo
/// are not shown, as before. Empty when the URI does not parse.
fn display_origin(redirect_uri: &str) -> String {
    let Ok(mut u) = Url::parse(redirect_uri) else {
        return String::new();
    };
    // The scheme's own default port goes; any other port stays. (`port_or_known_default` would
    // do the opposite: it reports the port that is there, default or not.)
    let scheme_default = match u.scheme() {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    };
    if matches!(u.port(), Some(p) if scheme_default == Some(p)) {
        let _ = u.set_port(None);
    }
    let o = u.origin().ascii_serialization();
    if o == "null" { String::new() } else { o }
}

/// The page that sends the browser on to `to` where a redirect cannot be used: after the
/// consent form (whose `form-action` would also govern a redirect chain), and for a target CSP
/// cannot name ([`csp_source`]). A refresh, and a link for when it is blocked.
pub fn continue_to(to: &str) -> Response {
    let mut res = page(
        StatusCode::OK,
        "Returning to the app",
        &format!(
            "<h1>Returning to the app</h1><p><a class=\"button\" href=\"{to}\">Continue</a></p>",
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

/// The consent page, in the order a reader checks it: who is asking (the client name; for a
/// dynamically registered client, a prominent warning that the name is self-declared and
/// unverified), what it can do, where the answer goes (the redirect URI's origin, without the
/// scheme's default port, with a warning for a loopback address), who is signed in, and the time
/// zone a new study record will use.
pub fn consent(
    settings: &Settings,
    req: &AuthzRequest,
    user: &Identity,
    csrf: &str,
    tz: &str,
    problem: Option<&str>,
) -> Response {
    let shown_origin = display_origin(&req.redirect_uri);
    let target = Url::parse(&req.redirect_uri).ok();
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
    let (who, unverified) = if req.client.kind == "cimd" {
        (
            format!(
                "<p><strong>{name}</strong> (identified by <span class=\"host\">{id}</span>) \
                 is asking to use your study record.</p>",
                name = email_off(&esc(&req.client.name)),
                id = esc(&req.client.id),
            ),
            String::new(),
        )
    } else {
        (
            format!(
                "<p><strong>{name}</strong> is asking to use your study record.</p>",
                name = email_off(&esc(&req.client.name)),
            ),
            "<p class=\"warn\">This is an unverified, self-declared name: any app can register \
             under any name, so check where you are sent back to.</p>"
                .to_string(),
        )
    };
    let described = if problem.is_some() {
        " aria-describedby=\"tz-error\""
    } else {
        ""
    };
    let problem = problem
        .map(|p| {
            format!(
                "<p class=\"err\" id=\"tz-error\" role=\"alert\">{}</p>",
                email_off(&esc(p))
            )
        })
        .unwrap_or_default();
    let auto = if problem.is_empty() { "1" } else { "0" };
    let body = format!(
        "<h1>Allow {name} to use your Keystone study record?</h1>\
         <h2>Who is asking</h2>{who}{unverified}\
         <h2>What it can do</h2><p>Read and change your study record (concepts, questions, \
         answers and mastery) through Keystone's study tools.</p>\
         <h2>Where you are sent back to</h2>\
         <p>If you allow it, you are sent back to <span class=\"host\">{host}</span>.</p>{warn}\
         <h2>Your account</h2>\
         <p>Signed in with {via} as <strong>{login}</strong> (account <code>{account}</code>).</p>\
         <form method=\"post\" action=\"{base}/oauth/consent\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <label for=\"tz\">Your time zone (used when your study record is created; an existing \
         record keeps its own)</label>\
         <input id=\"tz\" name=\"tz\" value=\"{tz}\" data-auto=\"{auto}\" maxlength=\"64\" \
         autocomplete=\"off\" spellcheck=\"false\"{described}>{problem}\
         <div class=\"actions\"><button class=\"primary\" type=\"submit\" name=\"decision\" \
         value=\"allow\">Allow</button><button type=\"submit\" name=\"decision\" \
         value=\"deny\">Deny</button></div>\
         </form>",
        name = email_off(&esc(&req.client.name)),
        host = esc(&shown_origin),
        via = match user {
            Identity::Github(_) => "GitHub",
            Identity::Email(_) => "email",
        },
        login = email_off(&esc(&user.label())),
        account = esc(&user.store_id()),
        base = esc(&settings.base),
        csrf = esc(csrf),
        tz = esc(tz),
    );
    // The form posts only here; the answer is a page that sends the browser on to the client
    // (`continue_to`), never a redirect, so no other origin needs to be in form-action.
    page(StatusCode::OK, "Allow access", &body, "'self'")
}

/// The sign-out page (a form, so signing out is a POST with a CSRF token).
pub fn delete_account(settings: &Settings, name: &str, csrf: &str) -> Response {
    let retention = deletion_retention(settings);
    let body = format!(
        "<h1>Delete my account</h1><p>This removes your account and study data. {retention} See the <a href=\"/privacy\">privacy page</a> for details.</p><p>Type <strong>{}</strong> exactly to confirm.</p><form method=\"post\" action=\"{}/auth/account/delete\"><input type=\"hidden\" name=\"csrf\" value=\"{}\"><label for=\"confirmation\">Name or email</label><input id=\"confirmation\" name=\"confirmation\" required><div class=\"actions\"><button class=\"primary\" type=\"submit\">Delete my account</button></div></form>",
        email_off(&esc(name)),
        esc(&settings.base),
        esc(csrf)
    );
    page(StatusCode::OK, "Delete my account", &body, "'self'")
}

pub fn account_deleted(settings: &Settings) -> Response {
    let retention = deletion_retention(settings);
    page(
        StatusCode::OK,
        "Account deleted",
        &format!(
            "<h1>Account deleted</h1><p>Your account and study data have been removed. {retention}</p>"
        ),
        "'self'",
    )
}

fn deletion_retention(settings: &Settings) -> String {
    let local = match settings.local_backup_keep {
        Some(days) => format!(
            "This server keeps up to one complete local snapshot for each of its {days} newest UTC dates; its newest complete snapshot remains available if a later run fails. "
        ),
        None => "Local snapshots are not configured on this server. ".to_string(),
    };
    format!("{local}Hosted encrypted Cloudflare R2 copies are removed 14 days after upload.")
}

pub fn logout(settings: &Settings, login: Option<&str>, csrf: &str) -> Response {
    // A GitHub login is shown as `@login`, an email account's label (its address) as it is.
    let who = login
        .map(|l| {
            let at = if l.contains('@') { "" } else { "@" };
            format!(" as <strong>{at}{}</strong>", email_off(&esc(l)))
        })
        .unwrap_or_default();
    page(
        StatusCode::OK,
        "Sign out",
        &format!(
            "<h1>Sign out of Keystone</h1><p>You are signed in{who}.</p>\
             <form method=\"post\" action=\"{base}/auth/logout\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
             <div class=\"actions\"><button class=\"primary\" type=\"submit\">Sign out</button>\
             </div></form>",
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
    use axum::http::HeaderMap;

    use super::super::Lifetimes;
    use super::*;
    use crate::mcp::auth::store::ClientInfo;

    fn settings() -> Settings {
        Settings {
            host: "keystone.example".into(),
            base: "https://keystone.example".into(),
            base_url: Url::parse("https://keystone.example").unwrap(),
            resource: "https://keystone.example/mcp".into(),
            operator: None,
            lifetimes: Lifetimes::default(),
            local_backup_keep: None,
        }
    }

    #[test]
    fn deletion_retention_reports_configured_local_count_and_r2_expiry() {
        let mut settings = settings();
        settings.local_backup_keep = Some(3);
        let retention = deletion_retention(&settings);
        assert!(
            retention.contains("one complete local snapshot for each of its 3 newest UTC dates")
        );
        assert!(retention.contains("14 days after upload"));

        settings.local_backup_keep = None;
        assert!(deletion_retention(&settings).contains("Local snapshots are not configured"));
    }

    fn request(name: &str, kind: &str, id: &str, redirect_uri: &str) -> AuthzRequest {
        AuthzRequest {
            client: ClientInfo {
                id: id.into(),
                name: name.into(),
                redirect_uris: vec![redirect_uri.into()],
                kind: kind.into(),
            },
            redirect_uri: redirect_uri.into(),
            state: "state".into(),
            challenge: "challenge".into(),
            scope: "keystone".into(),
        }
    }

    fn github(id: u64, login: &str) -> Identity {
        Identity::Github(GithubUser {
            id,
            login: login.into(),
            name: None,
        })
    }

    async fn rendered(res: Response) -> (HeaderMap, String) {
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (headers, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
        headers[name].to_str().unwrap()
    }

    /// Every page, with minimal arguments.
    async fn every_page() -> Vec<(&'static str, HeaderMap, String)> {
        let s = settings();
        let pages: Vec<(&'static str, Response)> = vec![
            ("error", error(StatusCode::BAD_REQUEST, "boom")),
            ("too_many", too_many(9, "slow down")),
            (
                "choose",
                choose(
                    &s,
                    "tok",
                    true,
                    Some("https://github.example".into()),
                    None,
                    "",
                ),
            ),
            (
                "choose_email",
                choose(&s, "tok", false, None, None, "a@b.edu"),
            ),
            ("code_entry", code_entry(&s, "tok", "a@b.edu", 10, None)),
            (
                "continue_to",
                continue_to("https://client.example/cb?code=x"),
            ),
            (
                "not_allowed",
                not_allowed(&GithubUser {
                    id: 3,
                    login: "bob".into(),
                    name: None,
                }),
            ),
            (
                "consent",
                consent(
                    &s,
                    &request(
                        "Test client",
                        "dcr",
                        "client-1",
                        "https://client.example:443/cb",
                    ),
                    &github(1001, "ann"),
                    "tok",
                    "UTC",
                    None,
                ),
            ),
            ("logout", logout(&s, Some("ann"), "tok")),
            ("signed_out", signed_out(&s)),
        ];
        let mut out = Vec::new();
        for (name, res) in pages {
            let (headers, body) = rendered(res).await;
            out.push((name, headers, body));
        }
        out
    }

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

    #[test]
    fn display_origin_drops_only_the_default_port() {
        for (uri, shown) in [
            ("https://claude.ai:443/cb?state=x", "https://claude.ai"),
            ("http://localhost:80/cb", "http://localhost"),
            ("https://localhost:8443/cb", "https://localhost:8443"),
            ("http://localhost:3118/cb", "http://localhost:3118"),
            ("https://claude.ai/cb", "https://claude.ai"),
            ("http://[::1]:7777/cb", "http://[::1]:7777"),
            // Scheme-relative: http's default port is dropped on IPv6 too.
            ("http://[::1]:80/cb", "http://[::1]"),
            ("https://[::1]:443/cb", "https://[::1]"),
            // Path, query and userinfo are not shown, as before.
            (
                "https://user:pw@claude.ai:443/cb?state=x",
                "https://claude.ai",
            ),
            // Uppercase scheme and host canonicalise (and the port still goes).
            ("HTTPS://CLIENT.EXAMPLE:443/Path", "https://client.example"),
            ("HTTP://LOCALHOST:80/cb", "http://localhost"),
            ("not a url", ""),
        ] {
            assert_eq!(display_origin(uri), shown, "{uri}");
        }
    }

    /// Every colour token the inline `STYLE` defines: the drift test below holds each
    /// one to the same-named token in `web/src/app.css`, so a dashboard re-theme
    /// cannot silently strand these pages on the old colours.
    const COLOUR_TOKENS: [&str; 12] = [
        "--ground",
        "--surface",
        "--raised",
        "--sunken",
        "--line",
        "--text",
        "--dim",
        "--accent",
        "--on-accent",
        "--warn",
        "--warn-soft",
        "--stop",
    ];

    fn token_in<'a>(segment: &'a str, token: &str) -> Option<&'a str> {
        let at = segment.find(&format!("{token}:"))? + token.len() + 1;
        let rest = &segment[at..];
        // A value ends at its `;`, or at the block's `}` for a block's last token
        // (the minified `STYLE` has no `;` there).
        let end = rest.find([';', '}'])?;
        Some(rest[..end].trim())
    }

    /// The light (`:root`) and dark (`prefers-color-scheme` media) segments of a
    /// stylesheet in `app.css`'s shape: light first, then the media block. The
    /// forced-theme blocks that follow in `app.css` fall outside the dark segment.
    fn theme_segments(css: &str) -> (&str, &str) {
        let dark = css
            .find("@media (prefers-color-scheme:")
            .expect("a dark media block");
        let dark_end = css[dark..]
            .find(":root[data-theme")
            .map_or(css.len(), |i| dark + i);
        (&css[..dark], &css[dark..dark_end])
    }

    /// The custom properties a stylesheet defines (`--name:`), not its `var(--name)` uses.
    fn defined_properties(css: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = css;
        while let Some(at) = rest.find("--") {
            let tail = &rest[at + 2..];
            let end = tail
                .find(|c: char| !(c.is_ascii_lowercase() || c == '-'))
                .unwrap_or(tail.len());
            if tail[end..].starts_with(':') {
                out.push(format!("--{}", &tail[..end]));
            }
            rest = &tail[end..];
        }
        out
    }

    #[test]
    fn inline_tokens_match_the_dashboard_theme() {
        let app_css = include_str!("../../../web/src/app.css");
        let (style_light, style_dark) = theme_segments(STYLE);
        let (app_light, app_dark) = theme_segments(app_css);
        for token in COLOUR_TOKENS {
            for (theme, style_seg, app_seg) in [
                ("light", style_light, app_light),
                ("dark", style_dark, app_dark),
            ] {
                assert_eq!(
                    token_in(style_seg, token),
                    token_in(app_seg, token),
                    "{token} ({theme}) drifted between pages.rs STYLE and web/src/app.css"
                );
            }
        }
        // And `STYLE` defines no custom property this list does not know about, so a
        // new colour token cannot slip in untracked.
        let known = [
            "--radius-control",
            "--radius-panel",
            "--font-ui",
            "--font-numeric",
        ];
        for name in defined_properties(STYLE) {
            assert!(
                COLOUR_TOKENS.contains(&name.as_str()) || known.contains(&name.as_str()),
                "{name} is defined in STYLE but not tracked by this test"
            );
        }
    }

    #[tokio::test]
    async fn hostile_field_values_stay_escaped() {
        let s = settings();
        // A crafted time zone and CSRF token cannot break out of their attributes:
        // both are interpolated into `value="…"`.
        let (_, body) = rendered(consent(
            &s,
            &request("Test client", "dcr", "c1", "https://client.example/cb"),
            &github(1, "ann"),
            "tok\"en<x>",
            "\"><script>alert(1)</script>",
            None,
        ))
        .await;
        assert!(
            body.contains("name=\"csrf\" value=\"tok&quot;en&lt;x&gt;\""),
            "{body}"
        );
        assert!(
            body.contains("value=\"&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\""),
            "{body}"
        );
        assert!(!body.contains("\"><script>alert(1)"), "{body}");

        // A CIMD client id is shown in the identified-by line: escaped there too.
        let (_, body) = rendered(consent(
            &s,
            &request(
                "Metadata client",
                "cimd",
                "<b>https://x.example/m.json</b>",
                "https://client.example/cb",
            ),
            &github(1, "ann"),
            "tok",
            "UTC",
            None,
        ))
        .await;
        assert!(!body.contains("<b>https://x.example/m.json</b>"), "{body}");
        assert!(
            body.contains("&lt;b&gt;https://x.example/m.json&lt;/b&gt;"),
            "{body}"
        );

        // A quote in a continue target cannot break out of the href.
        let (_, body) = rendered(continue_to("https://example.com/\" onclick=\"alert(1)")).await;
        assert!(
            body.contains("href=\"https://example.com/&quot; onclick=&quot;alert(1)\""),
            "{body}"
        );
        assert!(!body.contains("href=\"https://example.com/\""), "{body}");
    }

    #[tokio::test]
    async fn every_page_has_one_h1_the_brand_and_the_safe_headers() {
        for (name, headers, body) in every_page().await {
            assert_eq!(body.matches("<h1").count(), 1, "{name}: {body}");
            assert!(body.contains("class=\"brand\""), "{name} brand: {body}");
            assert!(body.contains("Keystone"), "{name} brand name: {body}");
            for link in ["/relate", "/help", "/privacy", "github.com/nrynss/keystone"] {
                assert!(body.contains(link), "{name} header link {link}: {body}");
            }
            let csp = header(&headers, "content-security-policy");
            assert!(csp.contains("default-src 'none'"), "{name}: {csp}");
            assert!(csp.contains("frame-ancestors 'none'"), "{name}: {csp}");
            assert!(csp.contains("base-uri 'none'"), "{name}: {csp}");
            assert_eq!(header(&headers, "cache-control"), "no-store", "{name}");
            assert_eq!(header(&headers, "referrer-policy"), "same-origin", "{name}");
            assert!(
                header(&headers, "content-type").starts_with("text/html"),
                "{name}"
            );
            // The served style and script bytes are the hashed bytes.
            let style = body
                .split("<style>")
                .nth(1)
                .and_then(|b| b.split("</style>").next())
                .unwrap();
            assert_eq!(style, STYLE, "{name}");
            assert!(csp.contains(&csp_hash(style)), "{name}: {csp}");
            // Two scripts: the theme restore in the head, then the page script.
            let scripts: Vec<&str> = body
                .split("<script>")
                .skip(1)
                .filter_map(|b| b.split("</script>").next())
                .collect();
            assert_eq!(scripts, [THEME_HEAD, SCRIPT], "{name}");
            for script in scripts {
                assert!(csp.contains(&csp_hash(script)), "{name}: {csp}");
            }
        }
    }

    #[tokio::test]
    async fn form_action_is_per_page() {
        let s = settings();
        let none_pages = [
            error(StatusCode::BAD_REQUEST, "x"),
            too_many(1, "x"),
            continue_to("https://client.example/cb"),
            not_allowed(&GithubUser {
                id: 1,
                login: "bob".into(),
                name: None,
            }),
            signed_out(&s),
        ];
        for res in none_pages {
            let (h, _) = rendered(res).await;
            assert!(
                header(&h, "content-security-policy").contains("form-action 'none'"),
                "{}",
                header(&h, "content-security-policy")
            );
        }
        let self_pages = [
            choose(&s, "t", false, None, None, ""),
            code_entry(&s, "t", "a@b.edu", 10, None),
            consent(
                &s,
                &request("Test client", "dcr", "c1", "https://client.example/cb"),
                &github(1, "ann"),
                "t",
                "UTC",
                None,
            ),
            logout(&s, None, "t"),
        ];
        for res in self_pages {
            let (h, _) = rendered(res).await;
            assert!(
                header(&h, "content-security-policy").contains("form-action 'self'"),
                "{}",
                header(&h, "content-security-policy")
            );
        }
        // With GitHub, its authorize origin joins the choice page's form-action.
        let (h, _) = rendered(choose(
            &s,
            "t",
            true,
            Some("https://github.example".into()),
            None,
            "",
        ))
        .await;
        assert!(
            header(&h, "content-security-policy")
                .contains("form-action 'self' https://github.example"),
            "{}",
            header(&h, "content-security-policy")
        );
    }

    #[tokio::test]
    async fn consent_hierarchy_escapes_and_keeps_its_fields() {
        let s = settings();
        let evil_name = "<script>alert(1)</script>";
        let evil_login = "<img src=x onerror=alert(1)>";
        let req = request(
            evil_name,
            "dcr",
            "client-1",
            "https://claude.ai:443/api/mcp/auth_callback",
        );
        let (_, body) = rendered(consent(
            &s,
            &req,
            &github(7, evil_login),
            "tok",
            "Europe/London",
            Some("<b>bad zone</b>"),
        ))
        .await;
        // Who is asking, unverified and prominent; nothing hostile reaches the page raw.
        assert!(body.contains("Who is asking"), "{body}");
        assert!(body.contains("unverified, self-declared name"), "{body}");
        assert!(!body.contains("<script>alert"), "{body}");
        assert!(!body.contains("<img src=x"), "{body}");
        assert!(
            body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{body}"
        );
        assert!(
            body.contains("&lt;img src=x onerror=alert(1)&gt;"),
            "{body}"
        );
        // What they can do, and where the answer goes without the default port.
        assert!(body.contains("What it can do"), "{body}");
        assert!(
            body.contains("concepts, questions, answers and mastery"),
            "{body}"
        );
        assert!(body.contains("Where you are sent back to"), "{body}");
        assert!(body.contains("https://claude.ai"), "{body}");
        assert!(!body.contains("https://claude.ai:443"), "{body}");
        // The signed-in account, in the shape other pages' readers look for.
        assert!(body.contains("Your account"), "{body}");
        assert!(
            body.contains("Signed in with GitHub as <strong><!--email_off-->@"),
            "{body}"
        );
        // The form's fields and semantics are unchanged; the error names its field.
        assert!(
            body.contains("action=\"https://keystone.example/oauth/consent\""),
            "{body}"
        );
        assert!(body.contains("name=\"csrf\" value=\"tok\""), "{body}");
        assert!(body.contains("<label for=\"tz\">"), "{body}");
        assert!(
            body.contains("id=\"tz\" name=\"tz\" value=\"Europe/London\" data-auto=\"0\""),
            "{body}"
        );
        assert!(body.contains("aria-describedby=\"tz-error\""), "{body}");
        assert!(body.contains("id=\"tz-error\" role=\"alert\""), "{body}");
        assert!(body.contains("&lt;b&gt;bad zone&lt;/b&gt;"), "{body}");
        // Allow is the primary button; Deny is not, and they do not look alike.
        assert!(
            body.contains(
                "<button class=\"primary\" type=\"submit\" name=\"decision\" value=\"allow\">Allow</button>"
            ),
            "{body}"
        );
        assert!(
            body.contains("<button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button>"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn consent_names_a_cimd_client_by_its_id() {
        let s = settings();
        let req = request(
            "Metadata client",
            "cimd",
            "https://client.example/mcp.json",
            "http://[::1]:7777/cb",
        );
        let (_, body) = rendered(consent(&s, &req, &github(1, "ann"), "tok", "UTC", None)).await;
        assert!(body.contains("Metadata client"), "{body}");
        assert!(
            body.contains(
                "identified by <span class=\"host\">https://client.example/mcp.json</span>"
            ),
            "{body}"
        );
        // A loopback answer warns, and a non-default IPv6 port stays.
        assert!(body.contains("your own computer"), "{body}");
        assert!(body.contains("http://[::1]:7777"), "{body}");
        assert!(!body.contains("unverified, self-declared name"), "{body}");
        assert!(body.contains("data-auto=\"1\""), "{body}");
    }

    #[tokio::test]
    async fn choose_presents_peer_options_and_names_the_email_error() {
        let s = settings();
        let (_, body) = rendered(choose(
            &s,
            "tok",
            true,
            Some("https://github.example".into()),
            Some("<x>nope</x>"),
            "a\"b@b.edu",
        ))
        .await;
        assert!(body.matches("<h2>GitHub</h2>").count() == 1, "{body}");
        assert!(body.matches("<h2>Email</h2>").count() == 1, "{body}");
        assert!(
            body.contains("action=\"https://keystone.example/auth/github\""),
            "{body}"
        );
        assert!(
            body.contains("action=\"https://keystone.example/auth/email\""),
            "{body}"
        );
        assert!(body.contains("Continue with GitHub"), "{body}");
        assert!(body.contains("Email me a code"), "{body}");
        // The address is an attribute value: a quote in it is escaped, and the `@` is
        // entity-encoded (see `email_off_attr`), never a raw `local@domain` pattern.
        assert!(body.contains("value=\"a&quot;b&#64;b.edu\""), "{body}");
        assert!(body.contains("aria-describedby=\"email-error\""), "{body}");
        assert!(body.contains("id=\"email-error\" role=\"alert\""), "{body}");
        assert!(body.contains("&lt;x&gt;nope&lt;/x&gt;"), "{body}");

        // Email sign-in alone: no GitHub card.
        let (_, body) = rendered(choose(&s, "tok", false, None, None, "")).await;
        assert!(!body.contains("Continue with GitHub"), "{body}");
        assert!(!body.contains("<h2>GitHub</h2>"), "{body}");
    }

    #[tokio::test]
    async fn code_entry_keeps_its_input_contract() {
        let s = settings();
        let (_, body) = rendered(code_entry(&s, "tok", "<a@b.edu>", 10, Some("wrong code"))).await;
        assert!(body.contains("Check your email"), "{body}");
        assert!(body.contains("&lt;a@b.edu&gt;"), "{body}");
        assert!(!body.contains("<strong><a@b.edu></strong>"), "{body}");
        for attr in [
            "id=\"code\" name=\"code\"",
            "inputmode=\"numeric\"",
            "pattern=\"[0-9 ]*\"",
            "maxlength=\"12\"",
            "autocomplete=\"one-time-code\"",
            "aria-describedby=\"code-error\"",
            "id=\"code-error\" role=\"alert\"",
            "name=\"csrf\" value=\"tok\"",
            "action=\"https://keystone.example/auth/email/verify\"",
            "action=\"https://keystone.example/auth/email\"",
            "name=\"email\" value=\"&lt;a&#64;b.edu&gt;\"",
        ] {
            assert!(body.contains(attr), "{attr}: {body}");
        }
    }

    #[tokio::test]
    async fn continue_to_keeps_its_refresh_and_link() {
        let to = "http://[::1]:7777/cb?code=x&state=y";
        let (h, body) = rendered(continue_to(to)).await;
        assert_eq!(h["refresh"].to_str().unwrap(), format!("0;url={to}"));
        assert!(body.contains(&format!("href=\"{}\"", esc(to))), "{body}");
        assert!(body.contains(">Continue</a>"), "{body}");
    }

    #[tokio::test]
    async fn errors_and_refusals_escape_their_values() {
        let s = settings();
        let (_, body) = rendered(error(StatusCode::BAD_REQUEST, "<script>x</script>")).await;
        assert!(!body.contains("<script>x"), "{body}");
        assert!(body.contains("&lt;script&gt;x&lt;/script&gt;"), "{body}");

        let (_, body) = rendered(not_allowed(&GithubUser {
            id: 9,
            login: "<bob>".into(),
            name: None,
        }))
        .await;
        assert!(body.contains("invitation-only"), "{body}");
        assert!(body.contains("<strong>@&lt;bob&gt;</strong>"), "{body}");

        let (_, body) = rendered(logout(&s, Some("<ann>"), "tok")).await;
        assert!(
            body.contains(
                "You are signed in as <strong>@<!--email_off-->&lt;ann&gt;<!--/email_off--></strong>."
            ),
            "{body}"
        );
        let (_, body) = rendered(logout(&s, Some("ann@b.edu"), "tok")).await;
        assert!(
            body.contains(
                "You are signed in as <strong><!--email_off-->ann@b.edu<!--/email_off--></strong>."
            ),
            "{body}"
        );
    }

    /// Removes every `<!--email_off-->…<!--/email_off-->` span, leaving the rest of the page.
    fn without_email_off(body: &str) -> String {
        let mut out = String::new();
        let mut rest = body;
        while let Some(start) = rest.find("<!--email_off-->") {
            out.push_str(&rest[..start]);
            let after = &rest[start + "<!--email_off-->".len()..];
            let end = after
                .find("<!--/email_off-->")
                .expect("a closing email_off comment");
            rest = &after[end + "<!--/email_off-->".len()..];
        }
        out.push_str(rest);
        out
    }

    #[tokio::test]
    async fn every_displayed_address_is_opted_out_of_cloudflare_obfuscation() {
        let s = settings();
        let address = "ann@example.com";
        let wrapped = format!("<!--email_off-->{address}<!--/email_off-->");
        // Each text-node display of an address: exactly one wrapped occurrence, and the
        // address nowhere else unwrapped once the wrapped spans are removed.
        let (_, delete_body) = rendered(delete_account(&s, address, "tok")).await;
        let (_, code_body) = rendered(code_entry(&s, "tok", address, 10, None)).await;
        let (_, consent_body) = rendered(consent(
            &s,
            &request("Test client", "dcr", "c1", "https://client.example/cb"),
            &Identity::Email(super::super::EmailUser {
                address: address.into(),
            }),
            "tok",
            "UTC",
            None,
        ))
        .await;
        let (_, logout_body) = rendered(logout(&s, Some(address), "tok")).await;
        for (name, body) in [
            ("delete_account", delete_body),
            ("code_entry", code_body),
            ("consent (email)", consent_body),
            ("logout (email)", logout_body),
        ] {
            assert_eq!(body.matches(&wrapped).count(), 1, "{name}: {body}");
            assert!(
                !without_email_off(&body).contains(address),
                "{name} shows {address} unwrapped: {body}"
            );
        }
        // Login displays that may be a GitHub login are wrapped unconditionally too
        // (invisible for a non-address): consent's `@login` label and logout's login.
        let (_, body) = rendered(consent(
            &s,
            &request("Test client", "dcr", "c1", "https://client.example/cb"),
            &github(1, "ann"),
            "tok",
            "UTC",
            None,
        ))
        .await;
        assert!(
            body.contains("<!--email_off-->@ann<!--/email_off-->"),
            "{body}"
        );
        let (_, body) = rendered(logout(&s, Some("ann"), "tok")).await;
        assert!(
            body.contains("<strong>@<!--email_off-->ann<!--/email_off--></strong>"),
            "{body}"
        );
        // Attributes cannot hold comments, so an echoed address there has its `@`
        // entity-encoded instead: no raw address pattern remains anywhere on the page.
        let (_, body) = rendered(choose(&s, "tok", false, None, None, address)).await;
        assert_eq!(body.matches(&wrapped).count(), 0, "choose: {body}");
        assert!(
            body.contains("value=\"ann&#64;example.com\""),
            "choose: {body}"
        );
        assert!(!body.contains(address), "choose: {body}");
        let (_, body) = rendered(code_entry(&s, "tok", address, 10, None)).await;
        assert!(
            body.contains("name=\"email\" value=\"ann&#64;example.com\""),
            "code_entry resend field: {body}"
        );
        assert!(
            !without_email_off(&body).contains(address),
            "code_entry resend field unwrapped: {body}"
        );
        // Problem and message texts are wrapped whole: a caller-supplied sentence may
        // carry an example address (as `normalize`'s refusal does) or a typed value
        // (the consent time-zone refusal echoes what was typed).
        let example = "ann@school.edu";
        let problem = "enter an email address such as ann@school.edu";
        let problem_wrapped = format!("<!--email_off-->{problem}<!--/email_off-->");
        let (_, body) = rendered(choose(&s, "tok", false, None, Some(problem), address)).await;
        assert_eq!(
            body.matches(&problem_wrapped).count(),
            1,
            "choose problem: {body}"
        );
        assert!(
            !without_email_off(&body).contains(example),
            "choose problem unwrapped: {body}"
        );
        let (_, body) = rendered(error(StatusCode::BAD_REQUEST, problem)).await;
        assert!(body.contains(&problem_wrapped), "error message: {body}");
        assert!(
            !without_email_off(&body).contains(example),
            "error message unwrapped: {body}"
        );
        let (_, body) = rendered(code_entry(&s, "tok", address, 10, Some(problem))).await;
        assert!(
            body.contains(&problem_wrapped),
            "code_entry problem: {body}"
        );
        assert!(
            !without_email_off(&body).contains(example),
            "code_entry problem unwrapped: {body}"
        );
        let (_, body) = rendered(consent(
            &s,
            &request("Test client", "dcr", "c1", "https://client.example/cb"),
            &github(1, "ann"),
            "tok",
            "UTC",
            Some(problem),
        ))
        .await;
        assert!(body.contains(&problem_wrapped), "consent problem: {body}");
        assert!(
            !without_email_off(&body).contains(example),
            "consent problem unwrapped: {body}"
        );
        // A client name may itself be address-shaped (`check_client_name` allows `@`):
        // both display sites (the heading and who-is-asking) are wrapped.
        let (_, body) = rendered(consent(
            &s,
            &request(address, "dcr", "c1", "https://client.example/cb"),
            &github(1, "ann"),
            "tok",
            "UTC",
            None,
        ))
        .await;
        assert_eq!(
            body.matches(&wrapped).count(),
            2,
            "consent client name: {body}"
        );
        assert!(
            !without_email_off(&body).contains(address),
            "consent client name unwrapped: {body}"
        );
        // Hostile markup in the confirmation name stays escaped inside the opt-out span.
        let (_, body) = rendered(delete_account(&s, "<b>ann@example.com</b>", "tok")).await;
        assert!(
            body.contains("<!--email_off-->&lt;b&gt;ann@example.com&lt;/b&gt;<!--/email_off-->"),
            "{body}"
        );
        assert!(!body.contains("<b>ann"), "{body}");
    }
}
