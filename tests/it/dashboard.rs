//! T4.1: the read-only dashboard API, the change feed and the embedded page.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use keystone::dashboard::{self, ChangeFeed, ChangeKind, Shutdown};
use keystone::grade::{self, Choice, Key, NewQuestion};
use keystone::graph::{self, NewConcept};
use keystone::schema::{self, StoreConfig};
use keystone::store::StoreManager;
use serde_json::Value as Json;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tower::ServiceExt;

const NOW: &str = "2026-12-01T09:00:00Z";
const SECRET: &str = "SECRET-ANSWER-KEY-42";

struct Fixture {
    dir: tempfile::TempDir,
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    app: Router,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(StoreManager::new(dir.path(), 4, StoreConfig::default()).unwrap());
    manager
        .with_connection("ann", |conn| {
            let concept = |id: &str, name: &str, pre: &[&str]| NewConcept {
                id: id.into(),
                name: name.into(),
                description: format!("About {name}"),
                prerequisites: pre.iter().map(|p| p.to_string()).collect(),
                materials: vec![],
            };
            graph::add_concepts(
                conn,
                &[],
                &[
                    concept("fractions", "Fractions", &[]),
                    concept("ratios", "Ratios", &["fractions"]),
                ],
                NOW,
            )?;
            grade::create_question(
                conn,
                &NewQuestion {
                    id: "q1".into(),
                    concept_id: "fractions".into(),
                    prompt: "What is 1/2 as a decimal?".into(),
                    choices: vec![],
                    key: Key::ShortExact {
                        accepted: vec![SECRET.into()],
                        case_sensitive: false,
                    },
                },
                NOW,
            )?;
            Ok(())
        })
        .unwrap();
    let feed = ChangeFeed::new();
    let app = dashboard::router(manager.clone(), feed.clone());
    Fixture {
        dir,
        manager,
        feed,
        app,
    }
}

