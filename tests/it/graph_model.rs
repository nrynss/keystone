//! T1.1 acceptance: the schema applies to a fresh `.rl` and is idempotent on reopen,
//! every query file loads by name, and every query runs on a fixture graph across reopens.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use keystone::grade::{self, Choice, Key, NewQuestion};
use keystone::queries::{self, Params, Query, params, s};
use keystone::relate::{Connection, QueryResult, Value};
use keystone::schema::{self, EmbeddingContract, StoreConfig};
use keystone::{Error, embed, graph, graph_walk, time};

fn names(conn: &mut Connection, show: &str) -> BTreeSet<String> {
    conn.query(&format!("{show} YIELD name RETURN name"))
        .unwrap()
        .rows
        .into_iter()
        .map(|r| match &r[0] {
            Value::String(n) => n.to_string(),
            v => panic!("name {v:?}"),
        })
        .collect()
}

fn count(conn: &mut Connection, q: &str) -> i64 {
    match conn.query(q).unwrap().rows[0][0] {
        Value::Int(n) => n,
        ref v => panic!("count {v:?}"),
    }
}

fn col<'a>(r: &'a QueryResult, row: usize, name: &str) -> &'a Value {
    let i = r
        .header
        .columns
        .iter()
        .position(|c| c == name)
        .unwrap_or_else(|| panic!("no column {name} in {:?}", r.header.columns));
    &r.rows[row][i]
}

fn strs(v: &Value) -> Vec<String> {
    match v {
        Value::List(xs) => xs
            .iter()
            .map(|x| match x {
                Value::String(s) => s.to_string(),
                v => panic!("{v:?}"),
            })
            .collect(),
        v => panic!("not a list: {v:?}"),
    }
}

const EXPECTED_CONSTRAINTS: &[&str] = &[
    "answer_id_unique",
    "concept_id_unique",
    "mastery_change_id_unique",
    "material_id_unique",
    "meta_key_unique",
    "question_id_unique",
    "graph_clock_key_unique",
];
const EXPECTED_INDEXES: &[&str] = &[
    "answer_answered_at",
    "concept_status",
    "concept_text",
    "concept_embedding",
];

#[test]
fn every_query_file_is_registered_and_loads_by_name() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("queries");
    let mut on_disk = BTreeSet::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(
            path.extension().and_then(|e| e.to_str()),
            Some("cypher"),
            "{path:?}"
        );
        let name = path.file_stem().unwrap().to_str().unwrap().to_string();
        let q = queries::get(&name).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(q.text, std::fs::read_to_string(&path).unwrap(), "{name}");
        on_disk.insert(name);
    }
    let registered: BTreeSet<String> = queries::ALL.iter().map(|q| q.name.to_string()).collect();
    assert_eq!(registered.len(), queries::ALL.len(), "duplicate names");
    assert_eq!(on_disk, registered);
    for q in queries::SCHEMA {
        assert!(q.name.starts_with("schema_"), "{}", q.name);
    }
    let schema_files = on_disk.iter().filter(|n| n.starts_with("schema_")).count();
    assert_eq!(schema_files, queries::SCHEMA.len());
    assert!(matches!(
        queries::get("no_such_query"),
        Err(keystone::Error::UnknownQuery(_))
    ));
}

const WALK_EXEMPT: &str = "// walk-exempt:";

/// Every variable-length relationship pattern must be bounded to `*1..12` (or `*0..12`), except
/// two existence checks, exempt by an explicit marker on their line: the cycle check in
/// `create_requires` and the reachability check in `audit_dependents`. The exemption is narrow:
/// it holds only for an unbounded `*1..` walk wrapped in `shortestPath(` inside an `EXISTS {` on
/// the marked line, in those two queries only, once each, and the marker may not appear on any
/// other line.
#[test]
fn every_variable_length_walk_is_bounded() {
    let mut exempt_uses = Vec::new();
    for q in queries::ALL {
        for line in q.text.lines() {
            let marked = line.contains(WALK_EXEMPT);
            let code = line.split("//").next().unwrap();
            let mut rest = code;
            let mut unbounded_in_exists = false;
            while let Some(i) = rest.find("-[") {
                let end = rest[i..].find(']').expect("unclosed [") + i;
                let rel = &rest[i..end];
                if let Some(star) = rel.find('*') {
                    let bound = rel[star..].trim();
                    if bound == "*1..12" || bound == "*0..12" {
                        // bounded: fine
                    } else if bound == "*1.." {
                        let before = &code[..code.len() - rest.len() + i];
                        let in_exists = before.contains("EXISTS {");
                        let shortest = before
                            .rsplit("EXISTS {")
                            .next()
                            .unwrap()
                            .contains("shortestPath(");
                        assert!(
                            marked && in_exists && shortest,
                            "{}: unbounded walk `{rel}]` is allowed only as `EXISTS {{ ... \
                             shortestPath(...) }}` with the `{WALK_EXEMPT}` marker on its line",
                            q.name
                        );
                        unbounded_in_exists = true;
                    } else {
                        panic!("{}: non-standard walk `{rel}]`", q.name);
                    }
                }
                rest = &rest[end..];
            }
            if marked {
                assert!(
                    unbounded_in_exists,
                    "{}: `{WALK_EXEMPT}` on a line with no unbounded EXISTS walk",
                    q.name
                );
                exempt_uses.push(q.name);
            }
        }
    }
    exempt_uses.sort();
    assert_eq!(
        exempt_uses,
        ["audit_dependents", "create_requires"],
        "the exemption is for the cycle check and the dependents audit only"
    );
}

/// Queries never read the clock: every timestamp is a parameter passed from Rust.
#[test]
fn no_query_reads_the_clock() {
    for q in queries::ALL {
        let code = q.code();
        for call in [
            "datetime()",
            "date()",
            "time()",
            "localdatetime()",
            "localtime()",
            "timestamp()",
            "datetime.realtime",
            "datetime.statement",
            "datetime.transaction",
        ] {
            assert!(!code.contains(call), "{}: calls {call}", q.name);
        }
    }
}

