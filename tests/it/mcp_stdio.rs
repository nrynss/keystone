//! T3.1 "done when": an MCP client drives the real `keystone serve --stdio` binary over its
//! stdin/stdout (add, answer, next), the dashboard beside it streams the change, and the answers
//! are in the `.rl` file after the process has shut down.

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use keystone::dashboard::json::rows;
use keystone::queries::{self, params, s};
use keystone::schema;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{Peer, RoleClient};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value as Json, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// Distinctive answer keys, so a scan of the server's stderr can spot them.
const MCQ_KEY: &str = "kx7-right";
const NUM_KEY: f64 = 9876.54321;

/// A child that hangs fails the test instead of the run.
trait Bounded: Future + Sized {
    async fn bounded(self) -> Self::Output {
        tokio::time::timeout(Duration::from_secs(30), self)
            .await
            .expect("command did not finish within 30 s")
    }
}

impl<F: Future> Bounded for F {}

/// Everything the server wrote to stderr so far.
#[derive(Clone, Default)]
struct Stderr(Arc<Mutex<String>>);

impl Stderr {
    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }

    /// Waits (bounded) for a line containing `needle`; returns the whole log.
    async fn wait_for(&self, needle: &str) -> String {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let t = self.text();
                if t.contains(needle) {
                    return t;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no `{needle}` on stderr:\n{}", self.text()))
    }
}

struct Server {
    client: rmcp::service::RunningService<RoleClient, ()>,
    stderr: Stderr,
    pid: u32,
}

async fn spawn(data: &std::path::Path, extra: &[&str]) -> Server {
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_keystone"));
    cmd.args(["serve", "--stdio", "--student", "ann", "--data"])
        .arg(data)
        .args(["--embedder", "hash"])
        .args(extra)
        // The default log level: what a user would see.
        .env_remove("RUST_LOG");
    if !extra.contains(&"--no-dashboard") {
        cmd.args(["--addr", "127.0.0.1:0"]);
    }
    let (transport, stderr) = TokioChildProcess::builder(cmd)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = transport.id().unwrap();
    let log = Stderr::default();
    let sink = log.clone();
    let mut lines = BufReader::new(stderr.unwrap()).lines();
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let mut s = sink.0.lock().unwrap();
            s.push_str(&line);
            s.push('\n');
        }
    });
    let client = tokio::time::timeout(Duration::from_secs(30), ().serve(transport))
        .await
        .expect("initialize timed out")
        .expect("initialize failed");
    Server {
        client,
        stderr: log,
        pid,
    }
}

async fn call(peer: &Peer<RoleClient>, name: &str, args: Json) -> Json {
    let r: CallToolResult = tokio::time::timeout(
        Duration::from_secs(30),
        peer.call_tool(
            CallToolRequestParams::new(name.to_string())
                .with_arguments(args.as_object().unwrap().clone()),
        ),
    )
    .await
    .expect("tool call timed out")
    .unwrap();
    let v = r.structured_content.expect("structured content");
    assert_eq!(r.is_error, Some(false), "{name}: {v}");
    v
}

/// The dashboard's port, from its startup log line.
fn dashboard_port(log: &str) -> u16 {
    let rest = log
        .split("dashboard on http://127.0.0.1:")
        .nth(1)
        .expect("no dashboard line");
    rest[..rest.find('/').unwrap()].parse().unwrap()
}

async fn http_get(port: u16, path: &str) -> String {
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    tcp.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), tcp.read_to_end(&mut out))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