async fn get(app: &Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let req = Request::get(uri)
        .header(header::HOST, "127.0.0.1:7878")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = res.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (
        parts.status,
        parts.headers,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

async fn get_json(app: &Router, uri: &str) -> (StatusCode, Json) {
    let (status, headers, body) = get(app, uri).await;
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/json"),
        "{uri}: {headers:?}"
    );
    (status, serde_json::from_str(&body).unwrap())
}

/// Records an answer the way a writer does: `grade::submit_answer`. (Wrong guesses only: the
/// accepted answer is the secret, which must never reach a response.)
fn record_answer(f: &Fixture, id: &str, verbatim: &str, at: &str) {
    f.manager
        .with_connection("ann", |conn| {
            grade::submit_answer(conn, "q1", id, verbatim, at)?;
            Ok(())
        })
        .unwrap();
}

/// Reads SSE frames from a response body.
struct Sse(Body);

impl Sse {
    async fn next_frame(&mut self) -> String {
        let frame = tokio::time::timeout(Duration::from_secs(5), self.0.frame())
            .await
            .expect("no SSE frame within 5 s")
            .expect("stream ended")
            .unwrap();
        String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap()
    }
}

async fn open_events(app: &Router, student: &str) -> Sse {
    let req = Request::get(format!("/api/students/{student}/events"))
        .header(header::HOST, "localhost:7878")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut sse = Sse(res.into_body());
    // The response is flushed with a comment as soon as the subscription exists.
    assert_eq!(sse.next_frame().await, ": ready\n\n");
    sse
}

#[tokio::test]
async fn unknown_and_invalid_students_are_json_errors_and_create_nothing() {
    let f = fixture();
    let before = std::fs::read_dir(f.dir.path()).unwrap().count();
    for uri in [
        "/api/students/nobody/concepts",
        "/api/students/nobody/concepts/x",
        "/api/students/nobody/answers",
        "/api/students/nobody/events",
    ] {
        let (status, body) = get_json(&f.app, uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(body["code"], "not_found");
        assert!(body["error"].is_string());
    }
    for bad in ["Upper", "con", "a.b", "-x", "%2e%2e"] {
        let (status, body) = get_json(&f.app, &format!("/api/students/{bad}/concepts")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(body["code"], "bad_student_id");
    }
    let (status, body) = get_json(&f.app, "/api/students/ann/concepts/missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    let (status, body) = get_json(&f.app, "/api/nothing-here").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    assert_eq!(std::fs::read_dir(f.dir.path()).unwrap().count(), before);
    assert_eq!(f.manager.students().unwrap(), ["ann"]);
}

#[tokio::test]
async fn json_endpoints_read_the_named_queries() {
    let f = fixture();
    let (status, body) = get_json(&f.app, "/api/students").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["students"], serde_json::json!(["ann"]));

    let (status, body) = get_json(&f.app, "/api/students/ann/concepts").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["student"], "ann");
    let ids: Vec<_> = body["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["fractions", "ratios"]);
    assert_eq!(body["concepts"][0]["status"], "not_started");
    assert_eq!(body["concepts"][0]["dependents"], 1);
    assert_eq!(
        body["edges"],
        serde_json::json!([{"from": "ratios", "to": "fractions"}])
    );

    let (status, body) = get_json(&f.app, "/api/students/ann/concepts/ratios").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["concept"]["name"], "Ratios");
    assert_eq!(
        body["concept"]["prerequisites"],
        serde_json::json!(["fractions"])
    );
    assert_eq!(body["prerequisites"][0]["id"], "fractions");
    assert_eq!(body["history"], serde_json::json!([]));
    let (_, body) = get_json(&f.app, "/api/students/ann/concepts/fractions").await;
    assert_eq!(body["dependents"][0]["id"], "ratios");
    assert_eq!(body["concept"]["questions"], 1);
    // Timestamps are ISO strings, not Rust debug output.
    assert!(
        body["concept"]["last_correct_at"].is_null(),
        "{}",
        body["concept"]
    );
}

#[tokio::test]
async fn answer_keys_are_never_in_any_response() {
    let f = fixture();
    const NUMERIC_VAL: f64 = 9876.5432;
    const NUMERIC_TOL: f64 = 0.0019;
    const MCQ_SECRET: &str = "opt-secret-mcq";
    const FT_SECRET: &str = "SECRET-RUBRIC-PHRASE-99";

    f.manager
        .with_connection("ann", |conn| {
            grade::create_question(
                conn,
                &NewQuestion {
                    id: "q-mcq".into(),
                    concept_id: "fractions".into(),
                    prompt: "Pick the hidden option.".into(),
                    choices: vec![
                        Choice {
                            id: "opt-wrong".into(),
                            text: "Wrong".into(),
                        },
                        Choice {
                            id: MCQ_SECRET.into(),
                            text: "Secret option".into(),
                        },
                    ],
                    key: Key::Mcq {
                        choice: MCQ_SECRET.into(),
                    },
                },
                NOW,
            )?;
            grade::create_question(
                conn,
                &NewQuestion {
                    id: "q-num".into(),
                    concept_id: "fractions".into(),
                    prompt: "Hidden number?".into(),
                    choices: vec![],
                    key: Key::Numeric {
                        value: NUMERIC_VAL,
                        tolerance: NUMERIC_TOL,
                    },
                },
                NOW,
            )?;
            grade::create_question(
                conn,
                &NewQuestion {
                    id: "q-ft".into(),
                    concept_id: "fractions".into(),
                    prompt: "Explain.".into(),
                    choices: vec![],
                    key: Key::FreeText {
                        rubric: FT_SECRET.into(),
                    },
                },
                NOW,
            )?;
            Ok(())
        })
        .unwrap();

    let mut sse = open_events(&f.app, "ann").await;

    // Submit non-secret answers to all four kinds (wrong/distinct verbatim values so the keys
    // themselves never appear as student-typed text).
    f.manager
        .with_connection("ann", |conn| {
            grade::submit_answer(conn, "q1", "a-short", "0.5", "2026-12-01T10:00:00Z")?;
            grade::submit_answer(conn, "q-mcq", "a-mcq", "opt-wrong", "2026-12-01T10:01:00Z")?;
            grade::submit_answer(conn, "q-num", "a-num", "1.0", "2026-12-01T10:02:00Z")?;
            grade::submit_answer(
                conn,
                "q-ft",
                "a-ft",
                "my explanation",
                "2026-12-01T10:03:00Z",
            )?;
            grade::grade_free_text(conn, "a-ft", true, "2026-12-01T10:04:00Z")?;
            Ok(())
        })
        .unwrap();

    f.feed.publish("ann", ChangeKind::Answer);
    f.feed.publish("ann", ChangeKind::Mastery);
    f.feed.publish("ann", ChangeKind::Graph);
    let mut sse_frames = String::new();
    for _ in 0..3 {
        sse_frames.push_str(&sse.next_frame().await);
    }

    let markers = [
        SECRET,
        MCQ_SECRET,
        "9876.5432",
        "0.0019",
        FT_SECRET,
        "AnswerKey",
    ];
    for uri in [
        "/api/students",
        "/api/students/ann/concepts",
        "/api/students/ann/concepts/fractions",
        "/api/students/ann/concepts/ratios",
        "/api/students/ann/answers",
        "/",
        "/students/ann",
    ] {
        let (_, _, body) = get(&f.app, uri).await;
        for m in markers {
            assert!(!body.contains(m), "{uri} leaked {m}");
        }
    }
    for m in markers {
        assert!(!sse_frames.contains(m), "SSE stream leaked {m}");
    }
}

#[tokio::test]
async fn answers_are_newest_first_with_timestamps_and_a_limit() {
    let f = fixture();
    record_answer(&f, "a1", "0.4", "2026-12-01T10:00:00Z");
    record_answer(&f, "a2", "0.5", "2026-12-01T11:00:00Z");
    let (status, body) = get_json(&f.app, "/api/students/ann/answers").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 2);
    assert_eq!(body["answers"][0]["id"], "a2");
    assert_eq!(body["answers"][0]["verbatim"], "0.5");
    assert_eq!(body["answers"][0]["correct"], false);
    assert_eq!(body["answers"][0]["grader"], "keystone");
    assert_eq!(body["answers"][0]["concept_id"], "fractions");
    let at = body["answers"][0]["answered_at"].as_str().unwrap();
    assert!(at.starts_with("2026-12-01T11:00:00"), "{at}");
    let (_, body) = get_json(&f.app, "/api/students/ann/answers?limit=1").await;
    assert_eq!(body["total"], 2);
    assert_eq!(body["answers"].as_array().unwrap().len(), 1);
    // Junk limits fall back to the default instead of failing.
    let (status, _) = get_json(&f.app, "/api/students/ann/answers?limit=abc").await;
    assert_eq!(status, StatusCode::OK);
}

/// Done when: the page loads a student's data and updates without reload after an answer is
/// submitted. The page refetches this JSON whenever the SSE stream delivers a `change` event.
#[tokio::test]
async fn sse_client_hears_an_answer_and_a_fresh_fetch_shows_it() {
    let f = fixture();
    let mut sse = open_events(&f.app, "ann").await;
    let (_, before) = get_json(&f.app, "/api/students/ann/answers").await;
    assert_eq!(before["total"], 0);

    // Another student's change is not delivered to this stream.
    f.feed.publish("someone-else", ChangeKind::Answer);
    // The writer commits, then publishes.
    record_answer(&f, "a1", "0.5", "2026-12-01T10:00:00Z");
    f.feed.publish("ann", ChangeKind::Answer);

    let frame = sse.next_frame().await;
    let data = frame
        .strip_prefix("event: change\ndata: ")
        .and_then(|d| d.strip_suffix("\n\n"))
        .unwrap_or_else(|| panic!("not a change frame: {frame:?}"));
    let data: Json = serde_json::from_str(data).unwrap();
    assert_eq!(data["student_id"], "ann");
    assert_eq!(data["kind"], "answer");
    let (_, after) = get_json(&f.app, "/api/students/ann/answers").await;
    assert_eq!(after["total"], 1);
    assert_eq!(after["answers"][0]["verbatim"], "0.5");
}

#[tokio::test]
async fn a_slow_sse_client_is_told_to_resync() {
    let f = fixture();
    let mut sse = open_events(&f.app, "ann").await;
    for _ in 0..1000 {
        f.feed.publish("ann", ChangeKind::Mastery);
    }
    let mut seen = String::new();
    for _ in 0..3 {
        seen += &sse.next_frame().await;
        if seen.contains("event: resync") {
            return;
        }
    }
    panic!("no resync frame: {seen}");
}

#[tokio::test]
async fn foreign_hosts_are_refused_and_responses_are_hardened() {
    let f = fixture();

    let check_security_headers = |headers: &axum::http::HeaderMap, is_api: bool, label: &str| {
        assert_eq!(
            headers[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff",
            "{label}"
        );
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer", "{label}");
        assert_eq!(headers["x-frame-options"], "DENY", "{label}");
        assert!(
            headers[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'"),
            "{label}"
        );
        assert!(
            headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(),
            "{label}"
        );
        if is_api {
            assert_eq!(headers[header::CACHE_CONTROL], "no-store", "{label}");
        }
    };

    for bad_host in [
        "evil.example:7878",
        "localhost:evil",
        "localhost:",
        "localhost:99999",
        "localhost:0",
        "[::1]:evil",
        "[::1]:",
        "[localhost]",
        "",
    ] {
        let req = Request::get("/api/students")
            .header(header::HOST, bad_host)
            .body(Body::empty())
            .unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "host={bad_host:?}");
        check_security_headers(res.headers(), true, bad_host);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Json = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "forbidden_host", "host={bad_host:?}");
    }

    // Missing Host on both API and page routes.
    for uri in ["/api/students", "/"] {
        let req = Request::get(uri).body(Body::empty()).unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "missing host {uri}");
        check_security_headers(res.headers(), uri.starts_with("/api/"), uri);
    }

    // Duplicate Host headers.
    let req = Request::get("/api/students")
        .header(header::HOST, "localhost")
        .header(header::HOST, "localhost")
        .body(Body::empty())
        .unwrap();
    let res = f.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "duplicate host");

    // Accepted loopback hosts.
    for good_host in [
        "localhost",
        "LOCALHOST:7878",
        "127.0.0.1",
        "127.0.0.1:7878",
        "[::1]",
        "[::1]:7878",
    ] {
        let req = Request::get("/api/students")
            .header(header::HOST, good_host)
            .body(Body::empty())
            .unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "host={good_host:?}");
    }

    let (_, headers, _) = get(&f.app, "/api/students").await;
    check_security_headers(&headers, true, "/api/students");
}

