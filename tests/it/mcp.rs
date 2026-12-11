//! T3.1: the MCP study tools, driven by an rmcp client over an in-process transport (the real
//! stdio binary is in `tests/it/mcp_stdio.rs`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt;
use keystone::dashboard::{self, ChangeFeed, ChangeKind};
use keystone::embed::{self, Embedder, HashEmbedder};
use keystone::mcp::guide::{ASSISTANT_CTA, DAILY_RHYTHM, WHAT};
use keystone::mcp::stdio::HASH_DIM;
use keystone::mcp::{EmbedderSource, Ids, Links, StudyServer, SyncOptions, Syncer, Tools};
use keystone::queries;
use keystone::schema::{EmbeddingContract, StoreConfig};
use keystone::store::StoreManager;
use rmcp::model::{CallToolRequestParams, CallToolResult, GetPromptRequestParams, Role};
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
    sync_options: SyncOptions,
    contract: EmbeddingContract,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            capacity: 4,
            links: true,
            syncer: None,
            sync_options: SyncOptions::default(),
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
        Some(src) => Syncer::start_with(manager.clone(), src, o.sync_options),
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

/// The text content, for clients that ignore structured content, is the exact JSON in the
/// first block. When the structured content carries a `dashboard_url`, a second block carries
/// exactly its `Dashboard: <url>` line — and there are no other blocks.
fn assert_text_matches(r: &CallToolResult, v: &Json) {
    let texts: Vec<&str> = r
        .content
        .iter()
        .map(|c| c.as_text().unwrap().text.as_str())
        .collect();
    assert!(!texts.is_empty(), "no text blocks");
    assert_eq!(
        texts[0],
        v.to_string(),
        "first text block is exactly the JSON"
    );
    assert_eq!(serde_json::from_str::<Json>(texts[0]).unwrap(), *v);
    match v.get("dashboard_url").and_then(Json::as_str) {
        Some(url) => {
            assert_eq!(texts.len(), 2, "exactly two text blocks: {texts:?}");
            assert_eq!(texts[1], format!("Dashboard: {url}"));
        }
        None => assert_eq!(texts.len(), 1, "exactly one text block: {texts:?}"),
    }
}

/// Calls a tool that must succeed; returns its structured content.
async fn ok(fx: &Fx, name: &str, args: Json) -> Json {
    let r = call_raw(&fx.client, name, args).await;
    let v = r.structured_content.clone().expect("structured content");
    assert_eq!(r.is_error, Some(false), "{name} failed: {v}");
    assert_text_matches(&r, &v);
    v
}

/// Calls a tool that must be refused; returns `(code, message)`.
async fn refused(fx: &Fx, name: &str, args: Json) -> (String, String) {
    let r = call_raw(&fx.client, name, args).await;
    let v = r.structured_content.clone().expect("structured content");
    assert_eq!(r.is_error, Some(true), "{name} should fail: {v}");
    assert_text_matches(&r, &v);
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
            "add_subject",
            "at_risk",
            "due_for_review",
            "get_question",
            "grade_free_text",
            "help",
            "link_concepts",
            "list_subjects",
            "merge_concepts",
            "next_to_study",
            "progress",
            "recall",
            "remove_concept",
            "restore_concept",
            "submit_answer",
            "unlink_concepts",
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
    ] {
        assert!(concepts.contains(want), "{want} not in {concepts}");
    }
    // Published in the Gemini-compatible subset (src/mcp/schema.rs).
    for gone in ["additionalProperties", "$ref", "$defs", "oneOf", "const"] {
        assert!(!concepts.contains(gone), "{gone} in {concepts}");
    }
    let questions = schema("add_questions");
    for want in [
        "\"anyOf\"",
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
    // Published in the Gemini subset above: maxLength survives, additionalProperties is
    // dropped by the rewrite (src/mcp/schema.rs); strictness is enforced server-side in
    // Rust regardless (deny_unknown_fields), as the schema-refusal cases below prove.
    let help_schema = schema("help");
    assert!(help_schema.contains("\"maxLength\":32"), "{help_schema}");
    assert!(
        !help_schema.contains("additionalProperties"),
        "{help_schema}"
    );
    let info = StudyServer::new(fx.tools.clone(), "ann").get_info();
    let instructions = info.instructions.unwrap();
    assert!(instructions.contains("never count toward mastery"));
    assert!(instructions.contains(DAILY_RHYTHM), "{instructions}");
    assert!(instructions.contains(ASSISTANT_CTA), "{instructions}");
    assert!(instructions.contains("dashboard_url"), "{instructions}");
    assert!(instructions.contains("clickable link"), "{instructions}");
    assert!(
        instructions.contains("whenever you mention their progress"),
        "{instructions}"
    );
    assert!(
        instructions.contains("starting with the first mention"),
        "{instructions}"
    );
    assert!(
        instructions.contains("known to this session"),
        "{instructions}"
    );
    assert!(instructions.contains("Never invent"), "{instructions}");
    // Only the tools and prompts capabilities are advertised: no resources (see
    // docs/mcp.md), completions, logging or anything else.
    let caps = &info.capabilities;
    assert!(caps.tools.is_some(), "tools capability enabled");
    assert!(caps.resources.is_none(), "no resources capability");
    assert!(caps.prompts.is_some(), "prompts capability enabled");
    assert!(caps.completions.is_none(), "no completions capability");
    assert!(caps.logging.is_none(), "no logging capability");
    assert!(caps.experimental.is_none(), "no experimental capability");
    assert!(caps.extensions.is_none(), "no extensions capability");
    assert!(
        caps.extra.is_empty(),
        "unexpected capabilities: {:?}",
        caps.extra
    );
}

/// The landing page's tool reference (`web/src/lib/tools.json`, rendered at `/` and
/// `/help#tools`) is a snapshot of this server's tool list: name, description and
/// annotations must match the router exactly, so the page cannot drift from the tools a
/// client actually gets. The snapshot's `inputs` and `example` fields are authored for
/// the page (the test does not compare input schemas). Display order on the page is
/// alphabetical, as here.
#[tokio::test]
async fn tool_reference_snapshot_matches_the_server() {
    let fx = fixture().await;
    let mut server: Vec<(String, String, Json)> = fx
        .client
        .list_all_tools()
        .await
        .unwrap()
        .iter()
        .map(|t| {
            let a = t
                .annotations
                .as_ref()
                .expect("every tool declares annotations (#78)");
            (
                t.name.to_string(),
                t.description.clone().unwrap_or_default().to_string(),
                json!({
                    "readOnlyHint": a.read_only_hint,
                    "destructiveHint": a.destructive_hint,
                    "idempotentHint": a.idempotent_hint,
                    "openWorldHint": a.open_world_hint,
                }),
            )
        })
        .collect();
    server.sort_by(|a, b| a.0.cmp(&b.0));
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/web/src/lib/tools.json");
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let snapshot: Json = serde_json::from_str(&text).unwrap();
    let mut page: Vec<(String, String, Json)> = snapshot
        .as_array()
        .expect("tools.json is an array")
        .iter()
        .map(|t| {
            (
                t["name"].as_str().expect("tool name").to_string(),
                t["description"]
                    .as_str()
                    .expect("tool description")
                    .to_string(),
                t["annotations"]
                    .as_object()
                    .expect("tool annotations")
                    .clone()
                    .into(),
            )
        })
        .collect();
    page.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        page, server,
        "web/src/lib/tools.json drifted from the server tool list; regenerate its \
         name/description/annotations from list_all_tools (sorted) and keep the authored \
         inputs/example fields"
    );
    assert_eq!(page.len(), 20, "the snapshot lists every tool");
}

