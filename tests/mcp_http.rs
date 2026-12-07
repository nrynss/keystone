//! T3.2: MCP over streamable HTTP, one URL per student, driven by rmcp's streamable-HTTP client
//! against `keystone::serve` in process (and once against the real binary, for SIGTERM and the
//! log).

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use keystone::dashboard::json::rows;
use keystone::mcp::http::{HttpOptions, store_id};
use keystone::queries;
use keystone::schema;
use keystone::serve::{self, HttpConfig, HttpServer};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{Peer, RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use serde_json::{Value as Json, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

// Helpers -----------------------------------------------------------------------------------------

async fn start(dir: &Path) -> HttpServer {
    start_with(dir, |_| {}).await
}

async fn start_with(dir: &Path, f: impl FnOnce(&mut HttpConfig)) -> HttpServer {
    let mut cfg = HttpConfig::new(dir);
    cfg.addr = "127.0.0.1:0".parse().unwrap();
    f(&mut cfg);
    serve::start(cfg).await.unwrap()
}

type Client = RunningService<RoleClient, ()>;

async fn try_connect(url: &str) -> Result<Client, String> {
    let transport = StreamableHttpClientTransport::from_uri(url.to_string());
    tokio::time::timeout(Duration::from_secs(30), ().serve(transport))
        .await
        .expect("initialize timed out")
        .map_err(|e| e.to_string())
}

async fn connect(url: &str) -> Client {
    try_connect(url)
        .await
        .unwrap_or_else(|e| panic!("{url}: {e}"))
}

async fn call_raw(peer: &Peer<RoleClient>, name: &str, args: Json) -> CallToolResult {
    let args = args.as_object().unwrap().clone();
    tokio::time::timeout(
        Duration::from_secs(60),
        peer.call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(args)),
    )
    .await
    .expect("tool call timed out")
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

async fn ok(peer: &Peer<RoleClient>, name: &str, args: Json) -> Json {
    let r = call_raw(peer, name, args).await;
    let v = r.structured_content.clone().expect("structured content");
    assert_eq!(r.is_error, Some(false), "{name}: {v}");
    v
}

/// One raw HTTP/1.1 request (so the test controls `Host` and `Origin`); returns the status and
/// the whole response text.
async fn raw(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!(
        "Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    tcp.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), tcp.read_to_end(&mut out))
        .await
        .expect("response timed out")
        .unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("no status in {text:?}"));
    (status, text)
}

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"raw","version":"0"}}}"#;

/// The `{"code"}` of a JSON refusal.
fn code(text: &str) -> String {
    let body = &text[text.find("\r\n\r\n").unwrap() + 4..];
    let v: Json = serde_json::from_str(body).unwrap_or_else(|_| panic!("not JSON: {text}"));
    v["code"].as_str().unwrap().to_string()
}

fn header<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.split("\r\n").find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// Opens a store file after the server has released it.
fn read_store(path: &Path) -> (String, Vec<Json>, Vec<Json>) {
    let (db, meta) = schema::open_read_only(path).unwrap();
    let mut conn = db.connect().unwrap();
    let answers = rows(
        &queries::LIST_ANSWERS
            .run(&mut conn, Default::default())
            .unwrap(),
    );
    let concepts = rows(
        &queries::LIST_CONCEPTS
            .run(&mut conn, Default::default())
            .unwrap(),
    );
    (meta.timezone, answers, concepts)
}

fn rl_files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".rl"))
        .collect();
    v.sort();
    v
}