#[tokio::test]
async fn the_page_is_served_with_a_spa_fallback() {
    let f = fixture();
    let (status, headers, body) = get(&f.app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(body.to_lowercase().contains("<!doctype html>"));
    // The page is `same-origin`: a form on it would post with its real `Origin` (under
    // `no-referrer` a browser sends `Origin: null`), and nothing leaks cross-site.
    assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
    // A client-side route has no file and gets the same page; a missing asset is a 404.
    let (status, headers, again) = get(&f.app, "/students/ann").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, body);
    assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
    let (status, headers, _) = get(&f.app, "/_app/missing.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
}

/// Local mode has no operator or sign-in concept (#74): `/operator` serves the same student
/// chooser as `/` under loopback trust, and `/auth/config` does not exist (the SPA shell
/// answers, which the web probe reads as the safe-side default).
#[tokio::test]
async fn local_operator_page_serves_the_list_and_the_config_endpoint_is_absent() {
    let f = fixture();
    for path in ["/operator", "/operator/"] {
        let (status, headers, _) = get(&f.app, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html"),
            "{path}"
        );
    }
    let (status, body) = get_json(&f.app, "/api/students").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["students"], serde_json::json!(["ann"]));
    let (status, headers, _) = get(&f.app, "/auth/config").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the SPA fallback, not a config endpoint"
    );
    assert!(
        !headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("application/json"),
        "/auth/config is absent locally"
    );
}

