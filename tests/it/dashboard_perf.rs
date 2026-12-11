//! #87: dashboard reads under concurrency. Twelve mixed requests (the burst three tabs
//! produce on a refresh: `/panels` + `/concepts` + `/answers` each) for one student against
//! a public-mode server must all complete promptly; before the fix they queued behind one
//! another for seconds (see the commit message / issue for the measured stage timings).
//!
//! The server is the real public stack (`dashboard::public_router` over a real `Auth` with
//! deletion management configured, so the per-request viewer lookup and account-admission
//! lease are the production path); only the sign-in is shortcut, by minting a session
//! directly in the auth store instead of driving the GitHub OAuth dance. The store is the
//! sample algebra store enlarged with extra concepts/questions/answers so a solo `/panels`
//! costs roughly what the hosted student's does.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use keystone::dashboard::{self, ChangeFeed, Shutdown};
use keystone::grade::{self, Key, NewQuestion};
use keystone::graph::{self, NewConcept};
use keystone::mcp::auth::{
    Auth, AuthClock, GithubConfig, GithubEndpoints, PublicConfig, Rate, SESSION_COOKIE, Secret,
};
use keystone::schema::StoreConfig;
use keystone::store::StoreManager;

const HOST: &str = "keystone.test";
const STUDENT: &str = "gh-1";
/// Extra concepts seeded on top of the sample store (13 concepts), each with a question and
/// four answers on four days, so `/panels` evaluates ~50 concepts per request: enough that
/// the pre-fix per-concept subject-start scans dominated a request, small enough that this
/// test stays quick in a debug build.
const EXTRA_CONCEPTS: usize = 40;
/// The concurrency burst: three tabs refreshing at once, four rounds deep.
const CONCURRENT: usize = 12;