#[test]
fn schema_applies_to_fresh_store_and_is_idempotent_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("guide.rl");
    let contract = EmbeddingContract::default();
    let config = StoreConfig {
        embedding: contract.clone(),
        timezone: "Asia/Kolkata".into(),
    };

    let (db, meta) = schema::open(&path, &config).unwrap();
    assert!(path.exists());
    assert_eq!(meta.schema_version, schema::SCHEMA_VERSION);
    assert_eq!(meta.embedding, contract);
    assert_eq!(meta.timezone, "Asia/Kolkata");
    let mut c = db.connect().unwrap();
    let constraints = names(&mut c, "SHOW CONSTRAINTS");
    let indexes = names(&mut c, "SHOW INDEXES");
    for n in EXPECTED_CONSTRAINTS {
        assert!(
            constraints.contains(*n),
            "missing constraint {n}: {constraints:?}"
        );
    }
    for n in EXPECTED_INDEXES {
        assert!(indexes.contains(*n), "missing index {n}: {indexes:?}");
    }
    // Applying again on the same handle changes nothing.
    schema::apply(&mut c, &config).unwrap();
    assert_eq!(names(&mut c, "SHOW CONSTRAINTS"), constraints);
    assert_eq!(names(&mut c, "SHOW INDEXES"), indexes);
    assert_eq!(count(&mut c, "MATCH (m:Meta) RETURN count(m)"), 1);
    drop(c);
    drop(db);

    // Reopen twice, the second time with a different contract: the stored one wins.
    for _ in 0..2 {
        let other = EmbeddingContract {
            model: "other/model".into(),
            dim: 768,
            ..contract.clone()
        };
        let other_config = StoreConfig {
            embedding: other.clone(),
            timezone: "America/New_York".into(),
        };
        let (db, meta) = schema::open(&path, &other_config).unwrap();
        assert_eq!(meta.embedding, contract);
        assert_eq!(meta.timezone, "Asia/Kolkata");
        assert!(meta.check_embedding(&contract).is_ok());
        assert!(matches!(
            meta.check_embedding(&other),
            Err(keystone::Error::EmbeddingMismatch {
                stored_dim: 384,
                dim: 768,
                ..
            })
        ));
        let mut c = db.connect().unwrap();
        assert_eq!(names(&mut c, "SHOW CONSTRAINTS"), constraints);
        assert_eq!(names(&mut c, "SHOW INDEXES"), indexes);
        assert_eq!(count(&mut c, "MATCH (m:Meta) RETURN count(m)"), 1);
        assert_eq!(schema::embedding_contract(&mut c).unwrap(), contract);
    }
}

#[test]
fn constraints_reject_duplicate_ids() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = schema::open(dir.path().join("g.rl"), &StoreConfig::default()).unwrap();
    let mut c = db.connect().unwrap();
    let err = c
        .query("CREATE (:Question {id: 'q'}), (:Question {id: 'q'})")
        .unwrap_err();
    assert!(err.to_string().contains("question_id_unique"), "{err}");
}

/// Runs named queries and records which ones ran, so the test can check it covered them all.
struct Runner<'a> {
    conn: Connection,
    ran: &'a mut HashSet<&'static str>,
}

impl Runner<'_> {
    fn run(&mut self, q: Query, p: Params) -> QueryResult {
        self.ran.insert(q.name);
        // Load by name, not through the constant, to exercise the registry.
        queries::run(&mut self.conn, q.name, p).unwrap_or_else(|e| panic!("{}: {e}", q.name))
    }
}

const NOW: &str = "2026-12-01T09:00:00Z";
const FIXTURE_TZ: &str = "Asia/Kolkata";

fn kind_of(qid: &str) -> &'static str {
    match qid {
        "q-frac-1" => "numeric",
        "q-frac-2" => "mcq",
        "q-ratio-1" => "short_exact",
        "q-rate-1" => "free_text",
        _ => panic!("{qid}"),
    }
}

fn seed(r: &mut Runner) {
    use queries::*;
    let concepts = [
        ("fractions", "Fractions", "Parts of a whole"),
        ("division", "Division", "Splitting into equal groups"),
        ("ratios", "Ratios", "Comparing two quantities"),
        ("percent", "Percentages", "Ratios out of a hundred"),
        ("rates", "Rates", "Ratios with units"),
    ];
    for (id, name, desc) in concepts {
        let res = r.run(
            CREATE_CONCEPT,
            params([
                ("id", s(id)),
                ("name", s(name)),
                ("description", s(desc)),
                ("now", s(NOW)),
            ]),
        );
        assert_eq!(col(&res, 0, "status"), &s("not_started"));
    }
    // Re-adding keeps the original.
    let res = r.run(
        CREATE_CONCEPT,
        params([
            ("id", s("fractions")),
            ("name", s("Renamed")),
            ("description", s("x")),
            ("now", s(NOW)),
        ]),
    );
    assert_eq!(col(&res, 0, "name"), &s("Fractions"));
    // update_concept corrects what create_concept keeps.
    let res = r.run(
        UPDATE_CONCEPT,
        params([
            ("id", s("rates")),
            ("name", s("Rates")),
            ("description", s("Ratios with units, such as speed")),
        ]),
    );
    assert_eq!(
        col(&res, 0, "description"),
        &s("Ratios with units, such as speed")
    );

    for (from, to) in [
        ("ratios", "fractions"),
        ("ratios", "division"),
        ("percent", "ratios"),
        ("rates", "ratios"),
        ("rates", "division"),
    ] {
        let res = r.run(CREATE_REQUIRES, params([("from", s(from)), ("to", s(to))]));
        assert_eq!(res.rows.len(), 1, "{from}->{to}");
    }
    // A cycle, a self-loop and a missing concept write nothing.
    for (from, to) in [
        ("fractions", "percent"),
        ("ratios", "ratios"),
        ("ratios", "nope"),
    ] {
        r.ran.insert(CREATE_REQUIRES.name);
        let res = queries::run(
            &mut r.conn,
            CREATE_REQUIRES.name,
            params([("from", s(from)), ("to", s(to))]),
        );
        assert!(
            matches!(
                res,
                Err(Error::NotApplied {
                    query: "create_requires"
                })
            ),
            "{from}->{to} should be refused"
        );
    }

    r.run(
        CREATE_MATERIAL,
        params([
            ("id", s("ch3")),
            ("title", s("Chapter 3: Ratios")),
            ("source", s("textbook.pdf")),
            ("now", s(NOW)),
        ]),
    );
    for cid in ["ratios", "percent"] {
        let res = r.run(
            LINK_CONCEPT_MATERIAL,
            params([("concept_id", s(cid)), ("material_id", s("ch3"))]),
        );
        assert_eq!(res.rows.len(), 1);
    }

    // Questions and answers go through src/grade.rs, which runs the question and answer queries.
    for q in [
        QUESTIONS_CREATE_MCQ,
        QUESTIONS_CREATE_NUMERIC,
        QUESTIONS_CREATE_SHORT_EXACT,
        QUESTIONS_CREATE_FREE_TEXT,
        SUBMIT_ANSWER,
        RECORD_ANSWER,
        QUESTIONS_GRADE_FREE_TEXT,
    ] {
        r.ran.insert(q.name);
    }
    let choice = |id: &str, text: &str| Choice {
        id: id.into(),
        text: text.into(),
    };
    for (qid, cid, choices, key) in [
        (
            "q-frac-1",
            "fractions",
            vec![],
            Key::Numeric {
                value: 0.5,
                tolerance: 0.01,
            },
        ),
        (
            "q-frac-2",
            "fractions",
            vec![choice("a", "1/3"), choice("b", "1/2"), choice("c", "2/3")],
            Key::Mcq { choice: "b".into() },
        ),
        (
            "q-ratio-1",
            "ratios",
            vec![],
            Key::ShortExact {
                accepted: vec!["3:4".into()],
                case_sensitive: false,
            },
        ),
        (
            "q-rate-1",
            "rates",
            vec![],
            Key::FreeText {
                rubric: "rubric-rate-1".into(),
            },
        ),
    ] {
        let q = NewQuestion {
            id: qid.into(),
            concept_id: cid.into(),
            prompt: format!("Prompt for {qid}"),
            choices,
            key,
        };
        grade::create_question(&mut r.conn, &q, NOW).unwrap();
        assert_eq!(
            grade::get_question(&mut r.conn, qid).unwrap().kind.as_str(),
            kind_of(qid)
        );
    }

    for (aid, qid, verbatim, correct, at) in [
        ("a1", "q-frac-1", "0.5", Some(true), "2026-12-01T10:00:00Z"),
        ("a2", "q-frac-2", "b", Some(true), "2026-12-02T10:00:00Z"),
        ("a3", "q-frac-1", "0.4", Some(false), "2026-12-03T10:00:00Z"),
        (
            "a4",
            "q-rate-1",
            "speed per hour",
            None,
            "2026-12-03T11:00:00Z",
        ),
    ] {
        let a = grade::submit_answer(&mut r.conn, qid, aid, verbatim, at).unwrap();
        assert_eq!(a.correct, correct, "{aid}");
        assert_eq!(a.kind.as_str(), kind_of(qid));
        assert_eq!(a.seq, aid[1..].parse::<i64>().unwrap());
        assert_eq!(a.day, time::local_day(at, FIXTURE_TZ).unwrap());
    }
    grade::grade_free_text(&mut r.conn, "a4", true, NOW).unwrap();

    for (mid, to, at, evidence, reason) in [
        (
            "m1",
            "seen",
            "2026-12-01T10:00:00Z",
            vec!["a1"],
            "first correct answer",
        ),
        (
            "m2",
            "practising",
            "2026-12-02T10:00:00Z",
            vec!["a1", "a2"],
            "score 3",
        ),
        (
            "m3",
            "slipped",
            "2026-12-03T10:00:00Z",
            vec!["a3"],
            "wrong answer",
        ),
        ("m4", "seen", "2026-12-03T10:05:00Z", vec![], "no evidence"),
    ] {
        let n = evidence.len() as i64;
        let res = r.run(
            RECORD_MASTERY_CHANGE,
            params([
                ("id", s(mid)),
                ("concept_id", s("fractions")),
                ("to", s(to)),
                ("at", s(at)),
                ("reason", s(reason)),
                ("evidence", str_list(evidence)),
                ("score", Value::Int(n)),
                ("distinct_questions", Value::Int(n)),
                ("distinct_days", Value::Int(n)),
                ("spread_met", Value::Bool(false)),
                (
                    "cooldown_until",
                    if to == "slipped" {
                        s("2026-12-05T10:00:00Z")
                    } else {
                        Value::Null
                    },
                ),
            ]),
        );
        assert_eq!(res.rows.len(), 1, "{mid}");
        assert_eq!(col(&res, 0, "to"), &s(to));
        assert_eq!(col(&res, 0, "linked"), &Value::Int(n), "{mid}");
    }
}

