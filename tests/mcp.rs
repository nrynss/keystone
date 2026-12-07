//! T3.1: the MCP study tools, driven by an rmcp client over an in-process transport (the real
//! stdio binary is in `tests/mcp_stdio.rs`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt;
use keystone::dashboard::{self, ChangeFeed, ChangeKind};
use keystone::embed::{self, Embedder, HashEmbedder};
use keystone::mcp::stdio::HASH_DIM;
use keystone::mcp::{EmbedderSource, Ids, Links, StudyServer, Syncer, Tools};
use keystone::queries;
use keystone::schema::{EmbeddingContract, StoreConfig};
use keystone::store::StoreManager;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{Peer, RoleClient, RunningService};
use rmcp::{ServiceExt, handler::server::ServerHandler};
use serde_json::{Value as Json, json};
use tower::ServiceExt as _;

const DAY1: &str = "2026-12-01T09:00:00Z";

// Fixture -----------------------------------------------------------------------------------------

/// A clock the test sets.
#[derive(Clone)]
struct TestClock(Arc<Mutex<String>>);

impl TestClock {
    fn new(at: &str) -> Self {
        Self(Arc::new(Mutex::new(at.to_string())))
    }
    fn set(&self, at: &str) {
        *self.0.lock().unwrap() = at.to_string();
    }
    fn clock(&self) -> keystone::mcp::Clock {
        let c = self.0.clone();
        Arc::new(move || c.lock().unwrap().clone())
    }
}

struct Fx {
    dir: tempfile::TempDir,
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    tools: Arc<Tools>,
    clock: TestClock,
    client: RunningService<RoleClient, ()>,
}

struct Opts {
    capacity: usize,
    links: bool,
    syncer: Option<EmbedderSource>,
    contract: EmbeddingContract,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            capacity: 4,
            links: true,
            syncer: None,
            contract: EmbeddingContract::default(),
        }
    }
}

async fn fixture() -> Fx {
    fixture_with(Opts::default()).await
}

async fn fixture_with(o: Opts) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        embedding: o.contract,
        ..StoreConfig::default()
    };
    let manager = Arc::new(StoreManager::new(dir.path(), o.capacity, config).unwrap());
    let feed = ChangeFeed::new();
    let clock = TestClock::new(DAY1);
    let syncer = match o.syncer {
        Some(src) => Syncer::start(manager.clone(), src),
        None => Syncer::disabled(),
    };
    let links = o
        .links
        .then(|| Links::new("127.0.0.1:7878".parse().unwrap()));
    let tools = Arc::new(Tools::new(
        manager.clone(),
        feed.clone(),
        clock.clock(),
        Ids::new("t"),
        links,
        syncer,
    ));
    let client = connect(&tools, "ann").await;
    Fx {
        dir,
        manager,
        feed,
        tools,
        clock,
        client,
    }
}

async fn connect(tools: &Arc<Tools>, student: &str) -> RunningService<RoleClient, ()> {
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    let server = StudyServer::new(tools.clone(), student);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    ().serve(client_io).await.unwrap()
}

async fn call_raw(client: &Peer<RoleClient>, name: &str, args: Json) -> CallToolResult {
    let args = match args {
        Json::Object(m) => m,
        other => panic!("arguments must be an object: {other}"),
    };
    client
        .call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(args))
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Calls a tool that must succeed; returns its structured content.
async fn ok(fx: &Fx, name: &str, args: Json) -> Json {
    let r = call_raw(&fx.client, name, args).await;
    let v = r.structured_content.clone().expect("structured content");
    assert_eq!(r.is_error, Some(false), "{name} failed: {v}");
    // The text content is the same JSON, for clients that ignore structured content.
    let text = r.content[0].as_text().unwrap().text.clone();
    assert_eq!(serde_json::from_str::<Json>(&text).unwrap(), v);
    v
}

/// Calls a tool that must be refused; returns `(code, message)`.
async fn refused(fx: &Fx, name: &str, args: Json) -> (String, String) {
    let r = call_raw(&fx.client, name, args).await;
    let v = r.structured_content.clone().expect("structured content");
    assert_eq!(r.is_error, Some(true), "{name} should fail: {v}");
    let code = v["code"].as_str().unwrap().to_string();
    assert!(
        keystone::mcp::error::CODES.contains(&code.as_str()),
        "{code}"
    );
    (code, v["error"].as_str().unwrap().to_string())
}

/// fractions <- ratios <- percentages (each requires the previous), from one material.
async fn seed(fx: &Fx) {
    ok(
        fx,
        "add_material",
        json!({"id": "ch1", "title": "Chapter 1", "source": "Maths, book 1"}),
    )
    .await;
    ok(
        fx,
        "add_concepts",
        json!({"concepts": [
            {"id": "fractions", "name": "Fractions", "description": "Parts of a whole", "materials": ["ch1"]},
            {"id": "ratios", "name": "Ratios", "prerequisites": ["fractions"], "materials": ["ch1"]},
            {"id": "percentages", "name": "Percentages", "prerequisites": ["ratios"]},
        ]}),
    )
    .await;
}