/// Every tool's MCP annotations (#78), audited against what the tool actually writes
/// (`src/mcp/tools.rs`): `(name, read_only_hint, destructive_hint, idempotent_hint)`.
/// `open_world_hint` is `false` for every tool (they touch only the student's own
/// store) and no tool sets an annotation `title`, so both are asserted uniformly below.
///
/// * Read-only is true only where the tool writes nothing: `list_subjects`,
///   `get_question`, `why`, `at_risk`, `recall`, `progress` (store reads) and `help`
///   (no store at all). `next_to_study` and `due_for_review` are *not* read-only: on
///   some paths they apply due reviews (`mastery::apply_due_reviews` writes
///   MasteryChanges), and `remove_concept` writes unless `dry_run`. A read-only tool
///   repeated has no effect, so it is also idempotent and never destructive.
/// * Destructive is true only for `merge_concepts`, which deletes the source concept
///   and cannot be undone: the audit criterion is that no existing record is deleted
///   or irreversibly overwritten. `remove_concept` only retires (its questions,
///   answers and history stay, and `restore_concept` reverses it) and
///   `unlink_concepts` removes one prerequisite edge (re-addable with
///   `add_concepts`), so neither meets it.
/// * Idempotent follows the rmcp wording: repeated calls with the same arguments have
///   no additional effect. That holds for the find-or-create and MERGE-on-id writers
///   (`add_material`, `add_subject`, `add_concepts`, `link_concepts`), for
///   `remove_concept`/`restore_concept`/`unlink_concepts` (a repeat is a harmless
///   no-op), and for `next_to_study`/`due_for_review` (a repeat applies no further due
///   transitions; only the `newly_due` report differs). It does not hold for
///   `submit_answer` (a new answer each call), `add_questions` (a repeat is refused
///   `already_exists`, or mints new ids) or `grade_free_text` (a repeat is refused),
///   nor for `merge_concepts` (a repeat finds the source gone).
///
/// Adding a tool without a row here fails this test (the name sets must match), as its
/// annotations must be audited before it ships.
#[tokio::test]
async fn every_tool_declares_the_audited_annotations() {
    const EXPECTED: [(&str, bool, bool, bool); 20] = [
        ("add_concepts", false, false, true),
        ("add_material", false, false, true),
        ("add_questions", false, false, false),
        ("add_subject", false, false, true),
        ("at_risk", true, false, true),
        ("due_for_review", false, false, true),
        ("get_question", true, false, true),
        ("grade_free_text", false, false, false),
        ("help", true, false, true),
        ("link_concepts", false, false, true),
        ("list_subjects", true, false, true),
        ("merge_concepts", false, true, false),
        ("next_to_study", false, false, true),
        ("progress", true, false, true),
        ("recall", true, false, true),
        ("remove_concept", false, false, true),
        ("restore_concept", false, false, true),
        ("submit_answer", false, false, false),
        ("unlink_concepts", false, false, true),
        ("why", true, false, true),
    ];
    let fx = fixture().await;
    let listed = fx.client.list_all_tools().await.unwrap();
    let mut names: Vec<&str> = listed.iter().map(|t| t.name.as_ref()).collect();
    names.sort_unstable();
    let mut wanted: Vec<&str> = EXPECTED.iter().map(|e| e.0).collect();
    wanted.sort_unstable();
    assert_eq!(
        names, wanted,
        "the router's tools and the annotation audit table disagree; audit the new \
         tool's writes and add its row (name, read-only, destructive, idempotent)"
    );
    for t in &listed {
        let (_, read_only, destructive, idempotent) = EXPECTED
            .iter()
            .find(|e| e.0 == t.name)
            .expect("audited above");
        let a = t.annotations.as_ref().unwrap_or_else(|| {
            panic!(
                "{} declares no annotations; every tool must set all four hints (#78)",
                t.name
            )
        });
        assert_eq!(a.title, None, "{}: no annotation title", t.name);
        assert_eq!(
            a.read_only_hint,
            Some(*read_only),
            "{}: readOnlyHint",
            t.name
        );
        assert_eq!(
            a.destructive_hint,
            Some(*destructive),
            "{}: destructiveHint",
            t.name
        );
        assert_eq!(
            a.idempotent_hint,
            Some(*idempotent),
            "{}: idempotentHint",
            t.name
        );
        assert_eq!(a.open_world_hint, Some(false), "{}: openWorldHint", t.name);
    }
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
        ("help", json!({"text": "daily"})),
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

// The student guide: help, getting_started and prompts ------------------------------------------

/// One prompt expanded: its single user-role text message.
async fn prompt_text_of(fx: &Fx, name: &str) -> String {
    let r = fx
        .client
        .get_prompt(GetPromptRequestParams::new(name))
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(r.messages.len(), 1, "{name}: one message");
    assert_eq!(r.messages[0].role, Role::User, "{name}: user role");
    r.messages[0]
        .content
        .as_text()
        .unwrap_or_else(|| panic!("{name}: text content"))
        .text
        .clone()
}

#[tokio::test]
async fn help_returns_the_guide_by_topic_and_opens_no_store() {
    let fx = fixture().await;
    // No topic: the full guide, every section. `ok` also checks the two text blocks and
    // the top-level dashboard_url the MCP layer adds.
    let full = ok(&fx, "help", json!({})).await;
    assert_eq!(full["dashboard_url"], "http://127.0.0.1:7878/students/ann");
    assert_eq!(full["links"]["page"], "http://127.0.0.1:7878/students/ann");
    assert_eq!(full["what"], WHAT);
    assert_eq!(full["start_ways"].as_array().unwrap().len(), 3);
    assert_eq!(full["examples"].as_array().unwrap().len(), 3);
    for (key, want) in [
        ("daily", "at least 3 different days"),
        ("daily", "latest answer on it is wrong"),
        ("mastery", "a score of at least 8"),
        (
            "mastery",
            "Your first correct answer starts a topic; a second correct answer moves it \
             to practising",
        ),
        ("mastery", "never count toward mastery"),
        ("mastery", "topic you have not started that needs it first"),
        ("dashboard", "web page in your browser"),
        ("mistakes", "you can retire it"),
        ("mistakes", "merge it into the right one"),
    ] {
        assert!(
            full[key].as_str().unwrap().contains(want),
            "{key} lacks {want:?}: {}",
            full[key]
        );
    }
    assert_eq!(
        full["topics"],
        json!(["start", "daily", "mastery", "dashboard", "mistakes"])
    );
    // One topic at a time, with its own section's words.
    for (topic, want) in [
        ("start", "Paste material you are studying"),
        ("daily", "A little each day works best"),
        ("mastery", "score of at least 8"),
        ("dashboard", "web page in your browser"),
        ("mistakes", "merge it into the right one"),
    ] {
        let v = ok(&fx, "help", json!({"topic": topic})).await;
        assert_eq!(v["topic"], topic);
        assert_eq!(
            v["links"]["page"], "http://127.0.0.1:7878/students/ann",
            "{topic}: {v}"
        );
        assert!(v.to_string().contains(want), "{topic}: {v}");
    }
    // Case-insensitive, and the start section carries no other section's text.
    let daily = ok(&fx, "help", json!({"topic": "Daily"})).await;
    assert_eq!(daily["topic"], "daily");
    let start = ok(&fx, "help", json!({"topic": "start"})).await;
    assert!(
        !start.to_string().contains("cannot delete"),
        "start leaked another section: {start}"
    );
    // An unknown topic is refused, naming the topics there are.
    let (code, msg) = refused(&fx, "help", json!({"topic": "nope"})).await;
    assert_eq!(code, "invalid_input");
    for t in ["start", "daily", "mastery", "dashboard", "mistakes"] {
        assert!(msg.contains(t), "{msg}");
    }
    // Nothing above touched a store: the data directory is still empty.
    assert_eq!(std::fs::read_dir(fx.dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn help_refuses_a_student_id_validation_would_refuse() {
    let fx = fixture().await;
    // At the tool layer (no MCP session to bind first): a student id validation refuses is
    // refused before the topic is even looked at, with the same code as every other tool.
    for bad in ["", "../x"] {
        let e = fx
            .tools
            .help(bad, keystone::mcp::tools::HelpInput::default())
            .await
            .unwrap_err();
        assert_eq!(e.code, "invalid_id", "{bad:?}: {e}");
    }
    let e = fx
        .tools
        .help(
            "../x",
            keystone::mcp::tools::HelpInput {
                topic: Some("nope".to_string()),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, "invalid_id", "{e}");
    assert_eq!(std::fs::read_dir(fx.dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn getting_started_appears_only_on_an_empty_record() {
    let fx = fixture().await;
    for name in ["progress", "next_to_study", "due_for_review"] {
        let v = ok(&fx, name, json!({})).await;
        let block = &v["getting_started"];
        assert!(
            block.is_object(),
            "{name} has no getting_started block: {v}"
        );
        assert_eq!(block["what"], WHAT, "{name}");
        assert_eq!(block["start_ways"].as_array().unwrap().len(), 3, "{name}");
        assert_eq!(block["examples"].as_array().unwrap().len(), 3, "{name}");
        assert!(
            block["daily"].as_str().unwrap().contains(DAILY_RHYTHM),
            "{name}: {block}"
        );
        // The block's link is the result's top-level dashboard_url, exactly.
        assert_eq!(block["dashboard_url"], v["dashboard_url"], "{name}");
        assert_eq!(
            block["dashboard_url"], "http://127.0.0.1:7878/students/ann",
            "{name}"
        );
    }
    // With topics in the record none of the three carries the block.
    seed(&fx).await;
    for name in ["progress", "next_to_study", "due_for_review"] {
        let v = ok(&fx, name, json!({})).await;
        assert_eq!(
            v.get("getting_started"),
            None,
            "{name} grew a getting_started block on a seeded record: {v}"
        );
    }
    // With no dashboard running the block is still there, just without its link.
    let fx = fixture_with(Opts {
        links: false,
        ..Opts::default()
    })
    .await;
    let v = ok(&fx, "progress", json!({})).await;
    assert!(v["getting_started"].is_object(), "{v}");
    assert_eq!(v["getting_started"].get("dashboard_url"), None, "{v}");
    assert_eq!(v.get("dashboard_url"), None, "{v}");
    assert_eq!(v["getting_started"]["what"], WHAT);
}

#[tokio::test]
async fn prompts_list_with_titles_and_expand_to_instructions() {
    let fx = fixture().await;
    let prompts = fx.client.list_all_prompts().await.unwrap();
    let got: Vec<(&str, Option<&str>)> = prompts
        .iter()
        .map(|p| (p.name.as_str(), p.title.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("start_studying", Some("Start studying a topic")),
            ("todays_review", Some("Today's review")),
            ("what_am_i_stuck_on", Some("What am I stuck on?")),
            ("show_my_progress", Some("Show my progress")),
        ]
    );
    for p in &prompts {
        assert!(p.arguments.is_none(), "{} carries arguments", p.name);
        assert!(
            p.description.as_deref().is_some_and(|d| !d.is_empty()),
            "{} has no description",
            p.name
        );
    }
    let start = prompt_text_of(&fx, "start_studying").await;
    for want in [
        "add_material",
        "add_concepts",
        "add_questions",
        "get_question",
        "at least 3 different days",
    ] {
        assert!(
            start.contains(want),
            "start_studying lacks {want:?}: {start}"
        );
    }
    let today = prompt_text_of(&fx, "todays_review").await;
    for want in [
        "due_for_review",
        "next_to_study",
        "submit_answer",
        ASSISTANT_CTA,
    ] {
        assert!(
            today.contains(want),
            "todays_review lacks {want:?}: {today}"
        );
    }
    let stuck = prompt_text_of(&fx, "what_am_i_stuck_on").await;
    for want in ["recall", "why"] {
        assert!(
            stuck.contains(want),
            "what_am_i_stuck_on lacks {want:?}: {stuck}"
        );
    }
    let progress = prompt_text_of(&fx, "show_my_progress").await;
    for want in ["progress", "due_for_review", "Practising", "Not ready yet"] {
        assert!(
            progress.contains(want),
            "show_my_progress lacks {want:?}: {progress}"
        );
    }
    // An unknown prompt is an error, not an empty expansion.
    let e = fx
        .client
        .get_prompt(GetPromptRequestParams::new("nope"))
        .await
        .unwrap_err();
    let text = e.to_string();
    assert!(text.contains("unknown prompt"), "{text}");
    assert!(text.contains("-32602"), "{text}");
}

/// The guide's surfaces share one source (`src/mcp/guide.rs`): the same sentences, word for
/// word, in the `help` tool, the `getting_started` block, the prompts and the server
/// instructions. Editing one surface without the others fails here.
#[tokio::test]
async fn the_guide_surfaces_do_not_drift() {
    let fx = fixture().await;
    let help = ok(&fx, "help", json!({})).await;
    let empty = ok(&fx, "progress", json!({})).await;
    let started = &empty["getting_started"];
    assert_eq!(help["what"], WHAT);
    assert_eq!(started["what"], help["what"]);
    assert_eq!(started["start_ways"], help["start_ways"]);
    assert_eq!(started["examples"], help["examples"]);
    for surface in [&help["daily"], &started["daily"]] {
        assert!(
            surface.as_str().unwrap().contains(DAILY_RHYTHM),
            "daily text lost the rhythm sentence: {surface}"
        );
    }
    assert_eq!(started["dashboard_url"], help["dashboard_url"]);
    // The prompts reuse the same sentences.
    let start = prompt_text_of(&fx, "start_studying").await;
    assert!(start.contains(DAILY_RHYTHM), "{start}");
    let today = prompt_text_of(&fx, "todays_review").await;
    assert!(today.contains(ASSISTANT_CTA), "{today}");
    // And so do the instructions the server hands every client.
    let server = StudyServer::new(fx.tools.clone(), "ann");
    let instructions = server.get_info().instructions.unwrap();
    assert!(instructions.contains(DAILY_RHYTHM), "{instructions}");
    assert!(instructions.contains(ASSISTANT_CTA), "{instructions}");
    assert!(instructions.contains("clickable link"), "{instructions}");
    assert!(
        instructions.contains("whenever you mention their progress"),
        "{instructions}"
    );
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

/// The correct option id of the leak-test mcq: distinctive, and listed among the options (where
/// it may appear) but never marked as the answer anywhere before the question is answered.
const MCQ_KEY: &str = "kx7-correct";

/// The JSON with every `choices` field removed (the only place an option id may appear).
fn without_choices(v: &Json) -> Json {
    match v {
        Json::Object(m) => Json::Object(
            m.iter()
                .filter(|(k, _)| k.as_str() != "choices")
                .map(|(k, v)| (k.clone(), without_choices(v)))
                .collect(),
        ),
        Json::Array(a) => Json::Array(a.iter().map(without_choices).collect()),
        other => other.clone(),
    }
}

fn keys(v: &Json) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

/// The structured content of a result, after checking the text content says the same (the exact
/// JSON first, plus its `Dashboard: …` block when there is one).
fn structured(r: &CallToolResult) -> Json {
    let v = r.structured_content.clone().expect("structured content");
    assert_text_matches(r, &v);
    v
}

#[tokio::test]
async fn no_tool_output_shows_a_key_before_its_question_is_answered() {
    let fx = fixture().await;
    seed(&fx).await;
    let added = call_raw(
        &fx.client,
        "add_questions",
        json!({"questions": [
            {"kind": "mcq", "id": "q-mcq", "concept_id": "fractions", "prompt": "Which is a half?",
             "choices": [{"id": "zq-wrong", "text": "1/3"}, {"id": MCQ_KEY, "text": SECRET_CHOICE_TEXT}],
             "correct_choice": MCQ_KEY},
            {"kind": "numeric", "id": "q-num", "concept_id": "fractions", "prompt": "Type the number",
             "value": SECRET_NUM, "tolerance": SECRET_TOL},
            {"kind": "short_exact", "id": "q-short", "concept_id": "ratios", "prompt": "Say it",
             "accepted": [SECRET_SHORT]},
            {"kind": "free_text", "id": "q-ft", "concept_id": "ratios", "prompt": "Explain ratios",
             "rubric": SECRET_RUBRIC},
        ]}),
    )
    .await;
    let with_mcq = |mut s: Vec<String>| {
        s.push(MCQ_KEY.to_string());
        s
    };
    let scan = |v: &Json, secrets: &[String]| {
        let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
        if let Some(l) = leaks(&without_choices(v), &secrets) {
            panic!("key leaked: {l}");
        }
    };
    // Negative controls: the scan sees a key, including the mcq key outside the options.
    assert!(leaks(&json!({"k": SECRET_NUM}), &["1234.5678"]).is_some());
    assert!(
        leaks(
            &without_choices(&json!({"choices": [MCQ_KEY], "key": MCQ_KEY})),
            &[MCQ_KEY]
        )
        .is_some()
    );
    let added = structured(&added);
    scan(&added, &with_mcq(all_secrets()));
    // Exactly these fields: nothing else can carry a key.
    for q in added["questions"].as_array().unwrap() {
        assert_eq!(keys(q), ["concept_id", "id", "kind", "links"], "{q}");
    }
    assert_eq!(keys(&added), ["dashboard_url", "links", "questions"]);

    let read_everything = |secrets: Vec<String>| {
        let fx = &fx;
        async move {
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
                (
                    "recall",
                    json!({"text": "fractions ratios percentages", "depth": 4}),
                ),
                (
                    "recall",
                    json!({"text": "Which is a half? Type the number. Say it."}),
                ),
            ] {
                let r = call_raw(&fx.client, name, args.clone()).await;
                assert_eq!(r.is_error, Some(false), "{name}");
                let v = structured(&r);
                scan(&v, &secrets);
                if name == "get_question" {
                    assert_eq!(
                        keys(&v),
                        [
                            "answer_with",
                            "choices",
                            "concept_id",
                            "concept_retired",
                            "concept_retired_at",
                            "dashboard_url",
                            "kind",
                            "links",
                            "prompt",
                            "question_id"
                        ],
                        "{v}"
                    );
                    for c in v["choices"].as_array().unwrap() {
                        assert_eq!(keys(c), ["id", "text"], "{c}");
                    }
                }
            }
            // Refusals carry no key either. A wrong mcq option lists every option id in stored
            // order, the correct one no differently from the others.
            let r = call_raw(
                &fx.client,
                "submit_answer",
                json!({"question_id": "q-mcq", "answer": "zz"}),
            )
            .await;
            assert_eq!(r.is_error, Some(true));
            let v = structured(&r);
            let msg = v["error"].as_str().unwrap();
            assert!(msg.contains(&format!("(zq-wrong, {MCQ_KEY})")), "{msg}");
            let others: Vec<String> = secrets.iter().filter(|s| *s != MCQ_KEY).cloned().collect();
            scan(&v, &others);
            for (name, args) in [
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
                scan(&structured(&r), &secrets);
            }
        }
    };
    read_everything(with_mcq(all_secrets())).await;

    // Answering one question shows its key there and only there.
    let a = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-num", "answer": "1"}),
    )
    .await;
    assert!(leaks(&a, &[&SECRET_NUM.to_string()]).is_some());
    assert!(leaks(&a, &[SECRET_SHORT, SECRET_RUBRIC, MCQ_KEY]).is_none());
    read_everything(with_mcq(vec![
        SECRET_SHORT.to_string(),
        SECRET_RUBRIC.to_string(),
    ]))
    .await;
    // And the mcq key, once answered, is in that answer's result.
    let m = ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-mcq", "answer": "zq-wrong"}),
    )
    .await;
    assert_eq!(m["key"]["correct_choice"], MCQ_KEY);
}

// Parallel writes ---------------------------------------------------------------------------------

/// Runs `n` calls of `name` at once on one student; every one must succeed.
async fn parallel(
    fx: &Fx,
    n: usize,
    name: &'static str,
    args: impl Fn(usize) -> Json,
) -> Vec<Json> {
    let tasks: Vec<_> = (0..n)
        .map(|i| {
            let peer = fx.client.peer().clone();
            let a = args(i);
            tokio::spawn(async move { call_raw(&peer, name, a).await })
        })
        .collect();
    let mut out = Vec::new();
    for t in tasks {
        let r = t.await.unwrap();
        let v = r.structured_content.clone().unwrap();
        assert_eq!(r.is_error, Some(false), "{name}: {v}");
        out.push(v);
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn parallel_writes_on_one_student_all_succeed() {
    // Before the per-student writer lock, about half of these failed with `conflict`. The
    // background sync is on too, so its writes race the tools' (retried with backoff).
    let hash = HashEmbedder::new(HASH_DIM);
    let fx = fixture_with(Opts {
        contract: hash.contract().clone(),
        syncer: Some(EmbedderSource::Ready(Arc::new(hash))),
        ..Opts::default()
    })
    .await;
    seed(&fx).await;
    seed_questions(&fx).await;
    const N: usize = 30;
    parallel(
        &fx,
        N,
        "add_material",
        |i| json!({"id": format!("m{i}"), "title": format!("M{i}")}),
    )
    .await;
    parallel(&fx, N, "add_concepts", |i| {
        json!({"concepts": [{"id": format!("c{i}"), "name": format!("C{i}"),
            "prerequisites": ["fractions"], "materials": [format!("m{i}")]}]})
    })
    .await;
    parallel(&fx, N, "add_questions", |i| {
        json!({"questions": [{"kind": "numeric", "id": format!("n{i}"),
            "concept_id": format!("c{i}"), "prompt": "p", "value": i}]})
    })
    .await;
    let answers = parallel(&fx, N, "submit_answer", |i| {
        if i % 2 == 0 {
            json!({"question_id": format!("n{i}"), "answer": i.to_string()})
        } else {
            json!({"question_id": "q-ft", "answer": format!("answer {i}")})
        }
    })
    .await;
    let free: Vec<String> = answers
        .iter()
        .filter(|a| a["grader"] == "model")
        .map(|a| a["answer_id"].as_str().unwrap().to_string())
        .collect();
    parallel(
        &fx,
        free.len(),
        "grade_free_text",
        |i| json!({"answer_id": free[i], "correct": i % 3 == 0}),
    )
    .await;
    // A mixed batch of every kind of call, reads included.
    let mixed: Vec<(&'static str, Json)> = (0..60)
        .map(|i| match i % 6 {
            0 => ("submit_answer", json!({"question_id": "q-mcq", "answer": "b"})),
            1 => ("add_material", json!({"id": format!("x{i}"), "title": "X"})),
            2 => (
                "add_concepts",
                json!({"concepts": [{"id": format!("x{i}"), "name": "X", "prerequisites": ["ratios"]}]}),
            ),
            3 => ("next_to_study", json!({})),
            4 => ("due_for_review", json!({})),
            _ => ("progress", json!({})),
        })
        .collect();
    let tasks: Vec<_> = mixed
        .into_iter()
        .map(|(name, args)| {
            let peer = fx.client.peer().clone();
            tokio::spawn(async move { (name, call_raw(&peer, name, args).await) })
        })
        .collect();
    for t in tasks {
        let (name, r) = t.await.unwrap();
        assert_eq!(
            r.is_error,
            Some(false),
            "{name}: {:?}",
            r.structured_content
        );
    }
    let p = ok(&fx, "progress", json!({})).await;
    assert_eq!(p["answers"]["total"], N + 10);
    assert_eq!(p["answers"]["model_graded"]["ungraded"], 0);
    assert_eq!(p["concepts"]["total"], 3 + N + 10);
    fx.tools.syncer().wait_idle().await;
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn writers_queue_per_student_and_drain_waits_for_them() {
    let fx = fixture().await;
    // Holding ann's writer lock blocks her writes but not her reads, nor bob's writes.
    let held = fx.tools.writers().lock("ann").await;
    let peer = fx.client.peer().clone();
    let write = tokio::spawn(async move {
        call_raw(
            &peer,
            "add_material",
            json!({"id": "m", "title": "Waiting"}),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!write.is_finished(), "the write did not wait for the lock");
    ok(&fx, "progress", json!({})).await;
    let bob = connect(&fx.tools, "bob").await;
    let r = call_raw(&bob, "add_material", json!({"id": "m", "title": "Bob's"})).await;
    assert_eq!(r.is_error, Some(false));
    // A drain started now waits for the queued write, which then completes.
    let tools = fx.tools.clone();
    let drain = tokio::spawn(async move { tools.drain(Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!drain.is_finished());
    drop(held);
    let r = tokio::time::timeout(Duration::from_secs(10), write)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.is_error, Some(false), "{:?}", r.structured_content);
    assert!(drain.await.unwrap(), "drain timed out");
    assert_eq!(refused(&fx, "progress", json!({})).await.0, "shutting_down");
}

#[tokio::test]
async fn next_and_due_take_the_writer_lock_only_when_a_review_is_due() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;
    // Nothing is due: with ann's writer lock held (a slow write, say), both still answer.
    let held = fx.tools.writers().lock("ann").await;
    let quick = |name: &'static str| {
        let peer = fx.client.peer().clone();
        async move {
            tokio::time::timeout(Duration::from_secs(5), call_raw(&peer, name, json!({})))
                .await
                .unwrap_or_else(|_| panic!("{name} waited for the writer lock"))
        }
    };
    assert_eq!(quick("next_to_study").await.is_error, Some(false));
    assert_eq!(quick("due_for_review").await.is_error, Some(false));
    drop(held);

    // Master fractions (as in the clock test above), then let its review fall due.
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
    }
    assert_eq!(last["mastery"]["status"], "mastered", "{last}");
    let interval = last["mastery"]["review_interval_days"].as_i64().unwrap();
    fx.clock
        .set(&format!("2026-12-{:02}T10:00:00Z", 4 + interval));
    // Now a review is due: the call has to wait for the lock to apply it.
    let held = fx.tools.writers().lock("ann").await;
    let peer = fx.client.peer().clone();
    let due = tokio::spawn(async move { call_raw(&peer, "due_for_review", json!({})).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !due.is_finished(),
        "applied a due review without the writer lock"
    );
    drop(held);
    let r = due.await.unwrap();
    let v = r.structured_content.unwrap();
    assert_eq!(v["newly_due"][0]["concept_id"], "fractions", "{v}");
    // Applied once: the next call finds nothing new and does not need the lock.
    let held = fx.tools.writers().lock("ann").await;
    let v = quick("next_to_study").await.structured_content.unwrap();
    assert_eq!(v["newly_due"], json!([]), "{v}");
    drop(held);
}

#[tokio::test]
async fn the_writer_lock_map_forgets_idle_students() {
    use keystone::mcp::tools::WriterLocks;
    let w = WriterLocks::default();
    let held = w.lock("kept").await;
    for i in 0..3 * WriterLocks::PRUNE_AT {
        drop(w.lock(&format!("s{i}")).await);
        assert!(w.len() <= WriterLocks::PRUNE_AT + 1, "{}", w.len());
    }
    // A held lock survives every prune, and is still the same lock.
    let t = {
        let w = Arc::new(w);
        let w2 = w.clone();
        let t = tokio::spawn(async move { drop(w2.lock("kept").await) });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!t.is_finished(), "a pruned lock let a second writer in");
        t
    };
    drop(held);
    t.await.unwrap();
}

// Input hygiene -----------------------------------------------------------------------------------

#[tokio::test]
async fn materials_and_prerequisites_report_what_is_stored() {
    let fx = fixture().await;
    let mut sub = fx.feed.subscribe();
    let first = ok(
        &fx,
        "add_material",
        json!({"id": "ch1", "title": "Chapter 1"}),
    )
    .await;
    assert_eq!(
        (first["title"].clone(), first["created"].clone()),
        (json!("Chapter 1"), json!(true))
    );
    assert_eq!(sub.try_recv().unwrap().kind, ChangeKind::Graph);
    // Again, with another title: nothing changes, the stored title comes back, nothing published.
    let again = ok(
        &fx,
        "add_material",
        json!({"id": "ch1", "title": "Renamed"}),
    )
    .await;
    assert_eq!(again["title"], "Chapter 1");
    assert_eq!(again["created"], false);
    assert!(sub.try_recv().is_err(), "a no-op published a change");

    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "a", "name": "A"}]}),
    )
    .await;
    let _ = sub.try_recv();
    let dup = ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "b", "name": "B", "prerequisites": ["a", "a"], "materials": ["ch1", "ch1"]}]}),
    )
    .await;
    assert_eq!(
        dup["new_requires"],
        json!([{"concept": "b", "requires": "a"}])
    );
    assert_eq!(dup["existing_requires"], json!([]));
    let _ = sub.try_recv();
    // Re-adding the same concept changes nothing and publishes nothing.
    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "b", "name": "B", "prerequisites": ["a"]}]}),
    )
    .await;
    assert!(sub.try_recv().is_err());
}