/// A small study session: a material, a concept, a question, a right answer, then next and
/// progress. Every id is prefixed by `tag`, so the stores can be told apart.
async fn study(peer: &Peer<RoleClient>, tag: &str) -> (Json, Json) {
    ok(
        peer,
        "add_material",
        json!({"id": format!("{tag}-m"), "title": tag}),
    )
    .await;
    ok(
        peer,
        "add_concepts",
        json!({"concepts": [{"id": format!("{tag}-c"), "name": tag, "materials": [format!("{tag}-m")]}]}),
    )
    .await;
    ok(
        peer,
        "add_questions",
        json!({"questions": [{"kind": "numeric", "id": format!("{tag}-q"),
            "concept_id": format!("{tag}-c"), "prompt": "2 + 2", "value": 4}]}),
    )
    .await;
    let answer = ok(
        peer,
        "submit_answer",
        json!({"question_id": format!("{tag}-q"), "answer": "4"}),
    )
    .await;
    assert_eq!(answer["correct"], true);
    let next = ok(peer, "next_to_study", json!({})).await;
    let progress = ok(peer, "progress", json!({})).await;
    assert_eq!(progress["answers"]["total"], 1, "{progress}");
    // Recall over HTTP finds only this student's concept.
    let recalled = ok(peer, "recall", json!({"text": tag})).await;
    let found: Vec<&str> = recalled["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["concept_id"].as_str().unwrap())
        .collect();
    assert_eq!(found, [format!("{tag}-c")], "{recalled}");
    (answer, next)
}

// Done when ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_students_at_once_over_http_each_land_in_their_own_store() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let port = server.addr().port();
    let ann = connect(&server.mcp_url("ann")).await;
    // An identity that is not a store id is mapped (slug plus hash); its zone is in the URL.
    let bob_id = store_id("Bob Smith").unwrap();
    assert!(bob_id.starts_with("bob-smith-"), "{bob_id}");
    let bob = connect(&format!(
        "{}?tz=Asia/Kolkata",
        server.mcp_url("Bob%20Smith")
    ))
    .await;
    assert_eq!(ann.list_all_tools().await.unwrap().len(), 12);

    let ((ann_answer, ann_next), (bob_answer, bob_next)) =
        tokio::join!(study(ann.peer(), "ann"), study(bob.peer(), "bob"));
    // Each student sees only their own concept, and the links name their store on this port.
    assert_eq!(ann_next["items"][0]["concept_id"], "ann-c", "{ann_next}");
    assert_eq!(bob_next["items"][0]["concept_id"], "bob-c", "{bob_next}");
    assert_eq!(
        ann_answer["links"]["answers"],
        format!("http://127.0.0.1:{port}/api/students/ann/answers")
    );
    assert_eq!(
        bob_answer["links"]["answers"],
        format!("http://127.0.0.1:{port}/api/students/{bob_id}/answers")
    );
    // The dashboard on the same port serves both.
    let (status, text) = raw(port, "GET", "/api/students", &[], "").await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("\"ann\"") && text.contains(&bob_id), "{text}");

    ann.cancel().await.unwrap();
    bob.cancel().await.unwrap();
    server.shutdown().await.unwrap();

    assert_eq!(rl_files(dir.path()), {
        let mut v = vec!["ann.rl".to_string(), format!("{bob_id}.rl")];
        v.sort();
        v
    });
    let (ann_tz, ann_answers, ann_concepts) = read_store(&dir.path().join("ann.rl"));
    let (bob_tz, bob_answers, bob_concepts) = read_store(&dir.path().join(format!("{bob_id}.rl")));
    assert_eq!(ann_tz, "UTC", "the server default");
    assert_eq!(bob_tz, "Asia/Kolkata", "the zone from the URL");
    assert_eq!(ann_answers.len(), 1);
    assert_eq!(bob_answers.len(), 1);
    assert_eq!(ann_answers[0]["question_id"], "ann-q");
    assert_eq!(bob_answers[0]["question_id"], "bob-q");
    assert_eq!(ann_answers[0]["id"], ann_answer["answer_id"]);
    assert_eq!(bob_answers[0]["id"], bob_answer["answer_id"]);
    let ids = |c: &[Json]| c.iter().map(|c| c["id"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&ann_concepts), vec![json!("ann-c")]);
    assert_eq!(ids(&bob_concepts), vec![json!("bob-c")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_zone_only_matters_when_it_creates_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_with(dir.path(), |c| c.timezone = "Europe/Berlin".into()).await;
    let first = connect(&format!("{}?tz=America/New_York", server.mcp_url("cy"))).await;
    ok(first.peer(), "progress", json!({})).await;
    // A later contact naming another zone does not change the stored one.
    let later = connect(&format!("{}?tz=Asia/Tokyo", server.mcp_url("cy"))).await;
    ok(later.peer(), "progress", json!({})).await;
    // No zone: the server default.
    let dee = connect(&server.mcp_url("dee")).await;
    ok(dee.peer(), "progress", json!({})).await;
    first.cancel().await.unwrap();
    later.cancel().await.unwrap();
    dee.cancel().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(read_store(&dir.path().join("cy.rl")).0, "America/New_York");
    assert_eq!(read_store(&dir.path().join("dee.rl")).0, "Europe/Berlin");
}

// Writes ------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn parallel_writes_on_one_student_from_two_sessions_never_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let a = connect(&server.mcp_url("ann")).await;
    let b = connect(&server.mcp_url("ann")).await;
    ok(
        a.peer(),
        "add_concepts",
        json!({"concepts": [{"id": "base", "name": "Base"}]}),
    )
    .await;
    const N: usize = 25;
    let questions: Vec<Json> = (0..2 * N)
        .map(|i| json!({"kind": "numeric", "id": format!("q{i}"), "concept_id": "base", "prompt": "p", "value": i}))
        .collect();
    ok(b.peer(), "add_questions", json!({"questions": questions})).await;

    // Per session: N materials, N concepts and N answers, all at once, both sessions together.
    let mut tasks = Vec::new();
    for (s, client) in [("a", &a), ("b", &b)] {
        for i in 0..N {
            let calls = [
                (
                    "add_material",
                    json!({"id": format!("m{s}{i}"), "title": "M"}),
                ),
                (
                    "add_concepts",
                    json!({"concepts": [{"id": format!("c{s}{i}"), "name": "C", "prerequisites": ["base"]}]}),
                ),
                (
                    "submit_answer",
                    json!({"question_id": format!("q{}", if s == "a" { i } else { N + i }), "answer": "0"}),
                ),
            ];
            for (name, args) in calls {
                let peer = client.peer().clone();
                tasks.push(tokio::spawn(async move {
                    (name, call_raw(&peer, name, args).await)
                }));
            }
        }
    }
    assert_eq!(tasks.len(), 2 * 3 * N);
    let mut conflicts = 0;
    for t in tasks {
        let (name, r) = t.await.unwrap();
        let v = r.structured_content.clone().unwrap();
        if v["code"] == "conflict" {
            conflicts += 1;
        }
        assert_eq!(r.is_error, Some(false), "{name}: {v}");
    }
    assert_eq!(conflicts, 0);
    let p = ok(a.peer(), "progress", json!({})).await;
    assert_eq!(p["concepts"]["total"], 1 + 2 * N);
    assert_eq!(p["answers"]["total"], 2 * N);
    // Both sessions wrote through the one lock map: one entry, for ann.
    assert_eq!(server.tools().writers().len(), 1);
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_students_over_http_share_one_bounded_lock_map() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_with(dir.path(), |c| c.capacity = 4).await;
    let mut clients = Vec::new();
    for i in 0..12 {
        let c = connect(&server.mcp_url(&format!("s{i}"))).await;
        ok(c.peer(), "add_material", json!({"id": "m", "title": "M"})).await;
        clients.push(c);
    }
    // One idle entry per student who wrote; nothing held once the calls returned.
    assert_eq!(server.tools().writers().len(), 12);
    // The store cache stayed near its capacity while 12 students were served.
    assert!(
        server.manager().cached() <= 4 + 1,
        "{}",
        server.manager().cached()
    );
    // Past the prune threshold the map forgets idle entries instead of growing.
    let w = server.tools().writers();
    for i in 0..3 * keystone::mcp::tools::WriterLocks::PRUNE_AT {
        drop(w.lock(&format!("x{i}")).await);
    }
    assert!(
        w.len() <= keystone::mcp::tools::WriterLocks::PRUNE_AT,
        "{}",
        w.len()
    );
    for c in clients {
        c.cancel().await.unwrap();
    }
    server.shutdown().await.unwrap();
}