/// Distinctive keys, so a scan of any output can spot them.
const SECRET_NUM: f64 = 1234.5678;
const SECRET_TOL: f64 = 0.0042;
const SECRET_SHORT: &str = "KEYVAL-short-answer";
const SECRET_RUBRIC: &str = "KEYVAL-rubric-text";
const SECRET_CHOICE_TEXT: &str = "the right one";

async fn seed_questions(fx: &Fx) {
    ok(
        fx,
        "add_questions",
        json!({"questions": [
            {"kind": "mcq", "id": "q-mcq", "concept_id": "fractions", "prompt": "Which is a half?",
             "choices": [{"id": "a", "text": "1/3"}, {"id": "b", "text": SECRET_CHOICE_TEXT}], "correct_choice": "b"},
            {"kind": "numeric", "id": "q-num", "concept_id": "fractions", "prompt": "Type the number",
             "value": SECRET_NUM, "tolerance": SECRET_TOL},
            {"kind": "short_exact", "id": "q-short", "concept_id": "ratios", "prompt": "Say it",
             "accepted": [SECRET_SHORT]},
            {"kind": "free_text", "id": "q-ft", "concept_id": "ratios", "prompt": "Explain ratios",
             "rubric": SECRET_RUBRIC},
        ]}),
    )
    .await;
}

fn leaks(v: &Json, secrets: &[&str]) -> Option<String> {
    let s = v.to_string();
    secrets
        .iter()
        .find(|k| s.contains(*k))
        .map(|k| format!("{k} in {s}"))
}

fn all_secrets() -> Vec<String> {
    vec![
        SECRET_NUM.to_string(),
        SECRET_TOL.to_string(),
        SECRET_SHORT.to_string(),
        SECRET_RUBRIC.to_string(),
        "correct_choice".to_string(),
    ]
}

// Tools and schemas -------------------------------------------------------------------------------

#[tokio::test]
async fn lists_the_study_tools_with_bounded_strict_schemas() {
    let fx = fixture().await;
    let tools = fx.client.list_all_tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "add_concepts",
            "add_material",
            "add_questions",
            "at_risk",
            "due_for_review",
            "get_question",
            "grade_free_text",
            "next_to_study",
            "progress",
            "submit_answer",
            "why",
        ]
    );
    let schema = |name: &str| {
        serde_json::to_string(&tools.iter().find(|t| t.name == name).unwrap().input_schema).unwrap()
    };
    let concepts = schema("add_concepts");
    for want in [
        "\"maxItems\":100",
        "\"maxItems\":32",
        "\"maxLength\":200",
        "\"maxLength\":4000",
        "\"pattern\":\"^[a-z0-9][a-z0-9_-]{0,63}$\"",
        "\"additionalProperties\":false",
    ] {
        assert!(concepts.contains(want), "{want} not in {concepts}");
    }
    let questions = schema("add_questions");
    for want in [
        "\"oneOf\"",
        "\"mcq\"",
        "\"numeric\"",
        "\"short_exact\"",
        "\"free_text\"",
        "\"maxItems\":50",
        "\"minItems\":2",
    ] {
        assert!(questions.contains(want), "{want} not in {questions}");
    }
    assert!(schema("submit_answer").contains("\"maxLength\":4000"));
    assert!(schema("next_to_study").contains("\"maximum\":50"));
    let info = StudyServer::new(fx.tools.clone(), "ann").get_info();
    assert!(
        info.instructions
            .unwrap()
            .contains("never count as mastery evidence")
    );
}

#[tokio::test]
async fn unknown_fields_and_wrong_types_are_refused_by_the_schema() {
    let fx = fixture().await;
    for (name, args) in [
        ("add_material", json!({"id": "m", "title": "t", "extra": 1})),
        ("submit_answer", json!({"question_id": "q", "answer": 5})),
        (
            "add_questions",
            json!({"questions": [{"kind": "essay", "concept_id": "c", "prompt": "p"}]}),
        ),
        (
            "add_questions",
            json!({"questions": [{"kind": "numeric", "concept_id": "c", "prompt": "p", "value": 1, "rubric": "r"}]}),
        ),
        ("progress", json!({"verbose": true})),
    ] {
        let args = args.as_object().unwrap().clone();
        let r = fx
            .client
            .call_tool(CallToolRequestParams::new(name).with_arguments(args))
            .await;
        // Refused before the tool runs, as a typed tool error like any other refusal.
        let r = r.unwrap();
        assert_eq!(r.is_error, Some(true), "{name} accepted bad arguments");
        let v = r.structured_content.expect("structured error");
        assert_eq!(v["code"], "invalid_input", "{name}: {v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("failed to deserialize parameters"),
            "{v}"
        );
    }
    // Nothing was written.
    let p = ok(&fx, "progress", json!({})).await;
    assert_eq!(p["concepts"]["total"], 0);
}