#[tokio::test]
async fn control_and_bidi_characters_are_refused_in_one_line_text() {
    let fx = fixture().await;
    seed(&fx).await;
    let q = |prompt: &str, choice: &str| {
        json!({"questions": [{"kind": "mcq", "concept_id": "fractions", "prompt": prompt,
            "choices": [{"id": "a", "text": choice}, {"id": "b", "text": "B"}], "correct_choice": "a"}]})
    };
    for (name, args) in [
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "nul\u{0}name"}]}),
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "two\nlines"}]}),
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "rlo\u{202E}name"}]}),
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x", "description": "a\u{2066}b"}]}),
        ),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "x", "description": "bell\u{7}"}]}),
        ),
        ("add_material", json!({"id": "m", "title": "tab\there"})),
        (
            "add_material",
            json!({"id": "m", "title": "t", "source": "nul\u{0}"}),
        ),
        ("add_questions", q("prompt\u{0}", "A")),
        ("add_questions", q("prompt \u{2069}", "A")),
        ("add_questions", q("prompt", "A\nB")),
        ("add_questions", q("prompt", "\u{202A}A")),
        (
            "submit_answer",
            json!({"question_id": "nope", "answer": "x\u{0}"}),
        ),
    ] {
        let (code, msg) = refused(&fx, name, args.clone()).await;
        assert_eq!(code, "invalid_input", "{name} {args}: {msg}");
        assert!(msg.contains("control character"), "{msg}");
    }
    // Newlines and tabs are fine in multi-line text.
    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "x", "name": "X", "description": "line one\n\tline two\r\n"}]}),
    )
    .await;
    ok(&fx, "add_questions", q("Which one?\nPick a.", "A")).await;
    ok(
        &fx,
        "add_material",
        json!({"id": "m", "title": "T", "source": "p1\n\np2"}),
    )
    .await;
}