#[tokio::test]
async fn non_get_methods_are_rejected_with_json_on_api_and_page() {
    let f = fixture();
    for method in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        for uri in [
            "/api/students",
            "/api/students/ann/concepts",
            "/api/nothing-here",
            "/",
            "/students/ann",
            "/_app/missing.js",
        ] {
            let req = Request::builder()
                .method(method.clone())
                .uri(uri)
                .header(header::HOST, "127.0.0.1:7878")
                .body(Body::empty())
                .unwrap();
            let res = f.app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                res.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {uri}"
            );
            assert!(
                res.headers().contains_key(header::ALLOW),
                "missing Allow on {method} {uri}"
            );
            assert!(
                res.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("application/json"),
                "{method} {uri}"
            );
            assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            let body: Json = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], "method_not_allowed", "{method} {uri}");
        }
    }

    for (uri, expected_status, host) in [
        ("/", StatusCode::OK, "127.0.0.1:7878"),
        ("/api/students", StatusCode::OK, "127.0.0.1:7878"),
        ("/api/nothing-here", StatusCode::NOT_FOUND, "127.0.0.1:7878"),
        ("/_app/missing.js", StatusCode::NOT_FOUND, "127.0.0.1:7878"),
        (
            "/api/students/nobody/concepts",
            StatusCode::NOT_FOUND,
            "127.0.0.1:7878",
        ),
        ("/api/students", StatusCode::FORBIDDEN, "evil.example:7878"),
    ] {
        let get_req = Request::get(uri)
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        let get_res = f.app.clone().oneshot(get_req).await.unwrap();
        assert_eq!(get_res.status(), expected_status, "GET {uri}");
        let get_len = get_res
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .len();
        assert!(get_len > 0, "GET {uri} unexpectedly empty");

        let head_req = Request::builder()
            .method(Method::HEAD)
            .uri(uri)
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        let head_res = f.app.clone().oneshot(head_req).await.unwrap();
        assert_eq!(head_res.status(), expected_status, "HEAD {uri}");
        assert_eq!(
            head_res.headers()[header::CONTENT_LENGTH].to_str().unwrap(),
            get_len.to_string(),
            "HEAD {uri} Content-Length"
        );
        let bytes = head_res.into_body().collect().await.unwrap().to_bytes();
        assert!(bytes.is_empty(), "HEAD {uri} returned body");
    }
}