// The study loop ----------------------------------------------------------------------------------

#[tokio::test]
async fn add_answer_and_next_with_reasons_and_links() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;

    let next = ok(&fx, "next_to_study", json!({})).await;
    let items = next["items"].as_array().unwrap();
    // Only fractions is on the frontier: ratios and percentages wait on their prerequisites.
    assert_eq!(items.len(), 1, "{next}");
    assert_eq!(items[0]["concept_id"], "fractions");
    assert!(!items[0]["explanation"].as_str().unwrap().is_empty());
    assert_eq!(items[0]["dependents"], 2);
    assert_eq!(
        items[0]["links"]["page"],
        "http://127.0.0.1:7878/students/ann?concept=fractions"
    );
    assert_eq!(
        items[0]["links"]["api"],
        "http://127.0.0.1:7878/api/students/ann/concepts/fractions"
    );
    assert_eq!(next["links"]["page"], "http://127.0.0.1:7878/students/ann");

    let q = ok(&fx, "get_question", json!({"question_id": "q-mcq"})).await;
    assert_eq!(q["kind"], "mcq");
    assert_eq!(q["concept_id"], "fractions");
    assert_eq!(q["choices"][1]["id"], "b");

    // Right answer: Keystone grades it, shows the key, and the rung moves.
    let right = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-mcq", "answer": " B "}),
    )
    .await;
    assert_eq!(right["correct"], true);
    assert_eq!(right["grader"], "keystone");
    assert_eq!(right["counts_as_evidence"], true);
    assert_eq!(right["key"], json!({"kind": "mcq", "correct_choice": "b"}));
    assert_eq!(right["mastery"]["changed"], true);
    assert_eq!(right["mastery"]["transition"]["from"], "not_started");
    assert_eq!(right["mastery"]["transition"]["to"], "seen");
    assert_eq!(right["mastery"]["status"], "seen");
    assert_eq!(right["day"], "2026-12-01");
    assert_eq!(
        right["links"]["answers"],
        "http://127.0.0.1:7878/api/students/ann/answers"
    );
    assert!(right["answer_id"].as_str().unwrap().starts_with("ans-t-"));

    // Wrong answer to another question.
    let wrong = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-num", "answer": "3"}),
    )
    .await;
    assert_eq!(wrong["correct"], false);
    assert_eq!(
        wrong["key"],
        json!({"kind": "numeric", "value": SECRET_NUM, "tolerance": SECRET_TOL})
    );

    let why = ok(&fx, "why", json!({"concept_id": "fractions"})).await;
    assert_eq!(why["status"], "seen");
    assert_eq!(why["evidence_count"], 2, "both Keystone-graded answers");
    assert_eq!(why["gates"]["distinct_days"]["required"], 3);
    assert_eq!(why["gates"]["distinct_questions"]["current"], 1);
    assert_eq!(why["required_by"], json!(["ratios"]));
    let why_ratios = ok(&fx, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(why_ratios["blocking"][0]["id"], "fractions");

    let p = ok(&fx, "progress", json!({})).await;
    assert_eq!(p["concepts"]["total"], 3);
    assert_eq!(p["concepts"]["by_status"]["seen"], 1);
    assert_eq!(p["concepts"]["by_status"]["not_started"], 2);
    assert_eq!(p["questions"], 4);
    assert_eq!(p["answers"]["total"], 2);
    assert_eq!(p["answers"]["keystone_graded"]["correct"], 1);
    assert_eq!(p["answers"]["keystone_graded"]["wrong"], 1);

    let risk = ok(&fx, "at_risk", json!({})).await;
    assert_eq!(risk["total"], 0);
    let due = ok(&fx, "due_for_review", json!({"limit": 5})).await;
    assert_eq!(due["total"], 0);
}