/// Opens the student's SSE stream and waits for `: ready`.
async fn open_events(port: u16) -> TcpStream {
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req = format!("GET /api/students/ann/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    tcp.write_all(req.as_bytes()).await.unwrap();
    read_until(&mut tcp, ": ready\n\n").await;
    tcp
}

async fn read_until(tcp: &mut TcpStream, needle: &str) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let n = tcp.read(&mut chunk).await.unwrap();
            assert!(n > 0, "stream ended before `{needle}`");
            buf.extend_from_slice(&chunk[..n]);
            if String::from_utf8_lossy(&buf).contains(needle) {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no `{needle}` in {}", String::from_utf8_lossy(&buf)));
    String::from_utf8_lossy(&buf).into_owned()
}

/// Reads the store directly, after the server has released it.
fn read_store(path: &std::path::Path) -> (Vec<Json>, Vec<Json>) {
    let (db, _) = schema::open_read_only(path).unwrap();
    let mut conn = db.connect().unwrap();
    let answers = rows(
        &queries::LIST_ANSWERS
            .run(&mut conn, Default::default())
            .unwrap(),
    );
    let history = rows(
        &queries::CONCEPT_HISTORY
            .run(&mut conn, params([("id", s("fractions"))]))
            .unwrap(),
    );
    (answers, history)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_drives_add_answer_next_over_stdio_and_answers_persist_after_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let server = spawn(dir.path(), &[]).await;
    let log = server.stderr.wait_for("MCP server ready on stdio").await;
    let port = dashboard_port(&log);
    let c = &server.client;

    let tools = c.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 14);

    // Add.
    call(
        c,
        "add_material",
        json!({"id": "ch1", "title": "Chapter 1"}),
    )
    .await;
    let added = call(
        c,
        "add_concepts",
        json!({"concepts": [
            {"id": "fractions", "name": "Fractions", "description": "Parts of a whole", "materials": ["ch1"]},
            {"id": "ratios", "name": "Ratios", "prerequisites": ["fractions"]},
        ]}),
    )
    .await;
    assert_eq!(added["embedding"], "queued");
    call(
        c,
        "add_questions",
        json!({"questions": [
            {"kind": "mcq", "id": "q1", "concept_id": "fractions", "prompt": "Which is a half?",
             "choices": [{"id": "a", "text": "1/3"}, {"id": MCQ_KEY, "text": "2/4"}], "correct_choice": MCQ_KEY},
            {"kind": "numeric", "id": "q2", "concept_id": "fractions", "prompt": "Type the number",
             "value": NUM_KEY},
        ]}),
    )
    .await;
    let q = call(c, "get_question", json!({"question_id": "q1"})).await;
    assert!(!q.to_string().contains("correct_choice"));

    // The dashboard in the same process streams the answer.
    let mut sse = open_events(port).await;

    // Answer: right, then wrong.
    let right = call(
        c,
        "submit_answer",
        json!({"question_id": "q1", "answer": MCQ_KEY}),
    )
    .await;
    assert_eq!(right["correct"], true);
    assert_eq!(right["key"]["correct_choice"], MCQ_KEY);
    assert_eq!(right["mastery"]["transition"]["to"], "seen");
    let wrong = call(
        c,
        "submit_answer",
        json!({"question_id": "q2", "answer": "0.4"}),
    )
    .await;
    assert_eq!(wrong["correct"], false);
    let frames = read_until(&mut sse, r#""kind":"answer""#).await;
    assert!(frames.contains("event: change"), "{frames}");

    // Next.
    let next = call(c, "next_to_study", json!({})).await;
    assert_eq!(next["items"][0]["concept_id"], "fractions");
    assert_eq!(next["items"][0]["status"], "seen");
    assert!(!next["items"][0]["explanation"].as_str().unwrap().is_empty());
    let why = call(c, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(why["blocking"][0]["id"], "fractions");
    let progress = call(c, "progress", json!({})).await;
    assert_eq!(progress["answers"]["total"], 2);
    // Recall over the real binary (--embedder hash): ratios is a hit, fractions its prerequisite.
    // The vector half may or may not have run yet (the sync is in the background); the keyword
    // half finds ratios either way.
    let recalled = call(c, "recall", json!({"text": "ratios"})).await;
    assert_eq!(recalled["results"][0]["concept_id"], "ratios");
    assert_eq!(recalled["results"][0]["why"], "direct_hit");
    assert_eq!(recalled["results"][1]["concept_id"], "fractions");
    assert_eq!(
        recalled["results"][1]["reason"],
        "prerequisite of Ratios (depth 1)"
    );
    assert!(!recalled.to_string().contains(MCQ_KEY), "{recalled}");

    // The deep links resolve on the running dashboard.
    let page = next["items"][0]["links"]["page"].as_str().unwrap();
    assert_eq!(
        page,
        format!("http://127.0.0.1:{port}/students/ann?concept=fractions")
    );
    let page_res = http_get(port, &page[format!("http://127.0.0.1:{port}").len()..]).await;
    assert!(page_res.starts_with("HTTP/1.1 200"), "{page_res}");
    let api = next["items"][0]["links"]["api"].as_str().unwrap();
    let api_res = http_get(port, &api[format!("http://127.0.0.1:{port}").len()..]).await;
    assert!(api_res.starts_with("HTTP/1.1 200"), "{api_res}");
    assert!(api_res.contains(r#""to":"seen""#), "{api_res}");
    let answers = right["links"]["answers"].as_str().unwrap();
    let answers_res = http_get(port, &answers[format!("http://127.0.0.1:{port}").len()..]).await;
    assert!(answers_res.contains(r#""total":2"#), "{answers_res}");
    // Every result's top-level dashboard_url is the student's dashboard home, and it resolves.
    let dash = right["dashboard_url"].as_str().unwrap();
    assert_eq!(dash, format!("http://127.0.0.1:{port}/students/ann"));
    assert_eq!(next["dashboard_url"], dash);
    let dash_res = http_get(port, &dash[format!("http://127.0.0.1:{port}").len()..]).await;
    assert!(dash_res.starts_with("HTTP/1.1 200"), "{dash_res}");

    // Close stdin; the server shuts down on EOF (not on a signal), ending the SSE stream and
    // checkpointing the store.
    let Server { client, stderr, .. } = server;
    tokio::time::timeout(Duration::from_secs(30), client.cancel())
        .await
        .expect("server did not exit")
        .unwrap();
    let log = stderr.wait_for("store checkpointed and closed").await;
    assert!(!log.contains("signal received"), "{log}");
    assert!(log.contains("MCP session ended"), "{log}");
    // Logs went to stderr through tracing, never to stdout (the client would have choked).
    assert!(log.contains(" INFO "), "{log}");
    // At the default level the log carries no answer key, though both keys went through the
    // server (in add_questions and in the submit_answer results).
    for key in [MCQ_KEY, &NUM_KEY.to_string()] {
        assert!(!log.contains(key), "{key} in the log:\n{log}");
    }
    // A fresh store under --embedder hash is bound to the test embedder, and the log says so.
    assert!(
        log.contains("creating the store with --embedder hash"),
        "{log}"
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut rest = [0u8; 1024];
        while sse.read(&mut rest).await.unwrap_or(0) > 0 {}
    })
    .await
    .expect("SSE stream stayed open after shutdown");

    // Reopen the .rl directly: the answers and the mastery change are there.
    let (answers, history) = read_store(&dir.path().join("ann.rl"));
    assert_eq!(answers.len(), 2, "{answers:?}");
    let by_q = |q: &str| {
        answers
            .iter()
            .find(|a| a["question_id"] == q)
            .unwrap()
            .clone()
    };
    assert_eq!(by_q("q1")["correct"], true);
    assert_eq!(by_q("q1")["verbatim"], MCQ_KEY);
    assert_eq!(by_q("q1")["grader"], "keystone");
    assert_eq!(by_q("q2")["correct"], false);
    assert_eq!(by_q("q1")["id"], right["answer_id"]);
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(history[0]["from"], "not_started");
    assert_eq!(history[0]["to"], "seen");
    assert_eq!(history[0]["evidence"], json!([right["answer_id"]]));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_shuts_down_cleanly_and_the_answer_persists() {
    let dir = tempfile::tempdir().unwrap();
    let server = spawn(dir.path(), &["--no-dashboard"]).await;
    let log = server.stderr.wait_for("MCP server ready on stdio").await;
    assert!(!log.contains("dashboard on"), "{log}");
    let c = &server.client;
    call(
        c,
        "add_concepts",
        json!({"concepts": [{"id": "fractions", "name": "Fractions"}]}),
    )
    .await;
    call(
        c,
        "add_questions",
        json!({"questions": [{"kind": "short_exact", "id": "q1", "concept_id": "fractions",
            "prompt": "Name it", "accepted": ["half"]}]}),
    )
    .await;
    let a = call(
        c,
        "submit_answer",
        json!({"question_id": "q1", "answer": "Half"}),
    )
    .await;
    assert_eq!(a["correct"], true);
    assert!(a.get("links").is_none(), "no dashboard, no links: {a}");
    assert!(
        a.get("dashboard_url").is_none(),
        "no dashboard, no dashboard_url: {a}"
    );

    // Stdin stays open: only the signal stops it.
    let status = std::process::Command::new("kill")
        .args(["-TERM", &server.pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let log = server
        .stderr
        .wait_for("store checkpointed and closed")
        .await;
    assert!(log.contains("signal received"), "{log}");
    let Server { client, .. } = server;
    let _ = tokio::time::timeout(Duration::from_secs(30), client.cancel()).await;

    let (answers, history) = read_store(&dir.path().join("ann.rl"));
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["correct"], true);
    assert_eq!(history.len(), 1);
}

#[tokio::test]
async fn a_bad_student_id_or_a_held_store_fails_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    for (args, want) in [
        (vec!["--student", "../x"], "invalid student id"),
        (vec![], "--stdio needs --student"),
        (
            vec!["--student", "ann", "--embedder", "gpt"],
            "unknown embedder",
        ),
        (
            vec!["--student", "ann", "--addr", "0.0.0.0:0"],
            "not a loopback address",
        ),
        (
            vec![
                "--student",
                "ann",
                "--no-dashboard",
                "--addr",
                "127.0.0.1:0",
            ],
            "--no-dashboard and --addr conflict",
        ),
    ] {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
            .args(["serve", "--stdio", "--data"])
            .arg(dir.path())
            .args(&args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .bounded()
            .await
            .unwrap();
        assert!(!out.status.success(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(want), "{args:?}: {err}");
        assert!(out.stdout.is_empty(), "{args:?} wrote to stdout");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    // A store created for the hash embedder refuses the bge one before any model loads.
    let hash = spawn(dir.path(), &["--no-dashboard"]).await;
    hash.stderr.wait_for("MCP server ready on stdio").await;
    // While it runs, a second server for the same student cannot open the locked store.
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--stdio",
            "--student",
            "ann",
            "--no-dashboard",
            "--data",
        ])
        .arg(dir.path())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .bounded()
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot open student `ann`"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let Server { client, stderr, .. } = hash;
    tokio::time::timeout(Duration::from_secs(30), client.cancel())
        .await
        .unwrap()
        .unwrap();
    stderr.wait_for("store checkpointed and closed").await;
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--stdio",
            "--student",
            "ann",
            "--no-dashboard",
            "--embedder",
            "bge",
            "--data",
        ])
        .arg(dir.path())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .bounded()
        .await
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("embedding contract mismatch"), "{err}");
    assert!(!err.contains("loading the embedding model"), "{err}");
}

/// The one-process rule, from the other side: while a real `serve --stdio` child holds ann's
/// store, a dashboard and the MCP tools of another process (this test, with its own
/// `StoreManager`, as a separate `keystone serve` would have) answer `store_in_use`, not
/// `internal`, and never show the path. Once the child has gone, the same router reads the store.
#[tokio::test]
async fn a_store_held_by_a_stdio_process_is_store_in_use_elsewhere() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use http_body_util::BodyExt;
    use keystone::dashboard::{self, ChangeFeed};
    use keystone::mcp::{Ids, Syncer, Tools};
    use keystone::schema::StoreConfig;
    use keystone::store::StoreManager;
    use tower::ServiceExt as _;

    const IN_USE: &str = "this student's store is open in another Keystone process; \
                          close that session or use its dashboard";

    let dir = tempfile::tempdir().unwrap();
    let held = spawn(dir.path(), &["--no-dashboard"]).await;
    held.stderr.wait_for("MCP server ready on stdio").await;

    let manager = Arc::new(StoreManager::new(dir.path(), 4, StoreConfig::default()).unwrap());
    let feed = ChangeFeed::new();
    let app = dashboard::router(manager.clone(), feed.clone());
    let get = |uri: &'static str| {
        let app = app.clone();
        async move {
            let req = Request::get(uri)
                .header(header::HOST, "127.0.0.1:7878")
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (status, String::from_utf8(bytes.to_vec()).unwrap())
        }
    };
    let path = dir.path().to_string_lossy().into_owned();
    for uri in [
        "/api/students/ann/concepts",
        "/api/students/ann/answers",
        "/api/students/ann/panels",
    ] {
        let (status, body) = get(uri).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}: {body}");
        let body: Json = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body,
            json!({ "code": "store_in_use", "error": IN_USE }),
            "{uri}"
        );
        assert!(!body.to_string().contains(&path), "{uri} shows the path");
    }

    let tools = Tools::new(
        manager.clone(),
        feed,
        Arc::new(|| "2026-12-01T09:00:00Z".to_string()),
        Ids::new("t"),
        None,
        Syncer::disabled(),
    );
    let err = tools.with_store("ann", |_| Ok(())).await.unwrap_err();
    assert_eq!(err.code, "store_in_use");
    assert_eq!(err.message, IN_USE);
    // Nothing failed half-way: the child's file is still there and nothing was cached here.
    assert_eq!(manager.cached(), 0);
    assert_eq!(manager.students().unwrap(), ["ann"]);

    let Server { client, stderr, .. } = held;
    tokio::time::timeout(Duration::from_secs(30), client.cancel())
        .await
        .unwrap()
        .unwrap();
    stderr.wait_for("store checkpointed and closed").await;
    let (status, body) = get("/api/students/ann/concepts").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tools.with_store("ann", |_| Ok(())).await.unwrap();
}