#[tokio::test]
async fn refusals_never_echo_a_huge_input() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;
    let huge = "a".repeat(1_000_000);
    for (name, args) in [
        ("why", json!({"concept_id": huge})),
        ("get_question", json!({"question_id": huge})),
        ("add_material", json!({"id": huge, "title": "t"})),
        (
            "submit_answer",
            json!({"question_id": "q-mcq", "answer": "z".repeat(3999)}),
        ),
        (
            "submit_answer",
            json!({"question_id": "q-num", "answer": "9".repeat(3000) + "x"}),
        ),
        (
            "add_questions",
            json!({"questions": [{"kind": huge, "concept_id": "c", "prompt": "p"}]}),
        ),
    ] {
        let r = call_raw(&fx.client, name, args).await;
        assert_eq!(r.is_error, Some(true), "{name}");
        let text = r.content[0].as_text().unwrap().text.clone();
        assert!(text.len() < 1000, "{name}: a {} byte error", text.len());
    }
    let (code, msg) = refused(&fx, "why", json!({"concept_id": huge})).await;
    assert_eq!(code, "invalid_id");
    assert!(msg.contains("(1000000 characters)"), "{msg}");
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
            !s.contains("\"links\"")
                && !s.contains("dashboard_url")
                && !s.contains("Dashboard:")
                && !s.contains("http://"),
            "{name}: {s}"
        );
    }
    // Errors too: no dashboard_url, and the text is exactly the JSON (no Dashboard line).
    let r = call_raw(&fx.client, "why", json!({"concept_id": "nope"})).await;
    assert_eq!(r.is_error, Some(true));
    let v = structured(&r);
    assert_eq!(v["code"], "unknown_concept");
    assert!(v.get("dashboard_url").is_none(), "{v}");
    let text = r.content[0].as_text().unwrap().text.clone();
    assert!(!text.contains("Dashboard:"), "{text}");
}