#[tokio::test]
async fn mastery_review_and_due_follow_the_injected_clock() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;
    // Four days, alternating two questions, all correct: seen, practising, practising, mastered.
    let days = [
        ("2026-12-01T09:00:00Z", "q-mcq", "b"),
        ("2026-12-02T09:00:00Z", "q-num", "1234.5678"),
        ("2026-12-03T09:00:00Z", "q-mcq", "b"),
        ("2026-12-04T09:00:00Z", "q-num", "1234.5678"),
    ];
    let mut last = Json::Null;
    for (at, q, a) in days {
        fx.clock.set(at);
        last = ok(&fx, "submit_answer", json!({"question_id": q, "answer": a})).await;
        assert_eq!(last["correct"], true, "{last}");
    }
    assert_eq!(last["mastery"]["status"], "mastered", "{last}");
    let interval = last["mastery"]["review_interval_days"].as_i64().unwrap();

    // Before the interval elapses nothing is due; after it, the concept becomes due.
    fx.clock.set("2026-12-05T09:00:00Z");
    assert_eq!(ok(&fx, "due_for_review", json!({})).await["total"], 0);
    let p = ok(&fx, "progress", json!({})).await;
    assert_eq!(p["review"]["becoming_due"], 0);

    fx.clock
        .set(&format!("2026-12-{:02}T10:00:00Z", 4 + interval));
    let p = ok(&fx, "progress", json!({})).await;
    assert_eq!(p["review"]["becoming_due"], 1, "{p}");
    let mut sub = fx.feed.subscribe();
    let due = ok(&fx, "due_for_review", json!({})).await;
    assert_eq!(due["total"], 1, "{due}");
    assert_eq!(due["due"][0]["concept_id"], "fractions");
    assert_eq!(due["newly_due"][0]["concept_id"], "fractions");
    assert_eq!(due["newly_due"][0]["from"], "mastered");
    assert_eq!(due["newly_due"][0]["to"], "due");
    assert!(
        due["newly_due"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("review interval")
    );
    assert_eq!(sub.try_recv().unwrap().kind, ChangeKind::Mastery);
    // Applying again is a no-op; next_to_study now leads with the due concept.
    let next = ok(&fx, "next_to_study", json!({"limit": 3})).await;
    assert_eq!(next["newly_due"], json!([]));
    assert_eq!(next["items"][0]["concept_id"], "fractions");
    assert_eq!(next["items"][0]["status"], "due");
    // A wrong answer on a due concept slips it; mastered dependents would then be at risk.
    let slip = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-mcq", "answer": "a"}),
    )
    .await;
    assert_eq!(slip["mastery"]["status"], "slipped", "{slip}");
    let risk = ok(&fx, "at_risk", json!({})).await;
    assert_eq!(risk["total_load_bearing"], 1, "{risk}");
    assert_eq!(risk["load_bearing"][0]["concept_id"], "fractions");
}

// Refusals ----------------------------------------------------------------------------------------