#[tokio::test]
async fn students_list_and_routes_ignore_directories_and_symlinks() {
    let f = fixture();
    std::fs::create_dir(f.dir.path().join("folder.rl")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(f.dir.path().join("ann.rl"), f.dir.path().join("link.rl"))
            .unwrap();
        std::os::unix::fs::symlink(
            f.dir.path().join("nowhere.rl"),
            f.dir.path().join("dangling.rl"),
        )
        .unwrap();
    }

    let (status, body) = get_json(&f.app, "/api/students").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["students"], serde_json::json!(["ann"]));

    let (status, body) = get_json(&f.app, "/api/students/folder/concepts").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");

    #[cfg(unix)]
    {
        for id in ["link", "dangling"] {
            let (status, body) = get_json(&f.app, &format!("/api/students/{id}/concepts")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
            assert_eq!(body["code"], "not_found", "{id}");
        }
    }
}

/// A dashboard whose `StoreManager` cannot take the student's lock (another one holds it, as a
/// `serve --stdio` process does; the real child process is in `mcp_stdio.rs`) answers 409
/// `store_in_use` without the path, caches nothing, and reads the store once it is released.
#[tokio::test]
async fn a_store_held_by_another_manager_is_409_store_in_use() {
    let f = fixture(); // f.manager holds ann's store open
    let other = Arc::new(StoreManager::new(f.dir.path(), 4, StoreConfig::default()).unwrap());
    let app = dashboard::router(other.clone(), ChangeFeed::new());
    let path = f.dir.path().to_string_lossy().into_owned();
    for uri in [
        "/api/students/ann/concepts",
        "/api/students/ann/concepts/fractions",
        "/api/students/ann/answers",
        "/api/students/ann/panels",
    ] {
        let (status, body) = get_json(&app, uri).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}: {body}");
        assert_eq!(
            body,
            serde_json::json!({
                "code": "store_in_use",
                "error": "this student's store is open in another Keystone process; \
                          close that session or use its dashboard"
            }),
            "{uri}"
        );
        assert!(!body.to_string().contains(&path), "{uri}");
    }
    // The list reads the directory only, so it still works.
    let (status, body) = get_json(&app, "/api/students").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["students"], serde_json::json!(["ann"]));
    assert_eq!(other.cached(), 0);
    assert!(f.dir.path().join("ann.rl").is_file());

    f.manager.shutdown().unwrap();
    let (status, body) = get_json(&app, "/api/students/ann/concepts").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["concepts"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn shutdown_ends_open_sse_streams_and_refuses_new_ones() {
    let f = fixture();
    let stop = Shutdown::new();
    let app = dashboard::router_with_shutdown(f.manager.clone(), f.feed.clone(), stop.clone());
    let mut sse = open_events(&app, "ann").await;

    stop.trigger();

    let end = tokio::time::timeout(Duration::from_secs(1), sse.0.frame())
        .await
        .expect("stream did not end within 1 s");
    assert!(end.is_none(), "expected stream EOF, got {end:?}");

    let (status, body) = get_json(&app, "/api/students/ann/events").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "shutting_down");
}

async fn write_all_tcp(tcp: &TcpStream, mut data: &[u8]) {
    while !data.is_empty() {
        tcp.writable().await.unwrap();
        match tcp.try_write(data) {
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => panic!("write failed: {e}"),
        }
    }
}