fn check_reads(r: &mut Runner) {
    use queries::*;
    let res = r.run(LIST_CONCEPTS, Params::new());
    let ids: Vec<_> = (0..res.rows.len())
        .map(|i| col(&res, i, "id").clone())
        .collect();
    assert_eq!(
        ids,
        ["division", "fractions", "percent", "rates", "ratios"].map(s)
    );

    let res = r.run(READ_CONCEPT, params([("id", s("ratios"))]));
    assert_eq!(res.rows.len(), 1);
    let mut pre = strs(col(&res, 0, "prerequisites"));
    pre.sort();
    assert_eq!(pre, ["division", "fractions"]);
    let mut by = strs(col(&res, 0, "required_by"));
    by.sort();
    assert_eq!(by, ["percent", "rates"]);
    assert_eq!(col(&res, 0, "questions"), &Value::Int(1));
    assert_eq!(col(&res, 0, "dependents"), &Value::Int(0));

    let res = r.run(READ_CONCEPT, params([("id", s("fractions"))]));
    assert_eq!(col(&res, 0, "status"), &s("seen"));
    assert_eq!(col(&res, 0, "questions"), &Value::Int(2));

    let res = r.run(LIST_REQUIRES, Params::new());
    assert_eq!(res.rows.len(), 5);

    // The prerequisite walk runs the layer query by name, once per layer.
    r.ran.insert(PREREQUISITE_LAYER.name);
    let got: Vec<_> = graph_walk::concept_prerequisites(&mut r.conn, "percent")
        .unwrap()
        .into_iter()
        .map(|p| (p.id, p.depth))
        .collect();
    assert_eq!(
        got,
        vec![
            ("ratios".to_string(), 1),
            ("division".to_string(), 2),
            ("fractions".to_string(), 2),
        ]
    );
    assert!(
        graph_walk::concept_prerequisites(&mut r.conn, "nope")
            .unwrap()
            .is_empty()
    );
    assert!(
        graph_walk::concept_prerequisites(&mut r.conn, "division")
            .unwrap()
            .is_empty()
    );

    let res = r.run(GET_QUESTION, params([("id", s("q-frac-2"))]));
    assert_eq!(col(&res, 0, "concept_id"), &s("fractions"));
    assert_eq!(strs(col(&res, 0, "choices")).len(), 3);
    assert!(
        !res.header.columns.iter().any(|c| c == "key"),
        "get_question must not return the key"
    );
    assert_eq!(strs(col(&res, 0, "choice_ids")), ["a", "b", "c"]);
    let res = r.run(LIST_QUESTIONS, Default::default());
    assert!(res.rows.len() >= 2);
    assert!(
        !res.header.columns.iter().any(|c| c.starts_with("key")),
        "list_questions must not return a key"
    );
    let res = r.run(READ_QUESTION_KEY, params([("id", s("q-frac-2"))]));
    assert_eq!(col(&res, 0, "key_choice"), &s("b"));
    // Not answered yet: no key.
    let res = r.run(READ_QUESTION_KEY, params([("id", s("q-ratio-1"))]));
    assert!(res.rows.is_empty());
    let res = r.run(QUESTIONS_EVIDENCE, params([("concept_id", s("fractions"))]));
    let ids: Vec<_> = (0..res.rows.len())
        .map(|i| col(&res, i, "id").clone())
        .collect();
    assert_eq!(ids, ["a1", "a2", "a3"].map(s));
    let res = r.run(QUESTIONS_EVIDENCE, params([("concept_id", s("rates"))]));
    assert!(res.rows.is_empty(), "a free-text answer is not evidence");

    let res = r.run(LIST_ANSWERS, Params::new());
    let ids: Vec<_> = (0..res.rows.len())
        .map(|i| col(&res, i, "id").clone())
        .collect();
    assert_eq!(ids, ["a4", "a3", "a2", "a1"].map(s));
    assert_eq!(col(&res, 0, "grader"), &s("model"));
    assert_eq!(col(&res, 0, "correct"), &Value::Bool(true));
    assert_eq!(col(&res, 0, "question_kind"), &s("free_text"));
    assert_eq!(col(&res, 0, "seq"), &Value::Int(4));
    assert_eq!(col(&res, 0, "day"), &s("2026-12-03"));

    let res = r.run(CONCEPT_HISTORY, params([("id", s("fractions"))]));
    let hist: Vec<_> = (0..res.rows.len())
        .map(|i| {
            let mut ev = strs(col(&res, i, "evidence"));
            ev.sort();
            (col(&res, i, "from").clone(), col(&res, i, "to").clone(), ev)
        })
        .collect();
    let seqs: Vec<_> = (0..res.rows.len())
        .map(|i| col(&res, i, "seq").clone())
        .collect();
    assert_eq!(seqs, [5, 6, 7, 8].map(Value::Int));
    assert!(format!("{:?}", col(&res, 2, "cooldown_until")).contains("2026-12-05T10:00:00"));
    assert_eq!(col(&res, 0, "cooldown_until"), &Value::Null);
    assert_eq!(col(&res, 1, "score"), &Value::Int(2));
    assert_eq!(col(&res, 1, "distinct_questions"), &Value::Int(2));
    assert_eq!(col(&res, 1, "distinct_days"), &Value::Int(2));
    assert_eq!(col(&res, 1, "spread_met"), &Value::Bool(false));
    assert_eq!(
        hist,
        vec![
            (s("not_started"), s("seen"), vec!["a1".to_string()]),
            (s("seen"), s("practising"), vec!["a1".into(), "a2".into()]),
            (s("practising"), s("slipped"), vec!["a3".into()]),
            (s("slipped"), s("seen"), vec![]),
        ]
    );

    let res = r.run(META_CHECK_TIMEZONE, params([("timezone", s(FIXTURE_TZ))]));
    assert_eq!(res.rows.len(), 1);
    let res = r.run(META_READ, Params::new());
    assert_eq!(col(&res, 0, "embedding_dim"), &Value::Int(384));
    assert_eq!(col(&res, 0, "embedding_metric"), &s("cosine"));
    assert_eq!(col(&res, 0, "embedding_normalized"), &Value::Bool(true));
    assert_eq!(col(&res, 0, "timezone"), &s(FIXTURE_TZ));
    // 4 answers and 4 mastery changes share one counter.
    assert_eq!(col(&res, 0, "seq"), &Value::Int(8));

    let res = r.run(MASTERY_SUBJECT_START, params([("subject_id", Value::Null)]));
    assert!(format!("{:?}", col(&res, 0, "first_answered_at")).contains("2026-12-01T10:00:00"));
    let res = r.run(MASTERY_ANSWER_TIMESTAMP, params([("id", s("a1"))]));
    assert!(format!("{:?}", col(&res, 0, "answered_at")).contains("2026-12-01T10:00:00"));

    let res = r.run(READ_CONCEPT, params([("id", s("division"))]));
    assert_eq!(col(&res, 0, "review_interval_days"), &Value::Int(3));
    for f in ["last_correct_at", "mastered_at", "slipped_at"] {
        assert_eq!(col(&res, 0, f), &Value::Null, "{f}");
    }

    let res = r.run(NEXT_TO_STUDY, params([("subject_id", Value::Null)]));
    let frontier_ids: Vec<_> = (0..res.rows.len())
        .map(|i| col(&res, i, "id").clone())
        .collect();
    assert_eq!(frontier_ids, ["fractions", "division"].map(s));
    assert_eq!(col(&res, 0, "evidence_count"), &Value::Int(3));
    assert!(
        format!("{:?}", col(&res, 0, "last_practiced_at")).contains("2026-12-03T10:00:00"),
        "{:?}",
        col(&res, 0, "last_practiced_at")
    );
    assert_eq!(col(&res, 1, "evidence_count"), &Value::Int(0));
    assert_eq!(col(&res, 1, "last_practiced_at"), &Value::Null);

    let res = r.run(WHY, params([("id", s("fractions"))]));
    assert_eq!(res.rows.len(), 1);
    assert_eq!(col(&res, 0, "status"), &s("seen"));
    assert_eq!(col(&res, 0, "evidence_count"), &Value::Int(3));
    assert!(
        format!("{:?}", col(&res, 0, "last_practiced_at")).contains("2026-12-03T10:00:00"),
        "{:?}",
        col(&res, 0, "last_practiced_at")
    );
    assert!(strs(col(&res, 0, "prerequisites")).is_empty());
    assert_eq!(strs(col(&res, 0, "required_by")), ["ratios"]);

    let res = r.run(WHY, params([("id", s("ratios"))]));
    assert_eq!(col(&res, 0, "evidence_count"), &Value::Int(0));
    assert_eq!(col(&res, 0, "last_practiced_at"), &Value::Null);
    let mut pre = strs(col(&res, 0, "prerequisites"));
    pre.sort();
    assert_eq!(pre, ["division", "fractions"]);
    let mut by = strs(col(&res, 0, "required_by"));
    by.sort();
    assert_eq!(by, ["percent", "rates"]);

    let res = r.run(WHY, params([("id", s("rates"))]));
    assert_eq!(col(&res, 0, "evidence_count"), &Value::Int(0));
    assert_eq!(col(&res, 0, "last_practiced_at"), &Value::Null);
}