// Refusals ----------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_student_id_zone_or_query_is_refused_before_anything_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let port = server.addr().port();
    let long = format!("/students/{}/mcp", "a".repeat(129));
    for (path, want) in [
        ("/students/a%00b/mcp", "bad_student_id"),
        ("/students/a%0Ab/mcp", "bad_student_id"),
        ("/students/%FF%FE/mcp", "bad_student_id"),
        (long.as_str(), "bad_student_id"),
        ("/students/ann/mcp?tz=Mars/Olympus_Mons", "bad_timezone"),
        ("/students/ann/mcp?tz=", "bad_timezone"),
        ("/students/ann/mcp?tz=Asia/Kolkata%0A", "bad_timezone"),
        // jiff knows these (any case, its own aliases); Relate, and so store creation, does not.
        ("/students/kol/mcp?tz=asia/kolkata", "bad_timezone"),
        ("/students/kol/mcp?tz=posixrules", "bad_timezone"),
        ("/students/kol/mcp?tz=Factory", "bad_timezone"),
        ("/students/ann/mcp?timezone=UTC", "bad_query"),
        ("/students/ann/mcp?tz=UTC&tz=UTC", "bad_query"),
        ("/students/ann/mcp?tz=%ZZ", "bad_query"),
    ] {
        let (status, text) = raw(port, "POST", path, &[], INIT).await;
        assert_eq!(status, 400, "{path}: {text}");
        assert_eq!(code(&text), want, "{path}");
    }
    // A real client gets an error too.
    let bad = format!("{}?tz=Not/AZone", server.mcp_url("ann"));
    assert!(try_connect(&bad).await.is_err());
    assert!(
        rl_files(dir.path()).is_empty(),
        "{:?}",
        rl_files(dir.path())
    );
    // A valid zone: the handshake succeeds, and nothing is created until a tool runs.
    let (status, text) = raw(port, "POST", "/students/ann/mcp?tz=Asia/Kolkata", &[], INIT).await;
    assert_eq!(status, 200, "{text}");
    assert!(rl_files(dir.path()).is_empty());
    // The dashboard lists nobody: no half-made store for it to complete in another zone.
    let (status, text) = raw(port, "GET", "/api/students", &[], "").await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#"{"students":[]}"#), "{text}");
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_literal_plus_in_the_zone_survives() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let raw_plus = connect(&format!("{}?tz=Etc/GMT+5", server.mcp_url("ann"))).await;
    ok(raw_plus.peer(), "progress", json!({})).await;
    let encoded = connect(&format!("{}?tz=Etc/GMT%2B3", server.mcp_url("bob"))).await;
    ok(encoded.peer(), "progress", json!({})).await;
    raw_plus.cancel().await.unwrap();
    encoded.cancel().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(read_store(&dir.path().join("ann.rl")).0, "Etc/GMT+5");
    assert_eq!(read_store(&dir.path().join("bob.rl")).0, "Etc/GMT+3");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_calls_racing_with_different_zones_make_one_store_in_one_of_them() {
    for round in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let server = start(dir.path()).await;
        let zones = [
            "Asia/Tokyo",
            "Europe/Paris",
            "America/Chicago",
            "Asia/Kolkata",
        ];
        let mut clients = Vec::new();
        for z in zones {
            clients.push(connect(&format!("{}?tz={z}", server.mcp_url("ann"))).await);
        }
        let calls: Vec<_> = clients
            .iter()
            .map(|c| {
                let peer = c.peer().clone();
                tokio::spawn(async move {
                    ok(&peer, "add_material", json!({"id": "m", "title": "M"})).await
                })
            })
            .collect();
        for c in calls {
            c.await.unwrap();
        }
        for c in clients {
            c.cancel().await.unwrap();
        }
        server.shutdown().await.unwrap();
        assert_eq!(
            rl_files(dir.path()),
            vec!["ann.rl".to_string()],
            "round {round}"
        );
        let (tz, _, _) = read_store(&dir.path().join("ann.rl"));
        assert!(zones.contains(&tz.as_str()), "round {round}: {tz}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_host_or_origin_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let port = server.addr().port();
    let p = "/students/ann/mcp";
    let evil_host = format!("evil.example:{port}");
    let other_port = format!("http://127.0.0.1:{}", port.wrapping_add(1).max(1));
    let refused: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![("Host", "evil.example")], "forbidden_host"),
        (vec![("Host", evil_host.as_str())], "forbidden_host"),
        (vec![("Host", "127.0.0.1:notaport")], "forbidden_host"),
        (vec![("Origin", "http://evil.example")], "forbidden_origin"),
        (vec![("Origin", other_port.as_str())], "forbidden_origin"),
        (vec![("Origin", "null")], "forbidden_origin"),
    ];
    for (headers, want) in refused {
        let (status, text) = raw(port, "POST", p, &headers, INIT).await;
        assert_eq!(status, 403, "{headers:?}: {text}");
        assert_eq!(code(&text), want, "{headers:?}");
    }
    // This server's own origin, and no origin at all (every non-browser client), pass.
    let own = format!("http://127.0.0.1:{port}");
    let own_localhost = format!("http://localhost:{port}");
    for headers in [
        vec![("Origin", own.as_str())],
        vec![("Origin", own_localhost.as_str())],
        vec![],
    ] {
        let (status, text) = raw(port, "POST", p, &headers, INIT).await;
        assert_eq!(status, 200, "{headers:?}: {text}");
        assert!(header(&text, "mcp-session-id").is_some(), "{text}");
    }
    assert!(rl_files(dir.path()).is_empty());
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_stays_with_the_student_it_started_with() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let port = server.addr().port();
    let (status, text) = raw(port, "POST", "/students/ann/mcp", &[], INIT).await;
    assert_eq!(status, 200, "{text}");
    let session = header(&text, "mcp-session-id").unwrap().to_string();
    let with_session = [("Mcp-Session-Id", session.as_str())];
    let (status, text) = raw(
        port,
        "POST",
        "/students/ann/mcp",
        &with_session,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert_eq!(status, 202, "{text}");
    let progress = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"progress","arguments":{}}}"#;
    let (status, text) = raw(port, "POST", "/students/ann/mcp", &with_session, progress).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""isError":false"#), "{text}");
    // The same session through another student's URL is refused, and bob gets no store.
    let (status, text) = raw(port, "POST", "/students/bob/mcp", &with_session, progress).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""isError":true"#), "{text}");
    assert!(text.contains("belongs to another student"), "{text}");
    assert_eq!(rl_files(dir.path()), vec!["ann.rl".to_string()]);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let server = start_with(dir.path(), |c| {
        c.http = HttpOptions {
            max_sessions: 2,
            ..HttpOptions::default()
        }
    })
    .await;
    let port = server.addr().port();
    let one = connect(&server.mcp_url("ann")).await;
    let two = connect(&server.mcp_url("bob")).await;
    assert_eq!(server.mcp().sessions().await, 2);
    let (status, text) = raw(port, "POST", "/students/cy/mcp", &[], INIT).await;
    assert_eq!(status, 503, "{text}");
    assert_eq!(code(&text), "too_many_sessions");
    assert!(header(&text, "retry-after").is_some(), "{text}");
    assert!(try_connect(&server.mcp_url("cy")).await.is_err());
    // Requests on open sessions still work.
    ok(one.peer(), "progress", json!({})).await;
    // A session that ends frees its place.
    one.cancel().await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while server.mcp().sessions().await >= 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the closed session was not removed");
    let three = connect(&server.mcp_url("cy")).await;
    ok(three.peer(), "progress", json!({})).await;
    two.cancel().await.unwrap();
    three.cancel().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_session_cap_holds_under_concurrent_initializes_and_idle_sessions_expire() {
    const MAX: usize = 10;
    let dir = tempfile::tempdir().unwrap();
    let server = start_with(dir.path(), |c| {
        c.http = HttpOptions {
            max_sessions: MAX,
            session_idle: Duration::from_millis(800),
        }
    })
    .await;
    let port = server.addr().port();
    let tasks: Vec<_> = (0..120)
        .map(|i| {
            tokio::spawn(async move {
                raw(port, "POST", &format!("/students/s{i}/mcp"), &[], INIT).await
            })
        })
        .collect();
    let (mut opened, mut refused) = (0, 0);
    for t in tasks {
        let (status, text) = t.await.unwrap();
        match status {
            200 => opened += 1,
            503 => {
                assert_eq!(code(&text), "too_many_sessions");
                refused += 1;
            }
            other => panic!("{other}: {text}"),
        }
    }
    assert!(
        opened <= MAX,
        "{opened} sessions opened past a cap of {MAX}"
    );
    assert_eq!(opened + refused, 120);
    assert!(server.mcp().sessions().await <= MAX);
    // Idle sessions expire and give their places back.
    tokio::time::timeout(Duration::from_secs(20), async {
        while server.mcp().sessions().await > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("idle sessions were not released");
    let (status, text) = raw(port, "POST", "/students/late/mcp", &[], INIT).await;
    assert_eq!(status, 200, "{text}");
    server.shutdown().await.unwrap();
}

// Shutdown ----------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_event_stream_or_a_stuck_upload_does_not_delay_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let port = server.addr().port();
    // A session with its standalone GET event stream open.
    let (status, text) = raw(port, "POST", "/students/ann/mcp", &[], INIT).await;
    assert_eq!(status, 200, "{text}");
    let session = header(&text, "mcp-session-id").unwrap().to_string();
    let (status, _) = raw(
        port,
        "POST",
        "/students/ann/mcp",
        &[("Mcp-Session-Id", session.as_str())],
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert_eq!(status, 202);
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream
        .write_all(
            format!(
                "GET /students/ann/mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                 Accept: text/event-stream\r\nMcp-Session-Id: {session}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut head = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut head))
        .await
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&head[..n]).starts_with("HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&head[..n])
    );
    // A POST that promises 1000 bytes and sends 10.
    let mut stuck = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stuck
        .write_all(
            format!(
                "POST /students/bob/mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                 Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
                 Content-Length: 1000\r\n\r\n{{\"jsonrpc\""
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let began = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(30), server.shutdown())
        .await
        .expect("shutdown hung")
        .unwrap();
    let took = began.elapsed();
    eprintln!("shutdown with an open GET stream and a stuck POST took {took:?}");
    assert!(took < Duration::from_secs(3), "shutdown took {took:?}");
    // Both connections were ended by the server.
    for tcp in [&mut stream, &mut stuck] {
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), tcp.read_to_end(&mut rest))
            .await
            .expect("a connection stayed open after shutdown")
            .unwrap();
    }
    assert!(rl_files(dir.path()).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_lets_calls_in_flight_finish_and_their_answers_persist() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let ann = connect(&server.mcp_url("ann")).await;
    ok(
        ann.peer(),
        "add_concepts",
        json!({"concepts": [{"id": "base", "name": "Base"}]}),
    )
    .await;
    const N: usize = 10;
    let questions: Vec<Json> = (0..N)
        .map(|i| json!({"kind": "numeric", "id": format!("q{i}"), "concept_id": "base", "prompt": "p", "value": i}))
        .collect();
    ok(ann.peer(), "add_questions", json!({"questions": questions})).await;

    // Hold ann's writer lock so the answers are queued, in flight, when shutdown starts.
    let held = server.tools().writers().lock("ann").await;
    let calls: Vec<_> = (0..N)
        .map(|i| {
            let peer = ann.peer().clone();
            tokio::spawn(async move {
                call_raw(
                    &peer,
                    "submit_answer",
                    json!({"question_id": format!("q{i}"), "answer": i.to_string()}),
                )
                .await
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        calls.iter().all(|c| !c.is_finished()),
        "the answers did not wait"
    );
    let tools = server.tools().clone();
    let shutdown = tokio::spawn(server.shutdown());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !shutdown.is_finished(),
        "shutdown did not wait for the calls in flight"
    );
    // A call that starts now is refused.
    let late = call_raw(ann.peer(), "progress", json!({})).await;
    assert_eq!(late.is_error, Some(true));
    assert_eq!(late.structured_content.unwrap()["code"], "shutting_down");
    drop(held);
    for c in calls {
        let r = c.await.unwrap();
        assert_eq!(r.is_error, Some(false), "{:?}", r.structured_content);
        assert_eq!(r.structured_content.unwrap()["correct"], true);
    }
    tokio::time::timeout(Duration::from_secs(30), shutdown)
        .await
        .expect("shutdown hung")
        .unwrap()
        .unwrap();
    drop(tools);
    let _ = ann.cancel().await;
    // The stores were checkpointed and released: the file opens and holds every answer.
    let (_, answers, _) = read_store(&dir.path().join("ann.rl"));
    assert_eq!(answers.len(), N);
}

// The binary --------------------------------------------------------------------------------------

/// Everything the server wrote to stderr so far.
#[derive(Clone, Default)]
struct Stderr(Arc<Mutex<String>>);

impl Stderr {
    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }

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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_binary_serves_http_logs_no_keys_and_stops_cleanly_on_sigterm() {
    const KEY: &str = "kx9-http-key";
    const NUM: f64 = 8765.4321;
    let dir = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
        .args([
            "serve",
            "--http",
            "--addr",
            "127.0.0.1:0",
            "--embedder",
            "hash",
            "--data",
        ])
        .arg(dir.path())
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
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
    let text = log.wait_for("MCP on http://127.0.0.1:").await;
    let rest = text.split("MCP on http://127.0.0.1:").nth(1).unwrap();
    let port: u16 = rest[..rest.find('/').unwrap()].parse().unwrap();

    let c = connect(&format!("http://127.0.0.1:{port}/students/ann/mcp")).await;
    let p = c.peer();
    ok(
        p,
        "add_concepts",
        json!({"concepts": [{"id": "f", "name": "F"}]}),
    )
    .await;
    ok(
        p,
        "add_questions",
        json!({"questions": [
            {"kind": "mcq", "id": "q1", "concept_id": "f", "prompt": "?",
             "choices": [{"id": "a", "text": "A"}, {"id": KEY, "text": "B"}], "correct_choice": KEY},
            {"kind": "numeric", "id": "q2", "concept_id": "f", "prompt": "?", "value": NUM},
        ]}),
    )
    .await;
    let a = ok(
        p,
        "submit_answer",
        json!({"question_id": "q1", "answer": KEY}),
    )
    .await;
    assert_eq!(a["key"]["correct_choice"], KEY);
    ok(
        p,
        "submit_answer",
        json!({"question_id": "q2", "answer": "1"}),
    )
    .await;

    let pid = child.id().unwrap();
    let status = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("the server did not exit")
        .unwrap();
    assert!(exit.success(), "{exit:?}");
    let _ = c.cancel().await;
    let text = log.wait_for("stores checkpointed and closed").await;
    assert!(text.contains("signal received"), "{text}");
    for key in [KEY.to_string(), NUM.to_string()] {
        assert!(!text.contains(&key), "{key} in the log:\n{text}");
    }
    let (_, answers, _) = read_store(&dir.path().join("ann.rl"));
    assert_eq!(answers.len(), 2);
}

#[test]
fn the_binary_refuses_a_non_loopback_address_and_conflicting_flags() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_keystone"))
            .args(["serve", "--data"])
            .arg(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    for (args, want) in [
        (
            &["--http", "--addr", "0.0.0.0:0"][..],
            "not a loopback address",
        ),
        (&["--http", "--stdio", "--student", "ann"][..], "conflict"),
        (
            &["--http", "--student", "ann"][..],
            "under --http the student is in",
        ),
        (
            &["--http", "--timezone", "Mars/Base", "--addr", "127.0.0.1:0"][..],
            "unknown time zone",
        ),
        (
            &[
                "--http",
                "--timezone",
                "asia/kolkata",
                "--addr",
                "127.0.0.1:0",
            ][..],
            "unknown time zone",
        ),
        (
            &[
                "--http",
                "--timezone",
                "posixrules",
                "--addr",
                "127.0.0.1:0",
            ][..],
            "unknown time zone",
        ),
        (&["--timezone", "UTC"][..], "for --http only"),
        (
            &["--http", "--max-sessions", "0", "--addr", "127.0.0.1:0"][..],
            "--max-sessions must be at least 1",
        ),
        // Loopback, but not a name the Host allowlist accepts: every request would be refused.
        (
            &["--http", "--addr", "127.0.0.2:0"][..],
            "listen on 127.0.0.1 or [::1]",
        ),
        (
            &["--addr", "127.0.0.2:0"][..],
            "listen on 127.0.0.1 or [::1]",
        ),
        (
            &["--stdio", "--student", "ann", "--addr", "127.0.0.2:0"][..],
            "listen on 127.0.0.1 or [::1]",
        ),
    ] {
        let out = run(args);
        assert!(!out.status.success(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(want), "{args:?}: {err}");
    }
    assert!(rl_files(dir.path()).is_empty());
}