/// Copies the sample store into `dir` as `STUDENT`'s file and enlarges it through the
/// normal write APIs, then releases it (the server's manager opens it cold).
///
/// Measurement mode (#87): with `DASHBOARD_PERF_STORE` set to a copied production `.rl`
/// file, that store is used as-is instead (no enlargement), so the same burst can be run
/// against a real student's data on the owner's box:
/// `DASHBOARD_PERF_LOG=1 DASHBOARD_PERF_STORE=/path/to/student.rl \
///  cargo test --test it concurrent_dashboard_reads_for_one_student_are_prompt -- --nocapture`
/// (the slow-request stage logs are the output to compare).
fn seed_store(dir: &std::path::Path) {
    if let Some(path) = std::env::var_os("DASHBOARD_PERF_STORE") {
        std::fs::copy(&path, dir.join(format!("{STUDENT}.rl"))).unwrap();
        return;
    }
    let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/algebra.rl");
    std::fs::copy(&sample, dir.join(format!("{STUDENT}.rl"))).unwrap();
    let manager = StoreManager::new(dir, 4, StoreConfig::default()).unwrap();
    let concepts: Vec<NewConcept> = (0..EXTRA_CONCEPTS)
        .map(|i| NewConcept {
            id: format!("extra-{i}"),
            name: format!("Extra {i}"),
            description: format!("Seeded concept {i}"),
            prerequisites: vec![],
            materials: vec![],
        })
        .collect();
    manager
        .with_connection(STUDENT, |conn| {
            graph::add_concepts(conn, &[], &concepts, "2026-01-01T09:00:00Z")?;
            for i in 0..EXTRA_CONCEPTS {
                let cid = format!("extra-{i}");
                grade::create_question(
                    conn,
                    &NewQuestion {
                        id: format!("q-{cid}"),
                        concept_id: cid.clone(),
                        prompt: format!("Question {i}?"),
                        choices: vec![],
                        key: Key::ShortExact {
                            accepted: vec!["x".into()],
                            case_sensitive: false,
                        },
                    },
                    "2026-01-01T09:00:00Z",
                )?;
                for day in 1..=4 {
                    grade::submit_answer(
                        conn,
                        &format!("q-{cid}"),
                        &format!("a-{cid}-{day}"),
                        "x",
                        &format!("2026-01-0{day}T09:00:00Z"),
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();
    manager.shutdown().unwrap();
}

/// Starts the public-mode dashboard for `STUDENT` on a loopback port; returns the base URL
/// and a session cookie value for that student.
async fn start_public(dir: &std::path::Path) -> (String, String) {
    // A free port first, because the public base URL names it.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut public = PublicConfig::new(HOST);
    public.base_url = Some(format!("http://{HOST}:{port}"));
    public.github = Some(GithubConfig {
        client_id: "perf87".into(),
        client_secret: Secret::new("perf87-secret"),
        endpoints: GithubEndpoints {
            authorize: "http://127.0.0.1:1/authorize".into(),
            token: "http://127.0.0.1:1/token".into(),
            user: "http://127.0.0.1:1/user".into(),
        },
    });
    public.client_ip_header = Some("x-test-client-ip".into());
    public.limits.calls = Rate::new(100_000, Duration::from_millis(1));
    public.limits.flows = Rate::new(100_000, Duration::from_millis(1));
    public.limits.register = Rate::new(100_000, Duration::from_millis(1));
    public.limits.mcp_inits = Rate::new(100_000, Duration::from_millis(1));

    let manager = Arc::new(StoreManager::new(dir, 64, StoreConfig::default()).unwrap());
    let auth = Auth::start(&public, dir, "UTC").unwrap();
    auth.configure_deletions(manager.clone()).unwrap();
    let now = AuthClock::system().now();
    auth.store()
        .upsert_account(STUDENT, 1, "ann", Some("Ann"), now)
        .unwrap();
    let (session, _) = auth
        .store()
        .create_session(STUDENT, now + 3600, now, 0)
        .unwrap();

    let sign_in: Arc<dyn dashboard::SignIn> = auth.clone();
    let app =
        dashboard::public_router(manager.clone(), ChangeFeed::new(), Shutdown::new(), sign_in);
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // Leak the manager/auth handles' server task intentionally: the process exits with the
    // test binary; shutdown cleanliness is covered by the serve tests.
    (format!("http://{HOST}:{port}"), session)
}

fn client(port_of_base: &str) -> reqwest::Client {
    let addr: SocketAddr = format!("127.0.0.1:{}", port_of_base.rsplit(':').next().unwrap())
        .parse()
        .unwrap();
    reqwest::Client::builder()
        .resolve(HOST, addr)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .pool_idle_timeout(Duration::from_millis(300))
        .build()
        .unwrap()
}

fn summarize(label: &str, mut ms: Vec<f64>) -> f64 {
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = ms.len();
    let p50 = ms[n / 2];
    let p99 = ms[((n as f64 * 0.99) as usize).min(n - 1)];
    let max = ms[n - 1];
    eprintln!("{label:28} n={n:2} p50={p50:8.1}ms p99={p99:8.1}ms max={max:8.1}ms");
    max
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_dashboard_reads_for_one_student_are_prompt() {
    // Slow-request stage logs are the measurement output (#87); opt in with the env var so
    // the shared test process stays quiet otherwise.
    if std::env::var_os("DASHBOARD_PERF_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("keystone=info")
            .with_writer(std::io::stderr)
            .try_init();
    }
    let dir = tempfile::tempdir().unwrap();
    seed_store(dir.path());
    let (base, session) = start_public(dir.path()).await;
    let http = client(&base);
    let cookie = format!("{SESSION_COOKIE}={session}");
    let endpoints = ["panels", "concepts", "answers"];

    let get = |ep: &'static str| {
        let http = http.clone();
        let cookie = cookie.clone();
        let base = base.clone();
        async move {
            let started = Instant::now();
            let res = http
                .get(format!("{base}/api/students/{STUDENT}/{ep}"))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap();
            let status = res.status();
            let bytes = res.bytes().await.unwrap();
            assert_eq!(status, 200, "{ep}: {}", String::from_utf8_lossy(&bytes));
            (ep, started.elapsed())
        }
    };

    // Warm-up: opens the store and fills the plan caches, as a tab's first load would.
    for ep in endpoints {
        let (_, slow) = get(ep).await;
        eprintln!("warmup {ep:10} {:?}", slow);
    }
    // Solo timings.
    for ep in endpoints {
        let mut ms = Vec::new();
        for _ in 0..3 {
            ms.push(get(ep).await.1.as_secs_f64() * 1e3);
        }
        summarize(&format!("solo {ep}"), ms);
    }

    // The burst: CONCURRENT requests released together.
    let started = Instant::now();
    let mut tasks = Vec::new();
    for i in 0..CONCURRENT {
        tasks.push(tokio::spawn(get(endpoints[i % endpoints.len()])));
    }
    let mut by_endpoint: Vec<(&'static str, f64)> = Vec::new();
    for task in tasks {
        let (ep, elapsed) = task.await.unwrap();
        by_endpoint.push((ep, elapsed.as_secs_f64() * 1e3));
    }
    let wall = started.elapsed();
    eprintln!("concurrent wall for {CONCURRENT}: {wall:?}");
    let mut worst = 0f64;
    for ep in endpoints {
        let ms: Vec<f64> = by_endpoint
            .iter()
            .filter(|(name, _)| *name == ep)
            .map(|(_, ms)| *ms)
            .collect();
        worst = worst.max(summarize(&format!("concurrent {ep}"), ms));
    }
    eprintln!(
        "cores={} worst={worst:.1}ms",
        std::thread::available_parallelism().unwrap()
    );
    // Every burst request must finish well inside the client's 10 s timeout. The bound is
    // calibrated for a debug build on a 2-core machine (measured worst ≈1 s there, ≈0.6 s
    // on 12 cores; 4 s leaves several× headroom for a loaded CI runner). Before the fix
    // (per-concept subject-start scans in the panels evaluate loop) the same burst took
    // tens of seconds in this profile, so a regression to seconds-scale reads fails here
    // long before the timeout.
    assert!(
        worst < 4000.0,
        "a concurrent dashboard read took {worst:.0}ms (bound 4000ms)"
    );
}