async fn read_tcp(tcp: &TcpStream, buf: &mut [u8]) -> usize {
    loop {
        tcp.readable().await.unwrap();
        match tcp.try_read(buf) {
            Ok(n) => return n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => panic!("read failed: {e}"),
        }
    }
}

#[tokio::test]
async fn serve_stops_promptly_on_shutdown_with_open_sse_stream_and_closes_stores() {
    let f = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();

    let server = tokio::spawn(dashboard::serve(
        listener,
        f.manager.clone(),
        f.feed.clone(),
        async move {
            let _ = rx.await;
        },
    ));

    let tcp = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /api/students/ann/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        addr.port()
    );
    write_all_tcp(&tcp, req.as_bytes()).await;

    // Read headers + initial `: ready\n\n` comment frame.
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let n = read_tcp(&tcp, &mut tmp).await;
            assert!(n > 0, "unexpected EOF before ready frame");
            buf.extend_from_slice(&tmp[..n]);
            if String::from_utf8_lossy(&buf).contains(": ready\n\n") {
                break;
            }
        }
    })
    .await
    .expect("did not receive ready frame");

    assert!(f.manager.cached() >= 1);

    // Trigger shutdown while the SSE stream is still open.
    tx.send(()).unwrap();
    let res = tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("dashboard::serve hung with open SSE stream")
        .expect("serve task panicked");
    res.unwrap();

    // Client stream reaches EOF promptly.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let n = read_tcp(&tcp, &mut tmp).await;
            if n == 0 {
                break;
            }
        }
    })
    .await
    .expect("client SSE TCP stream did not close");

    f.manager.shutdown().unwrap();
    assert_eq!(f.manager.cached(), 0);
    // Reopening directly proves checkpoint & clean lock release ran.
    let (db, _) = schema::open(f.dir.path().join("ann.rl"), &StoreConfig::default()).unwrap();
    let mut conn = db.connect().unwrap();
    let r = conn.query("MATCH (c:Concept) RETURN count(c)").unwrap();
    assert_eq!(r.rows[0][0], keystone::relate::Value::Int(2));
}

#[tokio::test]
async fn panels_match_study_reads_and_do_not_write() {
    let f = fixture();
    // Two correct Keystone-graded answers on two days (the fixture question's accepted
    // answer is SECRET), so the checklist gates below are non-zero, not just present.
    f.manager
        .with_connection("ann", |conn| {
            grade::submit_answer(conn, "q1", "a-day1", SECRET, "2026-12-01T10:00:00Z")?;
            grade::submit_answer(conn, "q1", "a-day2", SECRET, "2026-12-02T10:00:00Z")?;
            Ok(())
        })
        .unwrap();
    let (status, body) = get_json(&f.app, "/api/students/ann/panels?concept=fractions").await;
    let exposed = body["queries"].as_object().unwrap();
    assert_eq!(
        exposed["list_concepts"],
        keystone::queries::LIST_CONCEPTS.text
    );
    assert_eq!(
        exposed["next_to_study_projected"],
        keystone::queries::NEXT_TO_STUDY_PROJECTED.text
    );
    for (name, text) in exposed {
        let query = keystone::queries::get(name).unwrap();
        assert_eq!(text, query.text);
        assert!(!query.is_write(), "{name} must be read-only");
        assert!(
            !query.code().contains("AnswerKey"),
            "{name} leaks answer keys"
        );
    }
    assert!(body["at"].as_str().is_some());
    assert!(body["projected_due_ids"].is_array());

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["study"][0]["concept_id"], "fractions");
    assert_eq!(body["questions"][0]["prompt"], "What is 1/2 as a decimal?");
    assert_eq!(body["why"]["gates"]["distinct_days"]["current"], 2);
    // Every concept carries its own checklist at the snapshot time, in the same shape as
    // `why.gates`, so the page can show "score 4/8 · days 2/3 · questions 1/2" per topic.
    // Fractions has two correct answers across two days on one question: score 2·1 + 1·2 = 4.
    let checklists = body["checklists"].as_array().unwrap();
    assert_eq!(checklists.len(), 2);
    let fractions = checklists
        .iter()
        .find(|c| c["concept_id"] == "fractions")
        .expect("fractions checklist");
    assert_eq!(fractions["score"]["current"], 4);
    assert_eq!(fractions["score"]["required_mastered"], 8);
    assert_eq!(fractions["distinct_days"]["current"], 2);
    assert_eq!(fractions["distinct_days"]["required"], 3);
    assert_eq!(fractions["distinct_questions"]["current"], 1);
    assert_eq!(fractions["distinct_questions"]["required"], 2);
    assert_eq!(fractions["cooldown"]["in_cooldown"], false);
    assert!(body["history"].as_array().unwrap().is_empty());
    assert!(!body.to_string().contains(SECRET));
    let (_, again) = get_json(&f.app, "/api/students/ann/panels?concept=fractions").await;
    assert_eq!(again["history"], body["history"]);
    assert_eq!(again["study"], body["study"]);
}