#[tokio::test]
async fn refusals_have_stable_codes_and_write_nothing() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;
    let mut sub = fx.feed.subscribe();

    let cases: Vec<(&str, Json, &str)> = vec![
        // Concept and material ids follow grade::check_id.
        (
            "add_concepts",
            json!({"concepts": [{"id": "Bad Id", "name": "x"}]}),
            "invalid_id",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "-x", "name": "x"}]}),
            "invalid_id",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x", "prerequisites": ["../etc"]}]}),
            "invalid_id",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x", "materials": ["M1"]}]}),
            "invalid_id",
        ),
        (
            "add_material",
            json!({"id": "a.b", "title": "t"}),
            "invalid_id",
        ),
        ("why", json!({"concept_id": "UPPER"}), "invalid_id"),
        ("get_question", json!({"question_id": "q x"}), "invalid_id"),
        (
            "grade_free_text",
            json!({"answer_id": "", "correct": true}),
            "invalid_id",
        ),
        // Unknown things.
        ("why", json!({"concept_id": "nope"}), "unknown_concept"),
        (
            "get_question",
            json!({"question_id": "nope"}),
            "unknown_question",
        ),
        (
            "submit_answer",
            json!({"question_id": "nope", "answer": "1"}),
            "unknown_question",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x", "prerequisites": ["nope"]}]}),
            "unknown_concept",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x", "materials": ["nope"]}]}),
            "unknown_material",
        ),
        (
            "add_questions",
            json!({"questions": [{"kind": "numeric", "concept_id": "nope", "prompt": "p", "value": 1}]}),
            "unknown_concept",
        ),
        (
            "grade_free_text",
            json!({"answer_id": "nope", "correct": true}),
            "not_applied",
        ),
        // Graph rules.
        (
            "add_concepts",
            json!({"concepts": [{"id": "fractions", "name": "F", "prerequisites": ["percentages"]}]}),
            "cycle",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x", "prerequisites": ["x"]}]}),
            "self_requires",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x"}, {"id": "x", "name": "y"}]}),
            "invalid_input",
        ),
        // Questions and answers.
        (
            "add_questions",
            json!({"questions": [{"kind": "mcq", "concept_id": "fractions", "prompt": "p",
            "choices": [{"id": "a", "text": "A"}, {"id": "b", "text": "B"}], "correct_choice": "c"}]}),
            "invalid_question",
        ),
        (
            "add_questions",
            json!({"questions": [{"kind": "numeric", "concept_id": "fractions", "prompt": "p", "value": 1, "tolerance": -1}]}),
            "invalid_question",
        ),
        (
            "add_questions",
            json!({"questions": [{"kind": "numeric", "id": "q-num", "concept_id": "fractions", "prompt": "p", "value": 1}]}),
            "already_exists",
        ),
        (
            "add_questions",
            json!({"questions": [{"kind": "free_text", "concept_id": "fractions", "prompt": "  ", "rubric": "r"}]}),
            "invalid_input",
        ),
        (
            "submit_answer",
            json!({"question_id": "q-mcq", "answer": "z"}),
            "invalid_answer",
        ),
        (
            "submit_answer",
            json!({"question_id": "q-num", "answer": "twelve"}),
            "invalid_answer",
        ),
        (
            "submit_answer",
            json!({"question_id": "q-num", "answer": "   "}),
            "invalid_answer",
        ),
        // Limits.
        ("next_to_study", json!({"limit": 0}), "invalid_input"),
        ("at_risk", json!({"limit": 101}), "invalid_input"),
        (
            "submit_answer",
            json!({"question_id": "q-short", "answer": "x".repeat(4001)}),
            "input_too_large",
        ),
        (
            "add_material",
            json!({"id": "big", "title": "t", "source": "s".repeat(20_001)}),
            "input_too_large",
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "n".repeat(201)}]}),
            "input_too_large",
        ),
        (
            "add_concepts",
            json!({"concepts": (0..101).map(|i| json!({"id": format!("c{i}"), "name": "c"})).collect::<Vec<_>>()}),
            "input_too_large",
        ),
        (
            "add_questions",
            json!({"questions": (0..51).map(|i| json!({"kind": "numeric", "id": format!("n{i}"), "concept_id": "fractions", "prompt": "p", "value": 1})).collect::<Vec<_>>()}),
            "input_too_large",
        ),
        (
            "add_questions",
            json!({"questions": [{"kind": "short_exact", "concept_id": "fractions", "prompt": "p", "accepted": ["a".repeat(201)]}]}),
            "input_too_large",
        ),
    ];
    for (name, args, code) in cases {
        let (got, msg) = refused(&fx, name, args.clone()).await;
        assert_eq!(got, code, "{name} {args}: {msg}");
        assert!(
            leaks(
                &json!(msg),
                &all_secrets().iter().map(String::as_str).collect::<Vec<_>>()
            )
            .is_none()
        );
    }
    // Nothing was written by any refusal, and nothing was published.
    assert!(sub.try_recv().is_err(), "a refused call published a change");
    let p = ok(&fx, "progress", json!({})).await;
    assert_eq!(p["concepts"]["total"], 3);
    assert_eq!(p["questions"], 4);
    assert_eq!(p["answers"]["total"], 0);
    // A batch with one bad question adds none of them (all or nothing).
    let (code, _) = refused(
        &fx,
        "add_questions",
        json!({"questions": [
            {"kind": "numeric", "id": "fine", "concept_id": "fractions", "prompt": "p", "value": 1},
            {"kind": "numeric", "id": "bad", "concept_id": "nope", "prompt": "p", "value": 1},
        ]}),
    )
    .await;
    assert_eq!(code, "unknown_concept");
    assert_eq!(
        refused(&fx, "get_question", json!({"question_id": "fine"}))
            .await
            .0,
        "unknown_question"
    );
}

#[tokio::test]
async fn a_bad_student_id_is_refused_before_touching_the_filesystem() {
    let fx = fixture().await;
    let bad = connect(&fx.tools, "../evil").await;
    let r = call_raw(&bad, "progress", json!({})).await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(r.structured_content.unwrap()["code"], "invalid_id");
    assert_eq!(std::fs::read_dir(fx.dir.path()).unwrap().count(), 0);
}

// Answer keys -------------------------------------------------------------------------------------