#[tokio::test]
async fn every_tool_result_carries_the_dashboard_url_and_a_text_line() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;
    const URL: &str = "http://127.0.0.1:7878/students/ann";
    let expect = |r: &CallToolResult| {
        let v = r.structured_content.clone().expect("structured content");
        assert_eq!(r.is_error, Some(false), "{v}");
        assert_eq!(v["dashboard_url"], URL, "{v}");
        // Two text blocks: the exact JSON first, then exactly the Dashboard line.
        let texts: Vec<&str> = r
            .content
            .iter()
            .map(|c| c.as_text().unwrap().text.as_str())
            .collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert_eq!(texts[0], v.to_string());
        assert_eq!(texts[1], format!("Dashboard: {URL}"));
        v
    };
    let mut seen: Vec<&str> = Vec::new();

    // submit_answer + grade_free_text first, so the grade has an answer to grade.
    let a = call_raw(
        &fx.client,
        "submit_answer",
        json!({"question_id": "q-ft", "answer": "A ratio compares two quantities."}),
    )
    .await;
    let a = expect(&a);
    seen.push("submit_answer");
    let id = a["answer_id"].as_str().unwrap().to_string();
    let r = call_raw(
        &fx.client,
        "grade_free_text",
        json!({"answer_id": id, "correct": true}),
    )
    .await;
    let g = expect(&r);
    assert_eq!(g["links"]["page"], URL, "{g}");
    seen.push("grade_free_text");

    for (name, args) in [
        ("add_material", json!({"id": "ch2", "title": "Chapter 2"})),
        (
            "add_concepts",
            json!({"concepts": [
                {"id": "decimals", "name": "Decimals", "prerequisites": ["fractions"], "materials": ["ch1"]},
            ]}),
        ),
        (
            "add_questions",
            json!({"questions": [
                {"kind": "mcq", "id": "q-dec", "concept_id": "decimals", "prompt": "Which is a tenth?",
                 "choices": [{"id": "a", "text": "1/10"}, {"id": "b", "text": "1/100"}], "correct_choice": "a"},
            ]}),
        ),
        ("get_question", json!({"question_id": "q-dec"})),
        (
            "submit_answer",
            json!({"question_id": "q-dec", "answer": "a"}),
        ),
        ("why", json!({"concept_id": "decimals"})),
        ("next_to_study", json!({})),
        ("at_risk", json!({})),
        ("due_for_review", json!({})),
        ("recall", json!({"text": "fractions"})),
        ("progress", json!({})),
        ("help", json!({})),
        (
            "merge_concepts",
            json!({"source": "decimals", "target": "fractions"}),
        ),
        (
            "link_concepts",
            json!({"source": "fractions", "target": "percentages"}),
        ),
        (
            "unlink_concepts",
            json!({"source": "percentages", "target": "ratios"}),
        ),
        ("remove_concept", json!({"concept_id": "percentages"})),
        ("restore_concept", json!({"concept_id": "percentages"})),
    ] {
        let r = call_raw(&fx.client, name, args).await;
        let v = expect(&r);
        // The per-tool links are unchanged: concept pages for concept tools, the student page
        // (== dashboard_url) at the top level of the rest.
        match name {
            "get_question" => {
                assert_eq!(v["links"]["page"], format!("{URL}?concept=decimals"), "{v}")
            }
            "add_questions" => {
                assert_eq!(v["links"]["page"], URL, "{v}");
                assert_eq!(
                    v["questions"][0]["links"]["page"],
                    format!("{URL}?concept=decimals"),
                    "{v}"
                );
            }
            "merge_concepts" | "link_concepts" | "help" => {
                assert_eq!(v["links"]["page"], URL, "{v}");
            }
            _ => {}
        }
        seen.push(name);
    }

    seen.sort_unstable();
    seen.dedup();
    assert_eq!(
        seen,
        [
            "add_concepts",
            "add_material",
            "add_questions",
            "at_risk",
            "due_for_review",
            "get_question",
            "grade_free_text",
            "help",
            "link_concepts",
            "merge_concepts",
            "next_to_study",
            "progress",
            "recall",
            "remove_concept",
            "restore_concept",
            "submit_answer",
            "unlink_concepts",
            "why",
        ]
    );
}