/// Starts the server with stdin piped and held open, but never sends `initialize`.
async fn spawn_without_handshake(data: &std::path::Path) -> (tokio::process::Child, Stderr) {
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args(["serve", "--stdio", "--student", "ann", "--no-dashboard"])
        .args(["--embedder", "hash", "--data"])
        .arg(data)
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let log = Stderr::default();
    let sink = log.clone();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let mut s = sink.0.lock().unwrap();
            s.push_str(&line);
            s.push('\n');
        }
    });
    (child, log)
}

#[cfg(unix)]
#[tokio::test]
async fn sigterm_before_the_handshake_shuts_down_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let (mut child, log) = spawn_without_handshake(dir.path()).await;
    log.wait_for("waiting for the MCP handshake").await;
    // Stdin stays open until the child has exited: only the signal can end it. (Held here,
    // not in `child`: `Child::wait` closes the child's stdin first, and a child still between
    // the signal and its shutdown would then see a closed stdin instead.)
    let stdin = child.stdin.take().unwrap();
    let status = std::process::Command::new("kill")
        .args(["-TERM", &child.id().unwrap().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = child.wait().bounded().await.unwrap();
    drop(stdin);
    let log = log.wait_for("store checkpointed and closed").await;
    assert!(exit.success(), "{exit:?}\n{log}");
    assert!(log.contains("signal received"), "{log}");
    assert!(log.contains("stopped before the MCP handshake"), "{log}");
}

#[tokio::test]
async fn eof_before_initialize_is_a_clean_exit() {
    let dir = tempfile::tempdir().unwrap();
    let (mut child, log) = spawn_without_handshake(dir.path()).await;
    log.wait_for("waiting for the MCP handshake").await;
    drop(child.stdin.take());
    let exit = child.wait().bounded().await.unwrap();
    let log = log.wait_for("store checkpointed and closed").await;
    assert!(exit.success(), "{exit:?}\n{log}");
    assert!(
        log.contains("stdin closed before the MCP handshake"),
        "{log}"
    );
    assert!(!log.contains("ERROR"), "{log}");
}
