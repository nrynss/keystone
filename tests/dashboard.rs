//! T4.1: the read-only dashboard API, the change feed and the embedded page.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use keystone::dashboard::{self, ChangeFeed, ChangeKind};
use keystone::graph::{self, NewConcept};
use keystone::queries::{self, params, s};
use keystone::relate::Value;
use keystone::schema::StoreConfig;
use keystone::store::StoreManager;
use serde_json::Value as Json;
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
            queries::CREATE_QUESTION.run_applied(
                conn,
                params([
                    ("id", s("q1")),
                    ("concept_id", s("fractions")),
                    ("kind", s("short_exact")),
                    ("prompt", s("What is 1/2 as a decimal?")),
                    ("key", s(SECRET)),
                    ("choices", Value::Null),
                    ("now", s(NOW)),
                ]),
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

fn record_answer(f: &Fixture, id: &str, verbatim: &str, correct: bool, at: &str) {
    f.manager
        .with_connection("ann", |conn| {
            queries::RECORD_ANSWER.run_applied(
                conn,
                params([
                    ("id", s(id)),
                    ("question_id", s("q1")),
                    ("verbatim", s(verbatim)),
                    ("correct", Value::Bool(correct)),
                    ("grader", s("keystone")),
                    ("answered_at", s(at)),
                    ("day", s("2026-12-01")),
                ]),
            )?;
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
    record_answer(&f, "a1", "0.5", true, "2026-12-01T10:00:00Z");
    for uri in [
        "/api/students",
        "/api/students/ann/concepts",
        "/api/students/ann/concepts/fractions",
        "/api/students/ann/answers",
    ] {
        let (_, _, body) = get(&f.app, uri).await;
        assert!(!body.contains(SECRET), "{uri} leaked the key");
        assert!(!body.contains("AnswerKey"), "{uri}");
    }
}

#[tokio::test]
async fn answers_are_newest_first_with_timestamps_and_a_limit() {
    let f = fixture();
    record_answer(&f, "a1", "0.4", false, "2026-12-01T10:00:00Z");
    record_answer(&f, "a2", "0.5", true, "2026-12-01T11:00:00Z");
    let (status, body) = get_json(&f.app, "/api/students/ann/answers").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 2);
    assert_eq!(body["answers"][0]["id"], "a2");
    assert_eq!(body["answers"][0]["verbatim"], "0.5");
    assert_eq!(body["answers"][0]["correct"], true);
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
    record_answer(&f, "a1", "0.5", true, "2026-12-01T10:00:00Z");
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
    let req = Request::get("/api/students")
        .header(header::HOST, "evil.example:7878")
        .body(Body::empty())
        .unwrap();
    let res = f.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let (_, headers, _) = get(&f.app, "/api/students").await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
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
    // A client-side route has no file and gets the same page; a missing asset is a 404.
    let (status, _, again) = get(&f.app, "/students/ann").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, body);
    let (status, _, _) = get(&f.app, "/_app/missing.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