#[tokio::test]
async fn errors_carry_the_dashboard_url_when_the_student_is_known() {
    let fx = fixture().await;
    seed(&fx).await;
    const URL: &str = "http://127.0.0.1:7878/students/ann";
    // A tool's own refusal.
    for (name, args, code) in [
        ("why", json!({"concept_id": "nope"}), "unknown_concept"),
        (
            "get_question",
            json!({"question_id": "nope"}),
            "unknown_question",
        ),
    ] {
        let r = call_raw(&fx.client, name, args).await;
        assert_eq!(r.is_error, Some(true), "{name}");
        let v = structured(&r);
        assert_eq!(v["code"], code, "{v}");
        assert_eq!(v["dashboard_url"], URL, "{v}");
        let texts: Vec<&str> = r
            .content
            .iter()
            .map(|c| c.as_text().unwrap().text.as_str())
            .collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert_eq!(texts[0], v.to_string());
        assert_eq!(texts[1], format!("Dashboard: {URL}"));
    }
    // A refusal before the tool runs (arguments that do not match the schema) carries it too:
    // the student is known, only the arguments are refused.
    let r = fx
        .client
        .call_tool(
            CallToolRequestParams::new("progress")
                .with_arguments(json!({"verbose": true}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    let v = structured(&r);
    assert_eq!(v["code"], "invalid_input", "{v}");
    assert_eq!(v["dashboard_url"], URL, "{v}");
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

/// Rust source without comments (`//` and nested `/* */`), so a doc mention does not count.
/// String-aware, like `Query::code` in src/queries.rs: string literals (with escapes), raw
/// strings (`r#"..."#`) and char literals (`'"'`) are kept whole, a `//` inside them included.
fn code(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut start = 0; // start of the pending run of code to copy
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                out.push_str(&src[start..i]);
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                start = i;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                out.push_str(&src[start..i]);
                let mut depth = 0;
                while i < b.len() {
                    if b[i..].starts_with(b"/*") {
                        depth += 1;
                        i += 2;
                    } else if b[i..].starts_with(b"*/") {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push(' ');
                start = i;
            }
            b'r' if (b.get(i + 1) == Some(&b'"') || b.get(i + 1) == Some(&b'#'))
                && !(i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) =>
            {
                let mut j = i + 1;
                while b.get(j) == Some(&b'#') {
                    j += 1;
                }
                if b.get(j) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                let hashes = j - i - 1;
                let close: Vec<u8> = std::iter::once(b'"')
                    .chain(std::iter::repeat_n(b'#', hashes))
                    .collect();
                i = j + 1;
                while i < b.len() && !b[i..].starts_with(&close) {
                    i += 1;
                }
                i = (i + close.len()).min(b.len());
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
            }
            // A char literal ('"', '\'', '\\'), not a lifetime ('a).
            b'\'' if b.get(i + 2) == Some(&b'\'') && b.get(i + 1) != Some(&b'\\') => i += 3,
            b'\'' if b.get(i + 1) == Some(&b'\\') => {
                i += 3;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
                i = (i + 1).min(b.len());
            }
            _ => i += 1,
        }
    }
    out.push_str(&src[start..]);
    out
}

#[test]
fn the_source_scan_reads_strings_and_comments_correctly() {
    let src = r##"let a = "http://x"; // .connect() in a comment
let b = '"'; let c = ".connect()"; /* .connect() /* nested */ still */ x.connect();
let d = r#"a " // b"#; let e = '\''; fn f<'a>(s: &'a str) {} // .query(
let g = "esc \" // not a comment"; y.query(
"##;
    let c = code(src);
    assert!(c.contains(r#""http://x""#), "{c}");
    assert!(c.contains(r##"r#"a " // b"#"##), "{c}");
    assert!(c.contains(r#""esc \" // not a comment""#), "{c}");
    assert!(!c.contains("in a comment") && !c.contains("nested") && !c.contains("still"));
    // One .connect() in a string literal (kept: banned strings are matched too), one in code.
    assert_eq!(c.matches(".connect()").count(), 2, "{c}");
    assert_eq!(c.matches(".query(").count(), 1, "{c}");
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
            "tools.rs" | "sync.rs" | "stdio.rs" => assert_eq!(connects, 1, "{name}"),
            _ => assert_eq!(connects, 0, "{name}"),
        }
        if name != "sync.rs" {
            assert!(!c.contains("sync_embeddings"), "{name} syncs inline");
        }
    }
    // Every concept write in the tools queues a background sync.
    let tools = code(&files.iter().find(|(n, _)| n == "tools.rs").unwrap().1);
    let writes = tools.matches("graph::add_concepts_in_subject(").count();
    assert_eq!(writes, 1);
    assert!(tools.contains("self.syncer.request(student)"));
}

// Recall (T5.3) -----------------------------------------------------------------------------------

/// The hash embedder, ready at once, on a store made for it.
fn hash_opts() -> Opts {
    let hash = HashEmbedder::new(HASH_DIM);
    Opts {
        contract: hash.contract().clone(),
        syncer: Some(EmbedderSource::Ready(Arc::new(hash))),
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_finds_hits_and_their_prerequisites_through_the_tool() {
    let fx = fixture_with(hash_opts()).await;
    seed(&fx).await;
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    let r = ok(&fx, "recall", json!({"text": "stuck on percentages"})).await;
    assert_eq!(r["search"], "hybrid", "{r}");
    assert_eq!((&r["limit"], &r["depth"]), (&json!(10), &json!(2)));
    let rows = r["results"].as_array().unwrap();
    let ids: Vec<&str> = rows
        .iter()
        .map(|x| x["concept_id"].as_str().unwrap())
        .collect();
    // Fractions holds up two concepts, Ratios one: both not started, so Fractions ranks first.
    assert_eq!(ids, ["percentages", "fractions", "ratios"], "{r}");
    assert_eq!(rows[0]["why"], "direct_hit");
    assert_eq!(rows[0]["reason"], "direct hit");
    assert_eq!(rows[0]["depth"], 0);
    // One of the two content terms (`stuck`, `percentages`) is in Percentages: keyword 0.5,
    // and the vector signal adds to it.
    assert_eq!(rows[0]["signals"]["keyword"], 0.5);
    assert_eq!(rows[0]["signals"]["matched_terms"], 1);
    assert!(rows[0]["signals"]["cosine"].as_f64().unwrap() > 0.0);
    assert!(rows[0]["signals"]["vector"].as_f64().unwrap() > 0.0);
    assert!(rows[0]["signals"]["keyword_score"].as_f64().unwrap() > 0.0);
    let relevance = rows[0]["relevance"].as_f64().unwrap();
    assert!(relevance > 0.5 && relevance <= 1.0, "{r}");
    assert_eq!(rows[0]["anchor"], rows[0]["relevance"]);
    assert_eq!(rows[0]["prerequisite_of"], json!([]));
    assert_eq!(rows[0]["via"], Json::Null);
    assert!(
        r["scoring"]
            .as_str()
            .unwrap()
            .contains("anchor x structure")
    );
    assert_eq!(rows[1]["why"], "prerequisite");
    assert_eq!(
        rows[1]["reason"],
        "prerequisite of Percentages (depth 2, via Ratios)"
    );
    assert_eq!(
        rows[1]["prerequisite_of"],
        json!([{"id": "percentages", "name": "Percentages"}])
    );
    assert_eq!(rows[1]["via"], json!({"id": "ratios", "name": "Ratios"}));
    assert_eq!(rows[1]["depth"], 2);
    assert_eq!(rows[2]["reason"], "prerequisite of Percentages (depth 1)");
    assert_eq!(rows[2]["depth"], 1);
    // A walk-only concept ranks on its structure, as far as its hit is relevant.
    for row in &rows[1..] {
        assert_eq!(row["relevance"], 0.0);
        assert_eq!(row["signals"]["cosine"], Json::Null);
        assert_eq!(row["anchor"].as_f64().unwrap(), relevance);
        let score = row["score"].as_f64().unwrap();
        let structure = row["structure"].as_f64().unwrap();
        assert!((score - 0.5 * relevance * structure).abs() < 1e-12, "{row}");
    }
    assert_eq!(
        rows[0]["links"]["page"],
        "http://127.0.0.1:7878/students/ann?concept=percentages"
    );
    // Bounds: depth 1 stops at ratios, depth 0 is the hits alone, limit cuts the list.
    let d1 = ok(&fx, "recall", json!({"text": "percentages", "depth": 1})).await;
    assert_eq!(d1["results"].as_array().unwrap().len(), 2, "{d1}");
    let d0 = ok(&fx, "recall", json!({"text": "percentages", "depth": 0})).await;
    assert_eq!(d0["results"].as_array().unwrap().len(), 1, "{d0}");
    let l1 = ok(&fx, "recall", json!({"text": "percentages", "limit": 1})).await;
    assert_eq!(l1["results"][0]["concept_id"], "percentages");
    assert_eq!(l1["results"].as_array().unwrap().len(), 1);
    // Nothing matched: an empty list and a note.
    let none = ok(&fx, "recall", json!({"text": "photosynthesis"})).await;
    assert_eq!(none["results"], json!([]));
    assert_eq!(none["note"], "nothing matched");
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn recall_refuses_empty_long_and_control_text_and_out_of_range_bounds() {
    let fx = fixture().await;
    seed(&fx).await;
    for (args, code) in [
        (json!({"text": ""}), "invalid_input"),
        (json!({"text": "   "}), "invalid_input"),
        (json!({"text": "x".repeat(1001)}), "input_too_large"),
        (json!({"text": "rates\u{0007}"}), "invalid_input"),
        (json!({"text": "two\nlines"}), "invalid_input"),
        (json!({"text": "nul\u{0000}"}), "invalid_input"),
        (json!({"text": "bidi \u{202E}"}), "invalid_input"),
        (json!({"text": "rates", "limit": 0}), "invalid_input"),
        (json!({"text": "rates", "limit": 51}), "invalid_input"),
        (json!({"text": "rates", "depth": 5}), "invalid_input"),
        (json!({"text": "rates", "extra": 1}), "invalid_input"),
    ] {
        let (got, msg) = refused(&fx, "recall", args.clone()).await;
        assert_eq!(got, code, "{args}: {msg}");
        assert!(msg.len() < 600, "{msg}");
    }
    // 1000 characters is accepted.
    ok(&fx, "recall", json!({"text": "y".repeat(1000)})).await;
}

#[tokio::test]
async fn recall_without_an_embedder_is_keyword_and_graph() {
    // `--embedder none`: no model, concepts unembedded; recall still finds and walks.
    let fx = fixture().await;
    seed(&fx).await;
    let r = ok(&fx, "recall", json!({"text": "ratios"})).await;
    assert_eq!(r["search"], "keyword");
    assert_eq!(
        r["note"],
        "no embedder is configured (--embedder none): keyword and graph only"
    );
    let ids: Vec<&str> = r["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["concept_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["ratios", "fractions"], "{r}");
    assert_eq!(r["results"][0]["signals"]["cosine"], Json::Null);
    assert_eq!(r["results"][0]["signals"]["vector"], 0.0);
    assert!(
        r["results"][0]["signals"]["keyword_score"]
            .as_f64()
            .unwrap()
            > 0.0
    );
}

#[tokio::test]
async fn recall_takes_no_writer_lock() {
    let fx = fixture().await;
    seed(&fx).await;
    // Hold ann's writer lock: recall, a read, still answers.
    let _held = fx.tools.writers().lock("ann").await;
    let r = tokio::time::timeout(
        Duration::from_secs(10),
        ok(&fx, "recall", json!({"text": "fractions"})),
    )
    .await
    .expect("recall waited for the writer lock");
    assert_eq!(r["results"][0]["concept_id"], "fractions");
}

// Retrying failed syncs ---------------------------------------------------------------------------

/// Fails while `fail_left` is above zero (counting it down), then embeds like the hash embedder.
/// Counts every call.
struct Flaky {
    inner: HashEmbedder,
    fail_left: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

impl Embedder for Flaky {
    fn contract(&self) -> &EmbeddingContract {
        self.inner.contract()
    }
    fn embed_texts(&self, texts: &[String]) -> keystone::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let failing = self
            .fail_left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if failing {
            return Err(keystone::Error::Embedding("flaky failure".into()));
        }
        self.inner.embed_texts(texts)
    }
}

struct FlakyFx {
    fx: Fx,
    fail_left: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

async fn flaky_fixture(fail: usize, max_retries: u32) -> FlakyFx {
    let options = SyncOptions {
        retry_every: Duration::from_millis(50),
        max_retries,
    };
    flaky_fixture_with(fail, options, Opts::default().capacity).await
}

async fn flaky_fixture_with(fail: usize, sync_options: SyncOptions, capacity: usize) -> FlakyFx {
    let hash = HashEmbedder::new(HASH_DIM);
    let fail_left = Arc::new(AtomicUsize::new(fail));
    let calls = Arc::new(AtomicUsize::new(0));
    let fx = fixture_with(Opts {
        contract: hash.contract().clone(),
        syncer: Some(EmbedderSource::Ready(Arc::new(Flaky {
            inner: hash,
            fail_left: fail_left.clone(),
            calls: calls.clone(),
        }))),
        sync_options,
        capacity,
        ..Opts::default()
    })
    .await;
    FlakyFx {
        fx,
        fail_left,
        calls,
    }
}

fn stored_vector(fx: &Fx, id: &str) -> Option<Vec<f32>> {
    fx.manager
        .with_connection("ann", |c| embed::stored_embedding(c, id))
        .unwrap()
}

fn hash_vector(name: &str, description: &str) -> Vec<f32> {
    embed::embed(
        &HashEmbedder::new(HASH_DIM),
        &[embed::concept_text(name, description)],
    )
    .unwrap()
    .remove(0)
}

/// Waits (at most 10 s) until `f` holds.
async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out: {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_sync_is_retried_on_a_later_tick_without_a_new_request() {
    let FlakyFx { fx, calls, .. } = flaky_fixture(1, 5).await;
    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "fractions", "name": "Fractions", "description": "Parts"}]}),
    )
    .await;
    // The first sync fails: the concept has no vector and the student is on the retry list.
    eventually("the first sync ran", || calls.load(Ordering::SeqCst) >= 1).await;
    // The retry tick (50 ms) syncs it again, with no request from any tool.
    eventually("the retry embedded the concept", || {
        stored_vector(&fx, "fractions").is_some()
    })
    .await;
    assert_eq!(
        stored_vector(&fx, "fractions"),
        Some(hash_vector("Fractions", "Parts"))
    );
    eventually("a success clears the retry list", || {
        fx.tools.syncer().retrying().is_empty()
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one failure, one retry");
    // Nothing is left to retry, so nothing runs again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_concept_left_by_a_failed_sync_is_found_by_its_text_and_retried() {
    // Both concepts are embedded; then one is renamed behind the syncer's back (the raw query,
    // no sync), so its embedding_text no longer matches its text. The next sync fails; the retry
    // finds exactly that concept by its text and re-embeds it.
    let FlakyFx {
        fx,
        fail_left,
        calls,
    } = flaky_fixture(0, 5).await;
    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [
            {"id": "fractions", "name": "Fractions", "description": "Parts"},
            {"id": "ratios", "name": "Ratios", "prerequisites": ["fractions"]},
        ]}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    assert_eq!(
        stored_vector(&fx, "fractions"),
        Some(hash_vector("Fractions", "Parts"))
    );
    let ratios = stored_vector(&fx, "ratios");
    assert!(ratios.is_some());
    fx.manager
        .with_connection("ann", |c| {
            queries::UPDATE_CONCEPT.run(
                c,
                queries::params([
                    ("id", queries::s("fractions")),
                    ("name", queries::s("Fractions")),
                    ("description", queries::s("Parts of a whole")),
                ]),
            )
        })
        .unwrap();
    // Recall still finds it by its new words while its vector is stale.
    let r = ok(&fx, "recall", json!({"text": "whole"})).await;
    assert_eq!(r["results"][0]["concept_id"], "fractions", "{r}");
    // The next sync fails (as a write that lost its conflict retries would).
    let before = calls.load(Ordering::SeqCst);
    fail_left.store(1, Ordering::SeqCst);
    fx.tools.syncer().request("ann");
    eventually(
        "the sync failed and the retry re-embedded the stale concept",
        || stored_vector(&fx, "fractions") == Some(hash_vector("Fractions", "Parts of a whole")),
    )
    .await;
    // One failed call and one retry, each embedding only the stale concept.
    assert_eq!(calls.load(Ordering::SeqCst), before + 2);
    assert_eq!(stored_vector(&fx, "ratios"), ratios);
    eventually("a success clears the retry list", || {
        fx.tools.syncer().retrying().is_empty()
    })
    .await;
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_are_bounded() {
    // A model that always fails: one sync plus max_retries (2) retries, then the student is
    // dropped from the retry list until its next request.
    let FlakyFx { fx, calls, .. } = flaky_fixture(usize::MAX, 2).await;
    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "fractions", "name": "Fractions"}]}),
    )
    .await;
    eventually("three syncs ran", || calls.load(Ordering::SeqCst) >= 3).await;
    eventually("the student was dropped from the retry list", || {
        fx.tools.syncer().retrying().is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "1 sync + 2 retries, then no more"
    );
    assert_eq!(stored_vector(&fx, "fractions"), None);
    // A new request starts over.
    fx.tools.syncer().request("ann");
    eventually("a new request syncs again", || {
        calls.load(Ordering::SeqCst) >= 4
    })
    .await;
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_retries_zero_never_retries() {
    let FlakyFx { fx, calls, .. } = flaky_fixture(usize::MAX, 0).await;
    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "fractions", "name": "Fractions"}]}),
    )
    .await;
    eventually("the sync ran", || calls.load(Ordering::SeqCst) >= 1).await;
    eventually("the student is not kept for a retry", || {
        fx.tools.syncer().retrying().is_empty()
    })
    .await;
    // Many retry ticks (50 ms) later: still the one call.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "0 retries means none");
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_never_creates_a_store() {
    // Capacity 1, so opening bob's store evicts ann's; a slow retry tick, so ann's file can be
    // deleted while she is still on the retry list.
    let FlakyFx { fx, calls, .. } = flaky_fixture_with(
        1,
        SyncOptions {
            retry_every: Duration::from_millis(500),
            max_retries: 5,
        },
        1,
    )
    .await;
    ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "fractions", "name": "Fractions"}]}),
    )
    .await;
    eventually("ann's sync failed and she waits for a retry", || {
        fx.tools.syncer().retrying() == [("ann".to_string(), 0)]
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // A read of bob's (no sync request) evicts ann's store; then ann's file goes.
    let bob = connect(&fx.tools, "bob").await;
    assert_eq!(
        call_raw(&bob, "progress", json!({})).await.is_error,
        Some(false)
    );
    let ann_files: Vec<_> = std::fs::read_dir(fx.dir.path())
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("ann.rl"))
        .collect();
    assert!(!ann_files.is_empty());
    for f in ann_files {
        std::fs::remove_file(f.path()).unwrap();
    }
    // The retry tick finds no store: nothing to sync, ann leaves the retry list, and no file is
    // made.
    eventually("the retry dropped ann", || {
        fx.tools.syncer().retrying().is_empty()
    })
    .await;
    assert!(
        !fx.dir.path().join("ann.rl").exists(),
        "the retry recreated ann's store"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "nothing was embedded");
    // A request for a student who never had a store does not make one either.
    fx.tools.syncer().request("ghost");
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    assert!(!fx.dir.path().join("ghost.rl").exists());
    assert!(fx.tools.syncer().retrying().is_empty());
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_with_another_models_embedder_is_keyword_and_graph_with_a_note() {
    // The guide's contract is the hash model's; the server's embedder claims bge's.
    let fx = fixture_with(Opts {
        contract: HashEmbedder::new(HASH_DIM).contract().clone(),
        syncer: Some(EmbedderSource::Ready(Arc::new(
            HashEmbedder::with_contract(EmbeddingContract::default()),
        ))),
        ..Opts::default()
    })
    .await;
    seed(&fx).await;
    let r = ok(&fx, "recall", json!({"text": "ratios"})).await;
    assert_eq!(r["search"], "keyword", "{r}");
    assert_eq!(
        r["note"],
        "the server's embedder is not the model this guide was embedded with: keyword and graph \
         only"
    );
    let ids: Vec<&str> = r["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["concept_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["ratios", "fractions"], "{r}");
    assert_eq!(r["results"][0]["signals"]["cosine"], Json::Null);
    fx.tools.syncer().stop(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn merge_and_link_are_available_through_mcp() {
    let fx = fixture().await;
    seed(&fx).await;
    ok(&fx, "add_questions", json!({"questions":[{"kind":"numeric", "id":"q-merge", "concept_id":"fractions", "prompt":"Number?", "value":1234.5678}]})).await;
    ok(
        &fx,
        "submit_answer",
        json!({"question_id":"q-merge", "answer":"1234.5678"}),
    )
    .await;
    let linked = ok(
        &fx,
        "link_concepts",
        json!({"source":"fractions", "target":"percentages"}),
    )
    .await;
    assert_eq!(linked["created"], true);
    let retry = ok(
        &fx,
        "link_concepts",
        json!({"source":"percentages", "target":"fractions"}),
    )
    .await;
    assert_eq!(retry["created"], false);
    let merged = ok(
        &fx,
        "merge_concepts",
        json!({"source":"fractions", "target":"ratios"}),
    )
    .await;
    assert_eq!(merged["target"], "ratios");
    assert!(!merged.to_string().contains("1234.5678"));
    let question = ok(&fx, "get_question", json!({"question_id":"q-merge"})).await;
    assert!(!question.to_string().contains("1234.5678"));
    assert_eq!(question["concept_id"], "ratios");

    let store = fx.manager.store("ann").unwrap();
    let mut conn = store.connect().unwrap();
    let n = conn.query("MATCH (:Concept) RETURN count(*)").unwrap();
    assert_eq!(n.rows[0][0], keystone::relate::Value::Int(2));
    let history = conn
        .query("MATCH (:MasteryChange)-[:OF]->(:Concept {id:'ratios'}) RETURN count(*)")
        .unwrap();
    assert_eq!(history.rows[0][0], keystone::relate::Value::Int(1));
    let evidence = conn.query("MATCH (:MasteryChange)-[:OF]->(:Concept {id:'ratios'}), (:MasteryChange)-[:EVIDENCE]->(:Answer) RETURN count(*)").unwrap();
    assert_eq!(evidence.rows[0][0], keystone::relate::Value::Int(1));
    let answers = conn.query("MATCH (:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(:Concept {id:'ratios'}) RETURN count(*)").unwrap();
    assert_eq!(answers.rows[0][0], keystone::relate::Value::Int(1));
    let links = conn
        .query("MATCH (:Concept)-[:RELATED_TO]->(:Concept) RETURN count(*)")
        .unwrap();
    assert_eq!(links.rows[0][0], keystone::relate::Value::Int(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_concepts_suggests_duplicates_without_merging() {
    let fx = fixture_with(hash_opts()).await;
    ok(&fx, "add_concepts", json!({"concepts":[{"id":"a", "name":"Equivalent fractions", "description":"Parts of a whole"}]})).await;
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    let added = ok(&fx, "add_concepts", json!({"concepts":[{"id":"b", "name":"Equivalent fractions", "description":"Parts of a whole"}]})).await;
    assert_eq!(added["duplicate_search"], "available");
    assert_eq!(added["duplicate_candidates"][0]["candidate_id"], "a");
    assert_eq!(added["duplicate_candidates"][0]["concept_id"], "b");
    assert!(
        added["duplicate_candidates"][0]["similarity"]
            .as_f64()
            .unwrap()
            > 0.99
    );
    let store = fx.manager.store("ann").unwrap();
    let mut conn = store.connect().unwrap();
    assert_eq!(
        conn.query("MATCH (:Concept) RETURN count(*)").unwrap().rows[0][0],
        keystone::relate::Value::Int(2)
    );
}

/// Review Finding 5 (#59): duplicate candidates stay inside the new concepts' subject —
/// a cross-subject "duplicate" could never be merged, so it is not proposed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_candidates_stay_within_the_new_concepts_subject() {
    let fx = fixture_with(hash_opts()).await;
    let dup = |id: &str, subject: &str| json!({"subject": subject, "concepts":[{"id":id, "name":"Equivalent fractions", "description":"Parts of a whole"}]});
    ok(&fx, "add_concepts", dup("a", "Alpha")).await;
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    // The identical concept in Beta: the Alpha original is not proposed.
    let in_beta = ok(&fx, "add_concepts", dup("b", "Beta")).await;
    assert_eq!(in_beta["duplicate_search"], "available");
    assert_eq!(in_beta["duplicate_candidates"], json!([]), "{in_beta}");
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    // The identical concept in Alpha: the Alpha original still is.
    let in_alpha = ok(&fx, "add_concepts", dup("c", "Alpha")).await;
    assert_eq!(in_alpha["duplicate_search"], "available");
    assert!(
        in_alpha["duplicate_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["concept_id"] == "c" && c["candidate_id"] == "a"),
        "{in_alpha}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn candidate_lookup_does_not_block_committed_add_when_model_stalls() {
    let hash = HashEmbedder::new(HASH_DIM);
    let open = Arc::new(AtomicBool::new(true));
    let fx = fixture_with(Opts {
        contract: hash.contract().clone(),
        syncer: Some(EmbedderSource::Ready(Arc::new(Gated {
            inner: hash,
            open: open.clone(),
        }))),
        ..Opts::default()
    })
    .await;
    ok(
        &fx,
        "add_concepts",
        json!({"concepts":[{"id":"a", "name":"Fractions"}]}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    open.store(false, Ordering::SeqCst);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        ok(
            &fx,
            "add_concepts",
            json!({"concepts":[{"id":"b", "name":"Fractions"}]}),
        ),
    )
    .await;
    let retry = tokio::time::timeout(
        Duration::from_secs(2),
        ok(
            &fx,
            "add_concepts",
            json!({"concepts":[{"id":"a", "name":"Fractions"}]}),
        ),
    )
    .await;
    open.store(true, Ordering::SeqCst);
    assert_eq!(
        retry.expect("retry performed candidate inference")["duplicate_search"],
        "available"
    );
    let result = result.expect("candidate inference held up the committed write");
    assert_eq!(result["duplicate_search"], "unavailable");
    assert_eq!(result["new_concepts"][0]["id"], "b");
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn candidates_are_filtered_before_result_limit() {
    let fx = fixture_with(hash_opts()).await;
    ok(
        &fx,
        "add_concepts",
        json!({"concepts":[{"id":"old", "name":"Fractions"}]}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), fx.tools.syncer().wait_idle())
        .await
        .unwrap();
    let concepts: Vec<_> = (0..25)
        .map(|i| json!({"id":format!("new-{i}"), "name":"Fractions"}))
        .collect();
    let result = ok(&fx, "add_concepts", json!({"concepts":concepts})).await;
    assert_eq!(result["duplicate_search"], "available");
    assert!(
        result["duplicate_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["concept_id"] == "new-0" && c["candidate_id"] == "old")
    );
}

#[tokio::test]
async fn per_store_quotas_preserve_existing_concepts_and_isolate_students() {
    let fx = fixture().await;
    fx.tools.set_quotas(1, 1, 1).unwrap();
    let concept = json!({"concepts":[{"id":"one","name":"One"}]});
    ok(&fx, "add_concepts", concept.clone()).await;
    ok(&fx, "add_concepts", concept).await;
    assert_eq!(
        refused(
            &fx,
            "add_concepts",
            json!({"concepts":[{"id":"two","name":"Two"}]})
        )
        .await
        .0,
        "quota_exceeded"
    );
    let question = json!({"questions":[{"kind":"free_text","id":"q1","concept_id":"one","prompt":"Explain","rubric":"Reason"}]});
    ok(&fx, "add_questions", question).await;
    assert_eq!(refused(&fx, "add_questions", json!({"questions":[{"kind":"free_text","id":"q2","concept_id":"one","prompt":"Explain","rubric":"Reason"}]})).await.0, "quota_exceeded");
    ok(
        &fx,
        "submit_answer",
        json!({"question_id":"q1","answer":"One"}),
    )
    .await;
    assert_eq!(
        refused(
            &fx,
            "submit_answer",
            json!({"question_id":"q1","answer":"Two"})
        )
        .await
        .0,
        "quota_exceeded"
    );
    let other = connect(&fx.tools, "bob").await;
    let result = call_raw(
        &other,
        "add_concepts",
        json!({"concepts":[{"id":"other","name":"Other"}]}),
    )
    .await;
    assert_eq!(result.is_error, Some(false));
}

#[tokio::test]
async fn logical_bytes_refuse_atomic_tool_batch_and_keep_reads_working() {
    let fx = fixture().await;
    fx.manager.set_quotas(10, 128 * 1024).unwrap();
    ok(
        &fx,
        "add_concepts",
        json!({"concepts":[{"id":"seed","name":"Seed"}]}),
    )
    .await;
    let batch: Vec<_> = (0..100).map(|n| json!({"id": format!("c{n}"), "name": format!("Concept {n}"), "description": "x".repeat(4000)})).collect();
    let (code, _) = refused(&fx, "add_concepts", json!({"concepts": batch})).await;
    assert_eq!(code, "quota_exceeded");
    let count = fx
        .tools
        .with_store("ann", |conn| {
            Ok(queries::LIST_CONCEPTS
                .run(conn, Default::default())?
                .rows
                .len())
        })
        .await
        .unwrap();
    assert_eq!(count, 1, "the rejected batch must leave the seed alone");
}

/// A store another `Database` holds (Relate's own lock, the one a `serve --stdio` process holds)
/// is refused with the typed `store_in_use`, not `internal`, and the message names no path.
#[tokio::test]
async fn a_store_held_elsewhere_is_store_in_use() {
    let fx = fixture().await;
    ok(&fx, "progress", json!({})).await; // fx.manager now holds ann's store open
    let other = Arc::new(StoreManager::new(fx.dir.path(), 4, StoreConfig::default()).unwrap());
    let tools = Arc::new(Tools::new(
        other.clone(),
        ChangeFeed::new(),
        fx.clock.clock(),
        Ids::new("u"),
        None,
        Syncer::disabled(),
    ));
    let elsewhere = Fx {
        dir: tempfile::tempdir().unwrap(),
        manager: other.clone(),
        feed: ChangeFeed::new(),
        tools: tools.clone(),
        clock: fx.clock.clone(),
        client: connect(&tools, "ann").await,
    };
    let path = fx.dir.path().to_string_lossy().into_owned();
    for (name, args) in [
        ("progress", json!({})),
        (
            "add_concepts",
            json!({"concepts": [{"id": "x", "name": "X", "description": "x"}]}),
        ),
    ] {
        let (code, msg) = refused(&elsewhere, name, args).await;
        assert_eq!(code, "store_in_use", "{name}: {msg}");
        assert_eq!(
            msg,
            "this student's store is open in another Keystone process; \
             close that session or use its dashboard"
        );
        assert!(!msg.contains(&path), "{msg}");
    }
    assert_eq!(other.cached(), 0);
    // Once the holder lets go, the same tools open it.
    fx.manager.shutdown().unwrap();
    ok(&elsewhere, "progress", json!({})).await;
}

// Retiring, restoring and unlinking (issue #53) ----------------------------------------------

#[tokio::test]
async fn retiring_a_topic_unblocks_dependents_and_restore_brings_it_back() {
    let fx = fixture().await;
    seed(&fx).await;
    seed_questions(&fx).await;
    // One correct answer on fractions, so it has evidence and a rung to keep.
    ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-mcq", "answer": "b"}),
    )
    .await;

    let why_ratios = |v: &Json| {
        v["blocking"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let v = ok(&fx, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(why_ratios(&v), ["fractions"]);

    // Dry run: the full impact, and nothing changes.
    let dry = ok(
        &fx,
        "remove_concept",
        json!({"concept_id": "fractions", "dry_run": true}),
    )
    .await;
    assert_eq!(dry["dry_run"], true);
    assert_eq!(
        dry["retired"], false,
        "a dry run on a live topic reports its current state"
    );
    assert_eq!(dry["retired_at"], Json::Null);
    assert_eq!(dry["dependents"], json!(["ratios", "percentages"]));
    assert_eq!(dry["dependents_count"], 2);
    assert_eq!(dry["questions_count"], 2);
    assert_eq!(dry["answers_count"], 1);
    assert!(dry["warning"].as_str().unwrap().contains("ratios"));
    let v = ok(&fx, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(why_ratios(&v), ["fractions"], "a dry run wrote nothing");

    // Real run: same impact, and fractions stops holding ratios back.
    let done = ok(&fx, "remove_concept", json!({"concept_id": "fractions"})).await;
    assert_eq!(done["retired"], true);
    assert_eq!(done["dry_run"], false);
    assert_eq!(done["already_retired"], false);
    assert_eq!(done["retired_at"], DAY1);
    assert_eq!(done["dependents"], dry["dependents"]);
    assert_eq!(done["questions_count"], dry["questions_count"]);
    assert_eq!(done["answers_count"], dry["answers_count"]);

    let v = ok(&fx, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(why_ratios(&v), Vec::<String>::new());
    assert_eq!(v["retired"], false);
    let v = ok(&fx, "why", json!({"concept_id": "fractions"})).await;
    assert_eq!(v["retired"], true);
    assert_eq!(v["retired_at"], DAY1);
    assert_eq!(v["status"], "seen", "stored status and history kept");
    assert_eq!(v["evidence_count"], 1);
    assert_eq!(v["blocking"].as_array().unwrap().len(), 0);

    let v = ok(&fx, "next_to_study", json!({})).await;
    let ids: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["concept_id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&"ratios") && !ids.contains(&"fractions"),
        "{ids:?}"
    );

    let v = ok(&fx, "progress", json!({})).await;
    assert_eq!(v["concepts"]["total"], 2);
    assert_eq!(v["concepts"]["retired"], 1);
    assert_eq!(v["concepts"]["by_status"]["seen"], 0);
    assert_eq!(v["questions"], 2, "fractions' questions leave the count");
    assert_eq!(v["answers"]["total"], 0, "and so does its answer");

    let v = ok(&fx, "recall", json!({"text": "parts of a whole"})).await;
    assert!(
        !v["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["concept_id"] == "fractions"),
        "recall excludes the retired topic: {v}"
    );

    // Its questions can still be read by id, but nothing new attaches to the retired topic.
    let v = ok(&fx, "get_question", json!({"question_id": "q-mcq"})).await;
    assert_eq!(v["concept_retired"], true);
    let (code, _) = refused(
        &fx,
        "submit_answer",
        json!({"question_id": "q-num", "answer": "1"}),
    )
    .await;
    assert_eq!(code, "concept_retired");
    let (code, _) = refused(
        &fx,
        "add_questions",
        json!({"questions": [{"kind": "numeric", "id": "q-new", "concept_id": "fractions", "prompt": "?", "value": 1.0}]}),
    )
    .await;
    assert_eq!(code, "concept_retired");
    let (code, _) = refused(
        &fx,
        "link_concepts",
        json!({"source": "fractions", "target": "percentages"}),
    )
    .await;
    assert_eq!(code, "concept_retired");
    let (code, _) = refused(
        &fx,
        "merge_concepts",
        json!({"source": "fractions", "target": "ratios"}),
    )
    .await;
    assert_eq!(code, "concept_retired");

    // Retiring again is an idempotent no-op; unknown ids are refused by both tools.
    let again = ok(&fx, "remove_concept", json!({"concept_id": "fractions"})).await;
    assert_eq!(again["already_retired"], true);
    assert_eq!(again["retired_at"], DAY1);
    let dry_retired = ok(
        &fx,
        "remove_concept",
        json!({"concept_id": "fractions", "dry_run": true}),
    )
    .await;
    assert_eq!(
        dry_retired["retired"], true,
        "a dry run on a retired topic says so"
    );
    assert_eq!(dry_retired["already_retired"], true);
    assert_eq!(dry_retired["retired_at"], DAY1);
    for (name, args) in [
        ("remove_concept", json!({"concept_id": "nope"})),
        ("restore_concept", json!({"concept_id": "nope"})),
    ] {
        let (code, _) = refused(&fx, name, args).await;
        assert_eq!(code, "unknown_concept", "{name}");
    }

    // Restore brings it and its blocking straight back; answers work again.
    let v = ok(&fx, "restore_concept", json!({"concept_id": "fractions"})).await;
    assert_eq!(v["restored"], true);
    assert_eq!(v["dependents"], json!(["ratios", "percentages"]));
    let v = ok(&fx, "restore_concept", json!({"concept_id": "fractions"})).await;
    assert_eq!(v["restored"], false, "restoring a live topic is a no-op");
    let v = ok(&fx, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(why_ratios(&v), ["fractions"]);
    ok(
        &fx,
        "submit_answer",
        json!({"question_id": "q-num", "answer": SECRET_NUM.to_string()}),
    )
    .await;

    // Re-adding a retired id restores it, keeping the stored name.
    ok(&fx, "remove_concept", json!({"concept_id": "ratios"})).await;
    let v = ok(
        &fx,
        "add_concepts",
        json!({"concepts": [{"id": "ratios", "name": "Ratios Renamed"}]}),
    )
    .await;
    assert_eq!(v["restored_concepts"][0]["id"], "ratios");
    assert_eq!(v["new_concepts"].as_array().unwrap().len(), 0);
    assert_eq!(v["existing_concepts"].as_array().unwrap().len(), 0);
    let v = ok(&fx, "why", json!({"concept_id": "ratios"})).await;
    assert_eq!(v["name"], "Ratios");
    assert_eq!(v["retired"], false);

    // Unlink removes one prerequisite link; a repeat is a harmless no-op, RELATED_TO stays.
    ok(
        &fx,
        "link_concepts",
        json!({"source": "fractions", "target": "percentages"}),
    )
    .await;
    let v = ok(
        &fx,
        "unlink_concepts",
        json!({"source": "percentages", "target": "ratios"}),
    )
    .await;
    assert_eq!(v["removed"], true);
    let v = ok(
        &fx,
        "unlink_concepts",
        json!({"source": "percentages", "target": "ratios"}),
    )
    .await;
    assert_eq!(v["removed"], false);
    let v = ok(&fx, "why", json!({"concept_id": "percentages"})).await;
    assert_eq!(v["direct_prerequisites"].as_array().unwrap().len(), 0);
    let related = fx
        .manager
        .with_connection("ann", |conn| {
            let r = conn.query("MATCH ()-[:RELATED_TO]->() RETURN count(*)")?;
            Ok(matches!(&r.rows[0][0], keystone::relate::Value::Int(1)))
        })
        .unwrap();
    assert!(related, "the related link is untouched by unlink");
    let (code, _) = refused(
        &fx,
        "unlink_concepts",
        json!({"source": "percentages", "target": "nope"}),
    )
    .await;
    assert_eq!(code, "unknown_concept");
    let (code, _) = refused(
        &fx,
        "unlink_concepts",
        json!({"source": "ratios", "target": "ratios"}),
    )
    .await;
    assert_eq!(code, "self_requires");
}