#[tokio::test]
async fn no_tool_output_shows_a_key_before_its_question_is_answered() {
    let fx = fixture().await;
    seed(&fx).await;
    let added = call_raw(
        &fx.client,
        "add_questions",
        json!({"questions": [
            {"kind": "mcq", "id": "q-mcq", "concept_id": "fractions", "prompt": "Which is a half?",
             "choices": [{"id": "a", "text": "1/3"}, {"id": "b", "text": SECRET_CHOICE_TEXT}], "correct_choice": "b"},
            {"kind": "numeric", "id": "q-num", "concept_id": "fractions", "prompt": "Type the number",
             "value": SECRET_NUM, "tolerance": SECRET_TOL},
            {"kind": "short_exact", "id": "q-short", "concept_id": "ratios", "prompt": "Say it",
             "accepted": [SECRET_SHORT]},
            {"kind": "free_text", "id": "q-ft", "concept_id": "ratios", "prompt": "Explain ratios",
             "rubric": SECRET_RUBRIC},
        ]}),
    )
    .await;
    let secrets = all_secrets();
    let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
    // Negative control: the scan sees a key.
    assert!(leaks(&json!({"k": SECRET_NUM}), &secrets).is_some());
    let scan = |v: &Json, secrets: &[&str]| {
        if let Some(l) = leaks(v, secrets) {
            panic!("key leaked: {l}");
        }
    };
    scan(&serde_json::to_value(&added).unwrap(), &secrets);

    let read_everything = |secrets: Vec<String>| {
        let fx = &fx;
        async move {
            let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
            for (name, args) in [
                ("get_question", json!({"question_id": "q-mcq"})),
                ("get_question", json!({"question_id": "q-num"})),
                ("get_question", json!({"question_id": "q-short"})),
                ("get_question", json!({"question_id": "q-ft"})),
                ("next_to_study", json!({"limit": 50})),
                ("why", json!({"concept_id": "fractions"})),
                ("why", json!({"concept_id": "ratios"})),
                ("at_risk", json!({})),
                ("due_for_review", json!({})),
                ("progress", json!({})),
            ] {
                let r = call_raw(&fx.client, name, args).await;
                assert_eq!(r.is_error, Some(false), "{name}");
                scan(&serde_json::to_value(&r).unwrap(), &secrets);
            }
            // Refusals carry no key either.
            for (name, args) in [
                (
                    "submit_answer",
                    json!({"question_id": "q-mcq", "answer": "zz"}),
                ),
                (
                    "submit_answer",
                    json!({"question_id": "q-num", "answer": "NaN"}),
                ),
                (
                    "submit_answer",
                    json!({"question_id": "q-short", "answer": "y".repeat(5000)}),
                ),
            ] {
                let r = call_raw(&fx.client, name, args).await;
                assert_eq!(r.is_error, Some(true), "{name}");
                scan(&serde_json::to_value(&r).unwrap(), &secrets);
            }
        }
    };
    read_everything(all_secrets()).await;

    // Answering one question shows its key there and only there.
    let a = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-num", "answer": "1"}),
    )
    .await;
    assert!(leaks(&a, &[&SECRET_NUM.to_string()]).is_some());
    assert!(leaks(&a, &[SECRET_SHORT, SECRET_RUBRIC]).is_none());
    read_everything(vec![
        SECRET_SHORT.to_string(),
        SECRET_RUBRIC.to_string(),
        "correct_choice".to_string(),
    ])
    .await;
}

// Free text ---------------------------------------------------------------------------------------

#[tokio::test]
async fn free_text_is_model_graded_and_never_evidence() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;
    let q = ok(&fx, "get_question", json!({"question_id": "q-ft"})).await;
    assert!(
        q["answer_with"]
            .as_str()
            .unwrap()
            .contains("grade_free_text")
    );

    let a = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-ft", "answer": "A ratio compares two quantities."}),
    )
    .await;
    assert_eq!(a["grader"], "model");
    assert_eq!(a["correct"], Json::Null);
    assert_eq!(a["counts_as_evidence"], false);
    assert_eq!(a["mastery"], Json::Null);
    assert_eq!(
        a["key"],
        json!({"kind": "free_text", "rubric": SECRET_RUBRIC})
    );
    assert!(a["next_step"].as_str().unwrap().contains("grade_free_text"));
    let id = a["answer_id"].as_str().unwrap().to_string();

    let g = ok(
        &fx,
        "grade_free_text",
        json!({"answer_id": id, "correct": true}),
    )
    .await;
    assert_eq!(g["counts_as_evidence"], false);
    // Graded once.
    assert_eq!(
        refused(
            &fx,
            "grade_free_text",
            json!({"answer_id": id, "correct": false})
        )
        .await
        .0,
        "not_applied"
    );
    // A Keystone-graded answer cannot be "graded" by the model.
    let k = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-mcq", "answer": "a"}),
    )
    .await;
    assert_eq!(
        refused(
            &fx,
            "grade_free_text",
            json!({"answer_id": k["answer_id"], "correct": true})
        )
        .await
        .0,
        "not_applied"
    );

    // Many correct model grades move nothing.
    for i in 0..5 {
        fx.clock.set(&format!("2026-12-0{}T09:00:00Z", i + 2));
        let a = ok(
            &fx,
            "submit_answer",
            json!({"question_id": "q-ft", "answer": "good"}),
        )
        .await;
        ok(
            &fx,
            "grade_free_text",
            json!({"answer_id": a["answer_id"], "correct": true}),
        )
        .await;
    }
    let why = ok(&fx, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(why["status"], "not_started");
    assert_eq!(why["evidence_count"], 0);
    let p = ok(&fx, "progress", json!({})).await;
    assert_eq!(p["answers"]["model_graded"]["total"], 6);
    assert_eq!(p["answers"]["model_graded"]["correct"], 6);
    assert_eq!(
        p["concepts"]["by_status"]["not_started"], 3,
        "a wrong first answer moves no rung"
    );
}

// The change feed ---------------------------------------------------------------------------------