fn ids_of(res: &QueryResult) -> Vec<Value> {
    (0..res.rows.len())
        .map(|i| col(res, i, "id").clone())
        .collect()
}

fn sorted_ids(res: &QueryResult) -> Vec<String> {
    let mut ids: Vec<_> = ids_of(res)
        .into_iter()
        .map(|v| match v {
            Value::String(s) => s.to_string(),
            v => panic!("id {v:?}"),
        })
        .collect();
    ids.sort();
    ids
}

fn tmp_mastery_change(r: &mut Runner, id: &str, concept_id: &str, to: &str) {
    r.run(
        queries::RECORD_MASTERY_CHANGE,
        params([
            ("id", s(id)),
            ("concept_id", s(concept_id)),
            ("to", s(to)),
            ("at", s(NOW)),
            ("reason", s("fixture check")),
            ("evidence", queries::str_list([])),
            ("score", Value::Int(8)),
            ("distinct_questions", Value::Int(2)),
            ("distinct_days", Value::Int(3)),
            ("spread_met", Value::Bool(true)),
            ("cooldown_until", Value::Null),
        ]),
    );
}

/// Read-only queries added after T1.1: the mastery timeline, the duplicate-matching snapshot,
/// the projected frontier and the grading guard. The projected frontier is also checked inside
/// a rolled-back transaction where prerequisites are mastered.
fn check_later_reads(r: &mut Runner) {
    use queries::*;
    let res = r.run(MASTERY_TIMELINE, Params::new());
    assert_eq!(ids_of(&res), ["m1", "m2", "m3", "m4"].map(s));
    let seqs: Vec<_> = (0..res.rows.len())
        .map(|i| col(&res, i, "seq").clone())
        .collect();
    assert_eq!(seqs, [5, 6, 7, 8].map(Value::Int));
    for i in 0..res.rows.len() {
        assert_eq!(col(&res, i, "concept_id"), &s("fractions"));
        assert_eq!(col(&res, i, "name"), &s("Fractions"));
    }
    let moves: Vec<_> = (0..res.rows.len())
        .map(|i| (col(&res, i, "from").clone(), col(&res, i, "to").clone()))
        .collect();
    assert_eq!(
        moves,
        [
            ("not_started", "seen"),
            ("seen", "practising"),
            ("practising", "slipped"),
            ("slipped", "seen"),
        ]
        .map(|(f, t)| (s(f), s(t)))
    );
    assert!(format!("{:?}", col(&res, 2, "cooldown_until")).contains("2026-12-05T10:00:00"));

    // After the embedding sync every concept has a vector over its current text.
    let res = r.run(DUPLICATE_VECTOR_STATE, Params::new());
    assert_eq!(
        ids_of(&res),
        ["division", "fractions", "percent", "rates", "ratios"].map(s)
    );
    for i in 0..res.rows.len() {
        let (Value::String(name), Value::String(desc)) =
            (col(&res, i, "name"), col(&res, i, "description"))
        else {
            panic!("row {i}: name and description are strings");
        };
        assert_eq!(
            col(&res, i, "embedding_text"),
            &s(&embed::concept_text(name, desc)),
            "row {i}"
        );
        assert!(
            matches!(col(&res, i, "embedding"), Value::Vector { .. }),
            "row {i}: {:?}",
            col(&res, i, "embedding")
        );
    }
    assert_eq!(
        col(&res, 3, "embedding_text"),
        &s("Rates: Ratios with units, such as speed")
    );

    // Projecting division as due moves it ahead of fractions (both have 3 dependents), where
    // next_to_study puts the practised fractions first.
    let res = r.run(
        NEXT_TO_STUDY_PROJECTED,
        params([
            ("due", queries::str_list(["division"])),
            ("subject_id", Value::Null),
        ]),
    );
    assert_eq!(ids_of(&res), ["division", "fractions"].map(s));
    assert_eq!(col(&res, 0, "status"), &s("due"));
    assert_eq!(col(&res, 0, "evidence_count"), &Value::Int(0));
    assert_eq!(col(&res, 1, "status"), &s("seen"));
    assert_eq!(col(&res, 1, "evidence_count"), &Value::Int(3));
    // With fractions and division mastered, ratios is the frontier; projecting division as due
    // brings division back and blocks ratios again.
    r.conn.begin().unwrap();
    tmp_mastery_change(r, "m-tmp-proj-1", "fractions", "mastered");
    tmp_mastery_change(r, "m-tmp-proj-2", "division", "mastered");
    let res = r.run(NEXT_TO_STUDY, params([("subject_id", Value::Null)]));
    assert_eq!(ids_of(&res), [s("ratios")]);
    let res = r.run(
        NEXT_TO_STUDY_PROJECTED,
        params([
            ("due", queries::str_list(["division"])),
            ("subject_id", Value::Null),
        ]),
    );
    assert_eq!(ids_of(&res), [s("division")]);
    assert_eq!(col(&res, 0, "status"), &s("due"));
    assert_eq!(col(&res, 0, "dependents"), &Value::Int(3));
    r.conn.rollback().unwrap();

    let res = r.run(GRADE_ALLOWED, Params::new());
    assert_eq!(res.rows.len(), 1);
    assert_eq!(col(&res, 0, "keys_removed"), &Value::Bool(false));
}