#[tokio::test]
async fn panels_list_subjects_and_tag_study_rows_with_them() {
    let f = fixture();
    // The fixture's topics landed in the default subject; add a second subject's topic.
    f.manager
        .with_connection("ann", |conn| {
            graph::add_concepts_in_subject(
                conn,
                &[],
                &[NewConcept {
                    id: "aleza".into(),
                    name: "Aleza".into(),
                    description: "About Aleza".into(),
                    prerequisites: vec![],
                    materials: vec![],
                }],
                NOW,
                Some("Beta"),
            )?;
            Ok(())
        })
        .unwrap();
    let (status, body) = get_json(&f.app, "/api/students/ann/panels").await;
    assert_eq!(status, StatusCode::OK);
    let subjects = body["subjects"].as_array().unwrap();
    assert_eq!(subjects.len(), 2, "{body}");
    assert_eq!(subjects[0]["name"], "Beta");
    assert_eq!(subjects[0]["id"], "beta");
    assert_eq!(subjects[0]["concepts"], 1);
    let first = subjects
        .iter()
        .find(|s| s["name"] == "First subject")
        .expect("the migrated default subject");
    assert_eq!(first["concepts"], 2);
    // Study rows carry their subject, so the page can filter its queue by subject.
    let study_subjects: Vec<&str> = body["study"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            assert!(i["subject_id"].is_string(), "{i}");
            i["subject_id"].as_str().unwrap()
        })
        .collect();
    assert!(study_subjects.contains(&"beta"), "{study_subjects:?}");
    assert!(
        study_subjects.contains(&"first-subject"),
        "{study_subjects:?}"
    );
    // And the concepts endpoint's rows carry subject_id/subject_name too.
    let (_, concepts) = get_json(&f.app, "/api/students/ann/concepts").await;
    let aleza = concepts["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "aleza")
        .expect("aleza row");
    assert_eq!(aleza["subject_id"], "beta");
    assert_eq!(aleza["subject_name"], "Beta");
}

#[tokio::test]
async fn panels_report_full_totals_for_capped_risk_lists() {
    let f = fixture();
    f.manager
        .with_connection("ann", |conn| {
            let mut concepts = Vec::new();
            for i in 1..=21 {
                let slipped = format!("slipped-{i}");
                concepts.push(NewConcept {
                    id: slipped.clone(),
                    name: format!("Slipped {i}"),
                    description: "A slipped prerequisite".into(),
                    prerequisites: vec![],
                    materials: vec![],
                });
                concepts.push(NewConcept {
                    id: format!("mastered-{i}"),
                    name: format!("Mastered {i}"),
                    description: "A mastered dependent".into(),
                    prerequisites: vec![slipped],
                    materials: vec![],
                });
            }
            graph::add_concepts(conn, &[], &concepts, NOW)?;
            conn.query_with_params(
                "UNWIND range(1, 21) AS i
                 MATCH (p:Concept {id: 'slipped-' + toString(i)})
                 MATCH (m:Concept {id: 'mastered-' + toString(i)})
                 SET p.status = 'slipped', p.slipped_at = datetime($now),
                     m.status = 'mastered', m.mastered_at = datetime($now)",
                keystone::queries::params([(
                    "now",
                    keystone::queries::s(&keystone::time::now_utc()),
                )]),
            )?;
            Ok(())
        })
        .unwrap();
    let (status, body) = get_json(&f.app, "/api/students/ann/panels").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total_risk"], 21);
    assert_eq!(body["total_load_bearing"], 21);
    assert_eq!(body["risk"].as_array().unwrap().len(), 20);
    assert_eq!(body["risk_ids"].as_array().unwrap().len(), 21);
    assert!(
        body["risk_ids"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("mastered-9"))
    );
    assert_eq!(body["warnings"].as_array().unwrap().len(), 20);
}