#[tokio::test]
async fn writes_publish_after_commit_and_a_dashboard_sse_client_hears_them() {
    let fx = fixture().await;
    let mut sub = fx.feed.subscribe();
    seed(&fx).await;
    let kinds = |sub: &mut tokio::sync::broadcast::Receiver<dashboard::Change>| {
        let mut v = Vec::new();
        while let Ok(c) = sub.try_recv() {
            assert_eq!(c.student_id, "ann");
            v.push(c.kind);
        }
        v
    };
    assert_eq!(kinds(&mut sub), [ChangeKind::Graph, ChangeKind::Graph]);
    seed_questions(&fx).await;
    ok(&fx, "get_question", json!({"question_id": "q-mcq"})).await;
    ok(&fx, "why", json!({"concept_id": "fractions"})).await;
    assert_eq!(kinds(&mut sub), [], "reads and questions publish nothing");

    // The dashboard, sharing the manager and the feed, streams the change.
    let app = dashboard::router(fx.manager.clone(), fx.feed.clone());
    let req = Request::get("/api/students/ann/events")
        .header(header::HOST, "127.0.0.1:7878")
        .body(Body::empty())
        .unwrap();
    let mut body = app.oneshot(req).await.unwrap().into_body();
    assert_eq!(next_frame(&mut body).await, ": ready\n\n");

    let a = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-mcq", "answer": "b"}),
    )
    .await;
    assert_eq!(kinds(&mut sub), [ChangeKind::Answer, ChangeKind::Mastery]);
    // By the time a subscriber hears it, the answer is readable (published after commit).
    let id = a["answer_id"].as_str().unwrap().to_string();
    let seen = fx
        .manager
        .with_connection("ann", move |conn| {
            let r = queries::LIST_ANSWERS.run(conn, Default::default())?;
            Ok(format!("{:?}", r.rows).contains(&id))
        })
        .unwrap();
    assert!(seen);
    let mut frames = String::new();
    while !(frames.contains(r#""kind":"answer""#) && frames.contains(r#""kind":"mastery""#)) {
        frames.push_str(&next_frame(&mut body).await);
    }
    assert!(frames.contains("event: change"), "{frames}");
    assert!(frames.contains(r#""kind":"answer""#), "{frames}");
    assert!(frames.contains(r#""kind":"mastery""#), "{frames}");

    ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-num", "answer": "1"}),
    )
    .await;
    assert_eq!(kinds(&mut sub), [ChangeKind::Answer], "no rung moved");
}

async fn next_frame(body: &mut Body) -> String {
    let f = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("no SSE frame within 5 s")
        .expect("stream ended")
        .unwrap();
    String::from_utf8(f.into_data().unwrap().to_vec()).unwrap()
}

// Connections -------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_calls_hold_their_store_through_the_manager_under_eviction_pressure() {
    // Capacity 1 and two students hammered at once: every call gets its store from the manager
    // and holds the StoreConn for the whole request, so a store in use is never evicted (which
    // would fail the next open on the file lock).
    let fx = fixture_with(Opts {
        capacity: 1,
        ..Opts::default()
    })
    .await;
    let bob = connect(&fx.tools, "bob").await;
    for c in [&fx.client, &bob] {
        let r = call_raw(
            c,
            "add_concepts",
            json!({"concepts": [{"id": "fractions", "name": "Fractions"}]}),
        )
        .await;
        assert_eq!(r.is_error, Some(false));
        let r = call_raw(
            c,
            "add_questions",
            json!({"questions": [{"kind": "numeric", "id": "q", "concept_id": "fractions", "prompt": "p", "value": 2}]}),
        )
        .await;
        assert_eq!(r.is_error, Some(false));
    }
    let mut tasks = Vec::new();
    for i in 0..12 {
        let peer = if i % 2 == 0 {
            fx.client.peer().clone()
        } else {
            bob.peer().clone()
        };
        let (name, args) = match i % 3 {
            0 => ("submit_answer", json!({"question_id": "q", "answer": "2"})),
            1 => ("next_to_study", json!({})),
            _ => ("progress", json!({})),
        };
        tasks.push(tokio::spawn(async move {
            let r = call_raw(&peer, name, args).await;
            assert_eq!(
                r.is_error,
                Some(false),
                "{name}: {:?}",
                r.structured_content
            );
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let total = |r: CallToolResult| r.structured_content.unwrap()["answers"]["total"].as_i64();
    let ann = total(call_raw(&fx.client, "progress", json!({})).await);
    let bob = total(call_raw(&bob, "progress", json!({})).await);
    assert_eq!((ann, bob), (Some(2), Some(2)));
}

#[tokio::test]
async fn shutdown_drains_then_refuses_with_shutting_down() {
    let fx = fixture().await;
    seed(&fx).await;
    assert!(fx.tools.drain(Duration::from_secs(5)).await);
    assert_eq!(refused(&fx, "progress", json!({})).await.0, "shutting_down");
    fx.manager.shutdown().unwrap();
}

// Links -------------------------------------------------------------------------------------------

#[tokio::test]
async fn without_a_dashboard_responses_carry_no_links() {
    let fx = fixture_with(Opts {
        links: false,
        ..Opts::default()
    })
    .await;
    seed(&fx).await;
    seed_questions(&fx).await;
    for (name, args) in [
        ("next_to_study", json!({})),
        ("why", json!({"concept_id": "fractions"})),
        (
            "submit_answer",
            json!({"question_id": "q-mcq", "answer": "b"}),
        ),
        ("progress", json!({})),
        ("get_question", json!({"question_id": "q-num"})),
    ] {
        let v = ok(&fx, name, args).await;
        let s = v.to_string();
        assert!(
            !s.contains("\"links\"") && !s.contains("http://"),
            "{name}: {s}"
        );
    }
}

// Embeddings --------------------------------------------------------------------------------------

/// Blocks every embed call until released, to show the sync runs off the request path.
struct Gated {
    inner: HashEmbedder,
    open: Arc<AtomicBool>,
}

impl Embedder for Gated {
    fn contract(&self) -> &EmbeddingContract {
        self.inner.contract()
    }
    fn embed_texts(&self, texts: &[String]) -> keystone::Result<Vec<Vec<f32>>> {
        while !self.open.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.inner.embed_texts(texts)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concepts_are_embedded_in_the_background_never_on_the_request() {
    let hash = HashEmbedder::new(HASH_DIM);
    let open = Arc::new(AtomicBool::new(false));
    let fx = fixture_with(Opts {
        contract: hash.contract().clone(),
        syncer: Some(EmbedderSource::Ready(Arc::new(Gated {
            inner: hash.clone(),
            open: open.clone(),
        }))),
        ..Opts::default()
    })
    .await;
    // The model is stuck, yet add_concepts returns: it only commits the graph change.
    let added = tokio::time::timeout(Duration::from_secs(10), async {
        ok(
            &fx,
            "add_concepts",
            json!({"concepts": [{"id": "fractions", "name": "Fractions", "description": "Parts"}]}),
        )
        .await
    })
    .await
    .expect("add_concepts waited on the model");
    assert_eq!(added["embedding"], "queued");
    assert_eq!(added["new_concepts"][0]["id"], "fractions");
    let vector = |fx: &Fx| {
        fx.manager
            .with_connection("ann", |c| embed::stored_embedding(c, "fractions"))
            .unwrap()
    };
    assert_eq!(vector(&fx), None);
    // Other tools keep working while the sync waits.
    ok(&fx, "next_to_study", json!({})).await;
    open.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    let want = embed::embed(&hash, &[embed::concept_text("Fractions", "Parts")]).unwrap();
    assert_eq!(vector(&fx), Some(want[0].clone()));
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn without_an_embedder_concepts_wait_for_a_later_sync() {
    let fx = fixture().await;
    let added = ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "fractions", "name": "Fractions"}]}),
    )
    .await;
    assert_eq!(added["embedding"], "off");
    assert_eq!(
        fx.manager
            .with_connection("ann", |c| embed::stored_embedding(c, "fractions"))
            .unwrap(),
        None
    );
}

// Guards on the MCP source ------------------------------------------------------------------------

fn mcp_source() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(&p).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

/// Code lines only (comments dropped), so a doc mention does not count.
fn code(src: &str) -> String {
    src.lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_mcp_layer_uses_only_the_safe_entry_points() {
    let files = mcp_source();
    assert!(files.len() >= 5);
    for (name, src) in &files {
        let c = code(src);
        // Answers go through grade::submit_answer (inside mastery::submit_and_evaluate), never
        // the answer queries by name, and keys are never read directly.
        for banned in [
            "SUBMIT_ANSWER",
            "RECORD_ANSWER",
            "READ_QUESTION_KEY",
            "reveal_key",
            "\"submit_answer\")",
            "queries::run(",
            "queries::get(",
            ".query(",
            // Connections only through the StoreManager.
            "Database::open",
            "schema::open",
            "with_connection",
            // Concept writes: the graph change, then the background sync; never an inline
            // embed::add_concepts / update_concept (an uncapped sync on the request path).
            "embed::add_concepts",
            "embed::update_concept",
            "UPDATE_CONCEPT",
        ] {
            assert!(!c.contains(banned), "{name} uses {banned}");
        }
        let connects = c.matches(".connect()").count();
        match name.as_str() {
            "tools.rs" | "sync.rs" | "stdio.rs" => assert!(connects <= 1, "{name}: {connects}"),
            _ => assert_eq!(connects, 0, "{name}"),
        }
        if name != "sync.rs" {
            assert!(!c.contains("sync_embeddings"), "{name} syncs inline");
        }
    }
    // Every concept write in the tools queues a background sync.
    let tools = code(&files.iter().find(|(n, _)| n == "tools.rs").unwrap().1);
    let writes = tools
        .matches("graph::add_concepts(conn, &[], &concepts")
        .count();
    assert_eq!(writes, 1);
    assert!(tools.contains("self.syncer.request(student)"));
}