fn count_related(r: &mut Runner) -> i64 {
    count(
        &mut r.conn,
        "MATCH (:Concept)-[e:RELATED_TO]->(:Concept) RETURN count(e)",
    )
}

/// The destructive queries, each in a transaction that is rolled back, so the later checks (and
/// the read-only reopen) see the fixture unchanged.
fn check_destructive_writes(r: &mut Runner) {
    use queries::*;
    let answer_keys = "MATCH (k:AnswerKey) RETURN count(k)";
    let has_key = "MATCH (:Question)-[e:HAS_KEY]->(:AnswerKey) RETURN count(e)";
    assert_eq!(count(&mut r.conn, answer_keys), 4);

    // export_remove_keys strips every key and marks the store, which grade_allowed reports.
    r.conn.begin().unwrap();
    let res = r.run(EXPORT_REMOVE_KEYS, Params::new());
    assert_eq!(res.rows.len(), 1);
    assert_eq!(col(&res, 0, "keys_removed"), &Value::Bool(true));
    assert_eq!(count(&mut r.conn, answer_keys), 0);
    assert_eq!(count(&mut r.conn, has_key), 0);
    assert_eq!(count(&mut r.conn, "MATCH (q:Question) RETURN count(q)"), 4);
    let res = r.run(GRADE_ALLOWED, Params::new());
    assert_eq!(col(&res, 0, "keys_removed"), &Value::Bool(true));
    assert!(matches!(
        grade::grade_free_text(&mut r.conn, "a4", true, NOW),
        Err(Error::KeysRemoved)
    ));
    r.conn.rollback().unwrap();
    assert_eq!(count(&mut r.conn, answer_keys), 4);
    assert_eq!(count(&mut r.conn, has_key), 4);
    let res = r.run(GRADE_ALLOWED, Params::new());
    assert_eq!(col(&res, 0, "keys_removed"), &Value::Bool(false));

    // link_related creates one undirected link once; a repeat (either way round) keeps it.
    assert_eq!(count_related(r), 0);
    r.conn.begin().unwrap();
    let link = |r: &mut Runner, from: &str, to: &str| {
        let res = r.run(LINK_RELATED, params([("from", s(from)), ("to", s(to))]));
        assert_eq!(res.rows.len(), 1, "{from}-{to}");
        col(&res, 0, "created").clone()
    };
    assert_eq!(link(r, "fractions", "rates"), Value::Bool(true));
    assert_eq!(link(r, "fractions", "rates"), Value::Bool(false));
    assert_eq!(link(r, "rates", "fractions"), Value::Bool(false));
    assert_eq!(count_related(r), 1);
    // Merge rates into percent: rates has a question, a history entry, a material, links out,
    // in, to percent itself and to a concept percent already links to, and two prerequisites.
    assert_eq!(link(r, "rates", "ratios"), Value::Bool(true));
    assert_eq!(link(r, "percent", "rates"), Value::Bool(true));
    assert_eq!(link(r, "division", "rates"), Value::Bool(true));
    assert_eq!(link(r, "division", "percent"), Value::Bool(true));
    assert_eq!(count_related(r), 5);
    tmp_mastery_change(r, "m-tmp-merge", "rates", "seen");
    let res = r.run(
        LINK_CONCEPT_MATERIAL,
        params([("concept_id", s("rates")), ("material_id", s("ch3"))]),
    );
    assert_eq!(res.rows.len(), 1);
    // Like src/graph.rs, drop the source's REQUIRES edges first (merge_delete does not
    // detach); production then recreates them on the target, which this test omits.
    for to in ["ratios", "division"] {
        let res = r.run(
            DELETE_REQUIRES,
            params([("from", s("rates")), ("to", s(to))]),
        );
        assert_eq!(res.rows.len(), 1, "rates->{to}");
    }

    let args = || params([("source", s("rates")), ("target", s("percent"))]);
    let res = r.run(MERGE_QUESTIONS, args());
    assert_eq!(ids_of(&res), [s("q-rate-1")]);
    let res = r.run(GET_QUESTION, params([("id", s("q-rate-1"))]));
    assert_eq!(col(&res, 0, "concept_id"), &s("percent"));
    let res = r.run(MERGE_HISTORY, args());
    assert_eq!(ids_of(&res), [s("m-tmp-merge")]);
    let res = r.run(CONCEPT_HISTORY, params([("id", s("percent"))]));
    assert_eq!(res.rows.len(), 1);
    let res = r.run(MERGE_MATERIALS, args());
    assert_eq!(ids_of(&res), [s("ch3")]);
    // percent already came from ch3, so the merge keeps a single edge.
    assert_eq!(
        count(
            &mut r.conn,
            "MATCH (:Concept {id: 'percent'})-[e:FROM_MATERIAL]->(:Material {id: 'ch3'}) \
             RETURN count(e)"
        ),
        1
    );
    // Out: rates->ratios becomes percent->ratios. In: fractions->rates becomes
    // fractions->percent; division->rates is dropped, division->percent already existed.
    let res = r.run(MERGE_RELATED_OUT, args());
    assert_eq!(sorted_ids(&res), ["ratios"]);
    let res = r.run(MERGE_RELATED_IN, args());
    assert_eq!(sorted_ids(&res), ["division", "fractions"]);
    let res = r.run(MERGE_RELATED_BETWEEN, args());
    assert_eq!(ids_of(&res), [s("rates")]);
    let pairs = r
        .conn
        .query(
            "MATCH (a:Concept)-[:RELATED_TO]->(b:Concept) RETURN a.id AS a, b.id AS b \
             ORDER BY a, b",
        )
        .unwrap();
    assert_eq!(
        pairs.rows,
        [
            ("division", "percent"),
            ("fractions", "percent"),
            ("percent", "ratios"),
        ]
        .map(|(a, b)| vec![s(a), s(b)])
    );
    // The source's subject edge (#59, from the reopen migration) is deleted explicitly:
    // production merge does the same before its plain DELETE.
    let res = r.run(DELETE_CONCEPT_SUBJECT, params([("concept_id", s("rates"))]));
    assert_eq!(res.rows.len(), 1);
    let res = r.run(MERGE_DELETE, params([("source", s("rates"))]));
    assert_eq!(ids_of(&res), [s("rates")]);
    assert_eq!(
        count(
            &mut r.conn,
            "MATCH (c:Concept {id: 'rates'}) RETURN count(c)"
        ),
        0
    );
    assert_eq!(count(&mut r.conn, "MATCH (c:Concept) RETURN count(c)"), 4);
    r.conn.rollback().unwrap();

    // Rolled back: rates, its question, edges and prerequisites are as seeded.
    assert_eq!(count_related(r), 0);
    assert_eq!(count(&mut r.conn, "MATCH (c:Concept) RETURN count(c)"), 5);
    let res = r.run(GET_QUESTION, params([("id", s("q-rate-1"))]));
    assert_eq!(col(&res, 0, "concept_id"), &s("rates"));
    let res = r.run(LIST_REQUIRES, Params::new());
    assert_eq!(res.rows.len(), 5);
    let res = r.run(MASTERY_TIMELINE, Params::new());
    assert_eq!(res.rows.len(), 4);
}

#[test]
fn open_reopen_and_run_every_query_on_fixture_graph() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.rl");
    let contract = StoreConfig {
        embedding: EmbeddingContract::default(),
        timezone: FIXTURE_TZ.into(),
    };
    let mut ran = HashSet::new();

    {
        let (db, _) = schema::open(&path, &contract).unwrap();
        let mut r = Runner {
            conn: db.connect().unwrap(),
            ran: &mut ran,
        };
        seed(&mut r);
        check_reads(&mut r);
    }
    // Reopen: everything written survives, and the reads give the same answers.
    {
        let (db, _) = schema::open(&path, &contract).unwrap();
        let mut r = Runner {
            conn: db.connect().unwrap(),
            ran: &mut ran,
        };
        check_reads(&mut r);
        // The reopen migrated the seeded (subject-less) concepts: one subject named from
        // the earliest concept's material, every concept linked to it (#59). CREATE_SUBJECT
        // and LINK_ALL_CONCEPTS_TO_SUBJECT ran inside that migration.
        let subs = r.run(queries::LIST_SUBJECTS, Params::new());
        assert_eq!(subs.rows.len(), 1);
        assert_eq!(col(&subs, 0, "id"), &s("chapter-3-ratios"));
        assert_eq!(col(&subs, 0, "name"), &s("Chapter 3: Ratios"));
        assert_eq!(col(&subs, 0, "concepts"), &Value::Int(5));
        let fm = r.run(queries::SUBJECT_FIRST_MATERIAL, Params::new());
        assert_eq!(col(&fm, 0, "title"), &s("Chapter 3: Ratios"));
        let mats = r.run(queries::LIST_MATERIALS, Params::new());
        assert_eq!(mats.rows.len(), 1);
        assert_eq!(col(&mats, 0, "title"), &s("Chapter 3: Ratios"));
        let subj = r.run(queries::CONCEPT_SUBJECT, params([("id", s("rates"))]));
        assert_eq!(col(&subj, 0, "subject_id"), &s("chapter-3-ratios"));
        let qc = r.run(
            queries::COUNT_QUESTIONS_IN_SUBJECT,
            params([("subject_id", s("chapter-3-ratios"))]),
        );
        assert_eq!(col(&qc, 0, "questions"), &Value::Int(4));
        r.ran.insert(queries::CREATE_SUBJECT.name);
        r.ran.insert(queries::LINK_ALL_CONCEPTS_TO_SUBJECT.name);
        // LINK_CONCEPT_SUBJECT links a fresh concept, in a rolled-back transaction.
        r.conn.begin().unwrap();
        r.run(
            queries::CREATE_CONCEPT,
            params([
                ("id", s("tmp-subject")),
                ("name", s("Tmp")),
                ("description", s("tmp")),
                ("now", s(NOW)),
            ]),
        );
        let linked = r.run(
            queries::LINK_CONCEPT_SUBJECT,
            params([
                ("concept_id", s("tmp-subject")),
                ("subject_id", s("chapter-3-ratios")),
            ]),
        );
        assert_eq!(linked.rows.len(), 1);
        r.conn.rollback().unwrap();
        // Concept-graph writes (src/graph.rs) on the reopened store: the dependents recompute,
        // the dependents walk and edge removal. The seed wrote edges with raw queries, so the
        // stored counts are still 0 until the first recompute.
        for q in [
            queries::LIST_DEPENDENTS,
            queries::SET_DEPENDENTS,
            queries::DEPENDENT_LAYER,
            queries::DELETE_REQUIRES,
            queries::BUMP_GRAPH_CLOCK,
        ] {
            r.ran.insert(q.name);
        }
        // Embeddings (src/embed.rs). The seed wrote concepts with raw queries, so none has a
        // vector until the first sync; schema::apply ran the vector index statements.
        for q in [
            queries::VECTOR_CONCEPT_INDEX,
            queries::VECTOR_INDEX_CONFIG,
            queries::VECTOR_EMBEDDING_STATE,
            queries::VECTOR_SET_EMBEDDINGS,
            queries::VECTOR_SEARCH_NEAREST,
            queries::VECTOR_SEARCH_KEYWORD,
            queries::VECTOR_READ_EMBEDDING,
        ] {
            r.ran.insert(q.name);
        }
        let fake = embed::HashEmbedder::with_contract(contract.embedding.clone());
        assert!(
            embed::stored_embedding(&mut r.conn, "fractions")
                .unwrap()
                .is_none()
        );
        let synced = embed::sync_embeddings(&mut r.conn, &fake).unwrap();
        assert_eq!(synced.embedded.len(), 5);
        assert!(
            embed::stored_embedding(&mut r.conn, "fractions")
                .unwrap()
                .is_some()
        );
        let hits = embed::search_concepts(&mut r.conn, &fake, "parts of a whole", 3).unwrap();
        assert_eq!(hits[0].id, "fractions");
        // Hybrid recall (src/recall.rs): the same hit, as one statement with the walk.
        r.ran.insert(queries::RECALL.name);
        let recalled =
            keystone::recall::recall(&mut r.conn, Some(&fake), "parts of a whole", 3, 2, NOW)
                .unwrap();
        assert_eq!(recalled.results[0].id, "fractions");
        let n = graph::change(&mut r.conn, |_| Ok(())).unwrap().1;
        assert_eq!(n, 3, "fractions, division and ratios gain dependents");
        let deps: Vec<_> = graph_walk::concept_dependents(&mut r.conn, "fractions")
            .unwrap()
            .into_iter()
            .map(|d| (d.id, d.depth))
            .collect();
        assert_eq!(
            deps,
            vec![
                ("ratios".to_string(), 1),
                ("percent".to_string(), 2),
                ("rates".to_string(), 2),
            ]
        );
        let res = r.run(queries::LIST_CONCEPTS, Params::new());
        let got: Vec<_> = (0..res.rows.len())
            .map(|i| {
                (
                    col(&res, i, "id").clone(),
                    col(&res, i, "dependents").clone(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("division", 3),
                ("fractions", 3),
                ("percent", 0),
                ("rates", 0),
                ("ratios", 2)
            ]
            .map(|(id, n)| (s(id), Value::Int(n)))
        );
        assert!(graph::remove_requires(&mut r.conn, "rates", "ratios").unwrap());
        assert!(graph::add_requires(&mut r.conn, "rates", "ratios").unwrap() > 0);
        // Every stored count is right, and the graph clock counts the three changes.
        assert!(
            r.run(queries::AUDIT_DEPENDENTS, Params::new())
                .rows
                .is_empty()
        );
        let res = r.run(
            queries::NEXT_TO_STUDY,
            params([("subject_id", Value::Null)]),
        );
        assert_eq!(col(&res, 0, "id"), &s("fractions"));
        assert_eq!(col(&res, 0, "dependents"), &Value::Int(3));
        assert_eq!(col(&res, 1, "id"), &s("division"));
        assert_eq!(col(&res, 1, "dependents"), &Value::Int(3));
        let res = r.run(queries::GRAPH_CLOCK_INIT, Params::new());
        assert_eq!(col(&res, 0, "version"), &Value::Int(3));
        // Schema statements and meta_init, run by name on the reopened store.
        let res = r.run(
            queries::MASTERY_TOUCH_TIMESTAMPS,
            params([
                ("concept_id", s("fractions")),
                ("at", s(NOW)),
                ("set_last_correct", Value::Bool(false)),
                ("set_mastered", Value::Bool(false)),
                ("set_slipped", Value::Bool(false)),
            ]),
        );
        assert_eq!(col(&res, 0, "id"), &s("fractions"));
        let res = r.run(
            queries::MASTERY_SET_REVIEW_INTERVAL,
            params([
                ("concept_id", s("rates")),
                ("review_interval_days", Value::Int(6)),
            ]),
        );
        assert_eq!(col(&res, 0, "review_interval_days"), &Value::Int(6));
        let res = r.run(
            queries::MASTERY_SET_REVIEW_INTERVAL,
            params([
                ("concept_id", s("rates")),
                ("review_interval_days", Value::Int(3)),
            ]),
        );
        assert_eq!(col(&res, 0, "review_interval_days"), &Value::Int(3));
        let res = r.run(
            queries::DUE_FOR_REVIEW,
            params([("now", s(NOW)), ("subject_id", Value::Null)]),
        );
        assert!(res.rows.is_empty());
        r.conn.begin().unwrap();
        r.run(
            queries::RECORD_MASTERY_CHANGE,
            params([
                ("id", s("m-tmp-due")),
                ("concept_id", s("rates")),
                ("to", s("mastered")),
                ("at", s(NOW)),
                ("reason", s("fixture check")),
                ("evidence", keystone::queries::str_list([])),
                ("score", Value::Int(8)),
                ("distinct_questions", Value::Int(2)),
                ("distinct_days", Value::Int(3)),
                ("spread_met", Value::Bool(true)),
                ("cooldown_until", Value::Null),
            ]),
        );
        r.run(
            queries::MASTERY_TOUCH_TIMESTAMPS,
            params([
                ("concept_id", s("rates")),
                ("at", s(NOW)),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(false)),
            ]),
        );
        let res = r.run(
            queries::DUE_FOR_REVIEW,
            params([
                ("now", s("2026-12-04T09:00:00Z")),
                ("subject_id", Value::Null),
            ]),
        );
        assert_eq!(res.rows.len(), 1);
        assert_eq!(col(&res, 0, "id"), &s("rates"));
        assert_eq!(col(&res, 0, "review_interval_days"), &Value::Int(3));
        r.conn.rollback().unwrap();

        // Both warning queries return empty on the baseline fixture, and return ordered rows when
        // prerequisites slip/become due with mastered dependents (verified in a rolled-back tx).
        assert!(r.run(queries::AT_RISK, Params::new()).rows.is_empty());
        assert!(r.run(queries::LOAD_BEARING, Params::new()).rows.is_empty());
        r.conn.begin().unwrap();
        for (mid, cid, to) in [
            ("m-tmp-risk-1", "fractions", "slipped"),
            ("m-tmp-risk-2", "division", "due"),
            ("m-tmp-risk-3", "ratios", "mastered"),
            ("m-tmp-risk-4", "percent", "mastered"),
        ] {
            r.run(
                queries::RECORD_MASTERY_CHANGE,
                params([
                    ("id", s(mid)),
                    ("concept_id", s(cid)),
                    ("to", s(to)),
                    ("at", s(NOW)),
                    ("reason", s("fixture warning check")),
                    ("evidence", keystone::queries::str_list([])),
                    ("score", Value::Int(8)),
                    ("distinct_questions", Value::Int(2)),
                    ("distinct_days", Value::Int(3)),
                    ("spread_met", Value::Bool(true)),
                    ("cooldown_until", Value::Null),
                ]),
            );
        }
        r.run(
            queries::MASTERY_TOUCH_TIMESTAMPS,
            params([
                ("concept_id", s("fractions")),
                ("at", s(NOW)),
                ("set_last_correct", Value::Bool(false)),
                ("set_mastered", Value::Bool(false)),
                ("set_slipped", Value::Bool(true)),
            ]),
        );
        let risk = r.run(queries::AT_RISK, Params::new());
        assert_eq!(risk.rows.len(), 2);
        assert_eq!(col(&risk, 0, "concept_id"), &s("ratios"));
        assert_eq!(col(&risk, 0, "concept_name"), &s("Ratios"));
        assert_eq!(col(&risk, 0, "dependents"), &Value::Int(2));
        assert_eq!(col(&risk, 0, "slipped_id"), &s("fractions"));
        assert_eq!(col(&risk, 0, "slipped_name"), &s("Fractions"));
        assert!(
            format!("{:?}", col(&risk, 0, "slipped_at")).contains("2026-12-01T09:00:00"),
            "{:?}",
            col(&risk, 0, "slipped_at")
        );
        assert_eq!(col(&risk, 1, "concept_id"), &s("percent"));
        assert_eq!(col(&risk, 1, "dependents"), &Value::Int(0));
        assert_eq!(col(&risk, 1, "slipped_id"), &s("fractions"));

        let lb = r.run(queries::LOAD_BEARING, Params::new());
        assert_eq!(lb.rows.len(), 2);
        assert_eq!(col(&lb, 0, "id"), &s("division"));
        assert_eq!(col(&lb, 0, "status"), &s("due"));
        assert_eq!(col(&lb, 0, "dependents"), &Value::Int(3));
        assert_eq!(col(&lb, 1, "id"), &s("fractions"));
        assert_eq!(col(&lb, 1, "status"), &s("slipped"));
        assert_eq!(col(&lb, 1, "dependents"), &Value::Int(3));
        r.conn.rollback().unwrap();
        check_later_reads(&mut r);
        check_destructive_writes(&mut r);
        // Retiring (src/graph.rs): the impact read, retire and restore by name, and the raw
        // edge list merge uses. Fractions retired unblocks its dependents; restoring undoes it.
        r.ran.insert(queries::CONCEPT_RETIRE_IMPACT.name);
        r.ran.insert(queries::RETIRE_CONCEPT.name);
        r.ran.insert(queries::RESTORE_CONCEPT.name);
        r.ran.insert(queries::LIST_REQUIRES_ALL.name);
        let impact = graph::retire_impact(&mut r.conn, "fractions").unwrap();
        assert_eq!(impact.dependents, ["ratios", "percent", "rates"]);
        let retired = graph::retire_concept(&mut r.conn, "fractions", NOW).unwrap();
        assert_eq!(retired.dependents, impact.dependents);
        assert!(retired.retired_at.is_some());
        let listed = r.run(queries::LIST_CONCEPTS, Params::new());
        assert_eq!(
            listed.rows.len(),
            4,
            "retired fractions leaves the concept list"
        );
        let all_edges = r.run(queries::LIST_REQUIRES_ALL, Params::new());
        assert!(!all_edges.rows.is_empty(), "stored edges survive retiring");
        assert!(
            r.run(queries::AUDIT_DEPENDENTS, Params::new())
                .rows
                .is_empty(),
            "stored dependents still audit clean while fractions is retired"
        );
        let restored = graph::restore_concept(&mut r.conn, "fractions").unwrap();
        assert!(restored.restored);
        assert_eq!(restored.dependents, impact.dependents);
        for q in queries::SCHEMA {
            r.run(*q, Params::new());
        }
        let res = r.run(
            queries::META_INIT,
            params([
                ("now", s(NOW)),
                ("schema_version", Value::Int(99)),
                ("embedding_model", s("other")),
                ("embedding_dim", Value::Int(1)),
                ("embedding_metric", s("dot")),
                ("embedding_normalized", Value::Bool(false)),
                ("timezone", s("Europe/Paris")),
            ]),
        );
        assert_eq!(
            col(&res, 0, "schema_version"),
            &Value::Int(schema::SCHEMA_VERSION)
        );
        assert_eq!(col(&res, 0, "timezone"), &s(FIXTURE_TZ));
    }
    // Read-only reopen sees the same graph.
    {
        let (db, meta) = schema::open_read_only(&path).unwrap();
        assert_eq!(meta.schema_version, schema::SCHEMA_VERSION);
        assert_eq!(meta.timezone, FIXTURE_TZ);
        assert_eq!(meta.embedding, contract.embedding);
        let mut c = db.connect().unwrap();
        assert_eq!(count(&mut c, "MATCH (c:Concept) RETURN count(c)"), 5);
        assert_eq!(count(&mut c, "MATCH (a:Answer) RETURN count(a)"), 4);
        assert_eq!(
            count(
                &mut c,
                "MATCH (:MasteryChange)-[e:EVIDENCE]->(:Answer) RETURN count(e)"
            ),
            4
        );
        // The full-text index survives reopening and covers name and description.
        let hits = c
            .query(
                "MATCH (c:Concept) SEARCH c IN (FULLTEXT INDEX concept_text FOR 'whole' LIMIT 5) \
                 RETURN c.id",
            )
            .unwrap();
        assert_eq!(hits.rows, vec![vec![s("fractions")]]);
    }

    let missing: Vec<_> = queries::ALL
        .iter()
        .map(|q| q.name)
        .filter(|n| !ran.contains(n))
        .collect();
    assert!(missing.is_empty(), "queries never run: {missing:?}");
}
