//! Review-fix tests: cycle checks of any length, polynomial prerequisite walks, answer-key
//! isolation, time handling, query guards, schema versioning and ordering.

use std::time::{Duration, Instant};

use super::common::col;
use keystone::grade::{self, Choice, Key, Kind, NewQuestion, Submitted};
use keystone::queries::{self, Params, Query, params, s, str_list};
use keystone::relate::{Connection, Database, QueryResult, Value};
use keystone::schema::{self, EmbeddingContract, StoreConfig};
use keystone::{Error, graph_walk, time};

const NOW: &str = "2026-12-01T09:00:00Z";

struct Store {
    _dir: tempfile::TempDir,
    db: Database,
    conn: Connection,
}

fn store_with(config: &StoreConfig) -> Store {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = schema::open(dir.path().join("t.rl"), config).unwrap();
    let conn = db.connect().unwrap();
    Store {
        _dir: dir,
        db,
        conn,
    }
}

fn store() -> Store {
    store_with(&StoreConfig::default())
}

impl Store {
    fn concept(&mut self, id: &str) {
        queries::CREATE_CONCEPT
            .run_applied(
                &mut self.conn,
                params([
                    ("id", s(id)),
                    ("name", s(id)),
                    ("description", s("d")),
                    ("now", s(NOW)),
                ]),
            )
            .unwrap();
    }

    fn requires(&mut self, from: &str, to: &str) -> bool {
        match queries::CREATE_REQUIRES
            .run(&mut self.conn, params([("from", s(from)), ("to", s(to))]))
        {
            Ok(_) => true,
            Err(Error::NotApplied { .. }) => false,
            Err(e) => panic!("{e}"),
        }
    }

    /// A question of `kind` with a standard key: numeric 17 (exact), mcq options a and b with
    /// key b, short_exact "key", free_text rubric "rubric".
    fn question(&mut self, id: &str, concept: &str, kind: &str) {
        let (choices, key) = match kind {
            "numeric" => (
                vec![],
                Key::Numeric {
                    value: 17.0,
                    tolerance: 0.0,
                },
            ),
            "mcq" => (
                vec![
                    Choice {
                        id: "a".into(),
                        text: "A".into(),
                    },
                    Choice {
                        id: "b".into(),
                        text: "B".into(),
                    },
                ],
                Key::Mcq { choice: "b".into() },
            ),
            "short_exact" => (
                vec![],
                Key::ShortExact {
                    accepted: vec!["key".into()],
                    case_sensitive: false,
                },
            ),
            "free_text" => (
                vec![],
                Key::FreeText {
                    rubric: "rubric".into(),
                },
            ),
            k => panic!("{k}"),
        };
        let q = NewQuestion {
            id: id.into(),
            concept_id: concept.into(),
            prompt: "prompt".into(),
            choices,
            key,
        };
        grade::create_question(&mut self.conn, &q, NOW).unwrap();
    }

    /// Raw `submit_answer` parameters: a correct answer (17) to a numeric question.
    fn answer_params(id: &str, question: &str, at: &str) -> Params {
        params([
            ("id", s(id)),
            ("question_id", s(question)),
            ("verbatim", s("17")),
            ("answered_at", s(at)),
            ("choice", Value::Null),
            ("number", Value::Float(17.0)),
            ("exact", Value::Null),
            ("folded", Value::Null),
        ])
    }

    /// Submits the correct answer to a question made by [`Store::question`].
    fn answer(&mut self, id: &str, question: &str, at: &str) -> Submitted {
        let verbatim = match grade::get_question(&mut self.conn, question).unwrap().kind {
            Kind::Numeric => "17",
            Kind::Mcq => "b",
            Kind::ShortExact => "key",
            Kind::FreeText => "free text",
        };
        grade::submit_answer(&mut self.conn, question, id, verbatim, at).unwrap()
    }

    fn change_params(id: &str, concept: &str, to: &str, evidence: &[&str]) -> Params {
        params([
            ("id", s(id)),
            ("concept_id", s(concept)),
            ("to", s(to)),
            ("at", s(NOW)),
            ("reason", s("r")),
            ("evidence", str_list(evidence.iter().copied())),
            ("score", Value::Int(1)),
            ("distinct_questions", Value::Int(1)),
            ("distinct_days", Value::Int(1)),
            ("spread_met", Value::Bool(false)),
            ("cooldown_until", Value::Null),
        ])
    }

    fn count(&mut self, q: &str) -> i64 {
        match self.conn.query(q).unwrap().rows[0][0] {
            Value::Int(n) => n,
            ref v => panic!("{v:?}"),
        }
    }
}

// 1. Cycle check ------------------------------------------------------------------------------

#[test]
fn cycles_of_any_length_are_refused() {
    let mut st = store();
    // A 14-node chain c0 -> c1 -> ... -> c13 (13 edges), deeper than the old *1..12 bound.
    for i in 0..14 {
        st.concept(&format!("c{i}"));
    }
    for i in 0..13 {
        assert!(st.requires(&format!("c{i}"), &format!("c{}", i + 1)));
    }
    assert!(!st.requires("c13", "c0"), "14-cycle accepted");
    assert!(!st.requires("c12", "c0"), "13-cycle accepted");
    assert!(!st.requires("c13", "c1"), "13-cycle accepted");
    let err = queries::CREATE_REQUIRES
        .run_applied(&mut st.conn, params([("from", s("c13")), ("to", s("c0"))]))
        .unwrap_err();
    assert!(matches!(
        err,
        Error::NotApplied {
            query: "create_requires"
        }
    ));
    // The chain is walked to its end: the prerequisite walk is not capped at depth 12.
    let pre = graph_walk::concept_prerequisites(&mut st.conn, "c0").unwrap();
    assert_eq!(pre.len(), 13);
    assert_eq!(pre.last().unwrap().id, "c13");
    assert_eq!(pre.last().unwrap().depth, 13);
    // A shortcut that is not a cycle is still allowed.
    assert!(st.requires("c0", "c13"));
    // 3-cycle and self-loop.
    for c in ["a", "b", "c"] {
        st.concept(c);
    }
    assert!(st.requires("a", "b"));
    assert!(st.requires("b", "c"));
    assert!(!st.requires("c", "a"), "3-cycle accepted");
    assert!(!st.requires("a", "a"), "self-loop accepted");
    assert!(!st.requires("a", "missing"));
}

// 2. Diamond DAG ------------------------------------------------------------------------------

/// `layers` layers of `width` concepts; every concept requires every concept in the next layer.
fn diamond(st: &mut Store, width: usize, layers: usize) {
    for l in 0..layers {
        for i in 0..width {
            st.concept(&format!("L{l}_{i}"));
        }
    }
    for l in 0..layers - 1 {
        for i in 0..width {
            for j in 0..width {
                assert!(st.requires(&format!("L{l}_{i}"), &format!("L{}_{j}", l + 1)));
            }
        }
    }
}

#[test]
fn prerequisites_of_a_dense_dag_are_polynomial() {
    let mut st = store();
    diamond(&mut st, 4, 9);

    let t = Instant::now();
    let pre = graph_walk::concept_prerequisites(&mut st.conn, "L0_0").unwrap();
    let took = t.elapsed();
    assert!(took < Duration::from_secs(2), "took {took:?}");
    assert_eq!(pre.len(), 32);
    let got: Vec<_> = pre.iter().map(|p| (p.id.clone(), p.depth)).collect();
    let want: Vec<_> = (1..9)
        .flat_map(|l| (0..4).map(move |i| (format!("L{l}_{i}"), l as i64)))
        .collect();
    assert_eq!(got, want);
    assert_eq!(pre[0].status.as_deref(), Some("not_started"));

    // The cycle check is just as cheap on the dense graph, both when it accepts and refuses.
    st.concept("X");
    let t = Instant::now();
    assert!(st.requires("X", "L0_0"));
    assert!(!st.requires("L8_3", "L0_0"));
    assert!(!st.requires("L8_3", "X"));
    assert!(st.requires("L0_1", "X"));
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "cycle checks took {:?}",
        t.elapsed()
    );
}

// 3. Answer keys ------------------------------------------------------------------------------

#[test]
fn no_query_but_the_key_queries_returns_an_answer_key() {
    let mut st = store();
    st.concept("k");
    // Distinctive key values, so a scan of every returned value can spot them. (An mcq key is
    // one of the option ids, which get_question returns as options, so the mcq key is covered
    // by the query-text rule below, not by the value scan.)
    let keys = [
        (
            "q-num",
            Key::Numeric {
                value: 1234.5678,
                tolerance: 0.0042,
            },
        ),
        (
            "q-short",
            Key::ShortExact {
                accepted: vec!["KEYVAL-short".into()],
                case_sensitive: true,
            },
        ),
        (
            "q-ft",
            Key::FreeText {
                rubric: "KEYVAL-rubric-ft".into(),
            },
        ),
    ];
    for (id, key) in &keys {
        let q = NewQuestion {
            id: (*id).into(),
            concept_id: "k".into(),
            prompt: "p".into(),
            choices: vec![],
            key: key.clone(),
        };
        grade::create_question(&mut st.conn, &q, NOW).unwrap();
    }
    st.question("q-mcq", "k", "mcq");
    let a1 = grade::submit_answer(&mut st.conn, "q-num", "a1", "1234.568", NOW).unwrap();
    assert_eq!(a1.correct, Some(true));
    grade::submit_answer(&mut st.conn, "q-ft", "a2", "an answer", NOW).unwrap();
    assert_eq!(a1.key, keys[0].1);
    st.concept("j");
    assert!(st.requires("k", "j"));
    queries::RECORD_MASTERY_CHANGE
        .run_applied(
            &mut st.conn,
            Store::change_params("m1", "k", "seen", &["a1"]),
        )
        .unwrap();

    let leaks = |rows: &QueryResult| -> bool {
        let dump = format!("{:?}", rows.rows);
        dump.contains("1234.5678")
            || dump.contains("0.0042")
            || dump.contains("KEYVAL-short")
            || dump.contains("KEYVAL-rubric-ft")
    };

    // Negative control: the scanner does see a key returned as a whole node, a map or a list.
    for q in [
        "MATCH (:Question)-[:HAS_KEY]->(k) RETURN k",
        "MATCH (q:Question)-[:HAS_KEY]->(k) RETURN {q: q.id, k: k} AS m",
        "MATCH (:Question)-[:HAS_KEY]->(k) RETURN collect(k.rubric) AS keys",
        "MATCH (:Question)-[:HAS_KEY]->(k) RETURN collect(k.value) AS keys",
    ] {
        assert!(leaks(&st.conn.query(q).unwrap()), "scanner missed {q}");
    }

    let sample = |name: &str| -> Params {
        match name {
            "read_concept" | "concept_history" | "prerequisite_layer" => {
                let mut p = params([("id", s("k"))]);
                p.insert("frontier".into(), str_list(["k"]));
                p
            }
            "why" => params([("id", s("k"))]),
            "mastery_answer_timestamp" => params([("id", s("a1"))]),
            "due_for_review" => params([("now", s(NOW)), ("subject_id", Value::Null)]),
            "concept_subject" | "concept_retire_impact" => params([("id", s("k"))]),
            "mastery_subject_start" | "next_to_study" => params([("subject_id", Value::Null)]),
            "count_questions_in_subject" => params([("subject_id", s("first-subject"))]),
            "dependent_layer" => params([("frontier", str_list(["j"]))]),
            "questions_evidence" => params([("concept_id", s("k"))]),
            "meta_check_timezone" => params([("timezone", s("UTC"))]),
            "vector_concept_index" => params([("dim", Value::Int(384)), ("metric", s("cosine"))]),
            "vector_search_nearest" => {
                let v = Value::List(std::sync::Arc::new(vec![Value::Float(0.05); 384]));
                params([
                    ("embedding", v),
                    ("dim", Value::Int(384)),
                    ("limit", Value::Int(5)),
                ])
            }
            "vector_search_keyword" => params([("text", s("k")), ("limit", Value::Int(5))]),
            "vector_read_embedding" => params([("id", s("k"))]),
            "recall" => params([
                (
                    "embedding",
                    Value::List(std::sync::Arc::new(vec![Value::Float(0.05); 384])),
                ),
                ("dim", Value::Int(384)),
                ("floor_cos", Value::Float(0.66)),
                ("full_cos", Value::Float(0.82)),
                ("terms", s("k p")),
                ("term_list", str_list(["k", "p"])),
                ("candidates", Value::Int(10)),
                ("min_relevance", Value::Float(0.1)),
                ("limit", Value::Int(5)),
                ("depth", Value::Int(4)),
                ("rrf_k", Value::Float(60.0)),
                ("now", s(NOW)),
                ("subject_id", Value::Null),
            ]),
            "next_to_study_projected" => {
                params([("due", str_list(["k"])), ("subject_id", Value::Null)])
            }
            _ => Params::new(),
        }
    };
    let mut checked = 0;
    for q in queries::ALL {
        if q.is_write() || q.name == "read_question_key" {
            continue;
        }
        let names: Vec<_> = if q.name == "get_question" {
            vec!["q-num", "q-short", "q-ft", "q-mcq"]
        } else {
            vec![""]
        };
        for id in names {
            let mut p = sample(q.name);
            if !id.is_empty() {
                p.insert("id".into(), s(id));
            }
            let r = q.run(&mut st.conn, p).unwrap();
            assert!(!leaks(&r), "{} returned an answer key", q.name);
        }
        checked += 1;
    }
    assert!(checked >= 22, "{checked}");

    // read_question_key returns a key only for a question that has been answered.
    let key = |st: &mut Store, id: &str| {
        queries::READ_QUESTION_KEY
            .run(&mut st.conn, params([("id", s(id))]))
            .unwrap()
    };
    let r = key(&mut st, "q-num");
    assert_eq!(col(&r, 0, "key_value"), &Value::Float(1234.5678));
    assert!(leaks(&r));
    for unanswered in ["q-short", "q-mcq", "nope"] {
        assert!(key(&mut st, unanswered).rows.is_empty(), "{unanswered}");
    }

    // Only the queries that create, remove, grade or reveal a key mention the key node, and every write
    // other than the answer queries returns ids and fields only, never a key column.
    let key_queries = [
        "questions_create_mcq",
        "questions_create_numeric",
        "questions_create_short_exact",
        "questions_create_free_text",
        "submit_answer",
        "record_answer",
        "read_question_key",
        "export_remove_keys",
    ];
    for q in queries::ALL {
        let mentions = q.code().contains("AnswerKey") || q.code().contains("HAS_KEY");
        assert_eq!(mentions, key_queries.contains(&q.name), "{}", q.name);
        let returns_key = q.code().contains(" AS key_");
        assert_eq!(
            returns_key,
            ["submit_answer", "record_answer", "read_question_key"].contains(&q.name),
            "{}",
            q.name
        );
    }
    // The Question node itself holds no key.
    assert_eq!(
        st.count(
            "MATCH (q:Question) WHERE q.key IS NOT NULL OR q.value IS NOT NULL \
             OR q.rubric IS NOT NULL OR q.accepted IS NOT NULL OR q.choice IS NOT NULL \
             RETURN count(q)"
        ),
        0
    );

    let Store { _dir, db, conn } = st;
    drop(conn);
    db.checkpoint_if_pending().unwrap();
    drop(db);
    let output = _dir.path().join("export.rl");
    keystone::export::without_keys(_dir.path().join("t.rl"), &output).unwrap();
    let db = Database::open_read_only(output.to_str().unwrap()).unwrap();
    let mut conn = db.connect().unwrap();
    for q in ["MATCH (n) RETURN n", "MATCH ()-[r]->() RETURN r"] {
        assert!(!leaks(&conn.query(q).unwrap()), "export leaked through {q}");
    }
}

// 4. Time -------------------------------------------------------------------------------------

#[test]
fn null_and_non_utc_times_are_rejected_in_rust_and_in_cypher() {
    let mut st = store();
    st.concept("k");
    st.question("q", "k", "numeric");
    st.question("q-ft", "k", "free_text");
    st.answer("a1", "q", NOW);

    // Each write with its timestamp parameter.
    type Case = (Query, Params, &'static str);
    let cases = || -> Vec<Case> {
        vec![
            (
                queries::CREATE_CONCEPT,
                params([
                    ("id", s("x")),
                    ("name", s("x")),
                    ("description", s("d")),
                    ("now", s(NOW)),
                ]),
                "now",
            ),
            (
                queries::CREATE_MATERIAL,
                params([
                    ("id", s("m")),
                    ("title", s("t")),
                    ("source", s("s")),
                    ("now", s(NOW)),
                ]),
                "now",
            ),
            (
                queries::QUESTIONS_CREATE_NUMERIC,
                params([
                    ("id", s("q2")),
                    ("concept_id", s("k")),
                    ("prompt", s("p")),
                    ("key_value", Value::Float(1.0)),
                    ("key_tolerance", Value::Float(0.0)),
                    ("now", s(NOW)),
                ]),
                "now",
            ),
            (
                queries::SUBMIT_ANSWER,
                Store::answer_params("a2", "q", NOW),
                "answered_at",
            ),
            (
                queries::RECORD_ANSWER,
                params([
                    ("id", s("a2")),
                    ("question_id", s("q-ft")),
                    ("verbatim", s("v")),
                    ("answered_at", s(NOW)),
                ]),
                "answered_at",
            ),
            (
                queries::RECORD_MASTERY_CHANGE,
                Store::change_params("m2", "k", "seen", &["a1"]),
                "at",
            ),
            (
                queries::RECORD_MASTERY_CHANGE,
                {
                    let mut p = Store::change_params("m2", "k", "slipped", &[]);
                    p.insert("cooldown_until".into(), s("2026-12-05T10:00:00+05:30"));
                    p
                },
                "cooldown_until",
            ),
            (
                queries::MASTERY_TOUCH_TIMESTAMPS,
                params([
                    ("concept_id", s("k")),
                    ("at", s(NOW)),
                    ("set_last_correct", Value::Bool(true)),
                    ("set_mastered", Value::Bool(false)),
                    ("set_slipped", Value::Bool(false)),
                ]),
                "at",
            ),
        ]
    };
    let bad_values = [
        Value::Null,
        s("2026-12-01T09:00:00"),
        s("2026-12-01T09:00:00+00:00"),
        s("2026-12-01T14:30:00+05:30"),
        s("2026-12-01T09:00:00z"),
        // Forms Relate would accept or store differently (finding 4).
        s("2026-12-01T09:00Z"),
        s("2016-12-31T23:59:60Z"),
        s("2026-12-01 09:00:00Z"),
        s("2026-12-01t09:00:00Z"),
        s("20261201T090000Z"),
        s("2026-12-01T09:00:00.1234567891Z"),
        s("+2026-12-01T09:00:00Z"),
        s("2026-02-29T09:00:00Z"),
        s("garbage"),
        Value::Int(5),
    ];
    for (q, p, field) in cases() {
        for bad in &bad_values {
            // cooldown_until may be null (it means "no cooldown").
            if field == "cooldown_until" && *bad == Value::Null {
                continue;
            }
            let mut p = p.clone();
            p.insert(field.into(), bad.clone());
            let err = q.run(&mut st.conn, p.clone()).unwrap_err();
            assert!(
                matches!(&err, Error::BadTimestamp { param, .. } if param == field),
                "{} {field}={bad:?}: {err}",
                q.name
            );
        }
        // A missing parameter is refused too.
        let mut p = p.clone();
        p.remove(field);
        assert!(matches!(
            q.run(&mut st.conn, p).unwrap_err(),
            Error::BadTimestamp { .. }
        ));
    }
    // Nothing was written by any of the refused calls.
    assert_eq!(st.count("MATCH (c:Concept) RETURN count(c)"), 1);
    assert_eq!(st.count("MATCH (m:Material) RETURN count(m)"), 0);
    assert_eq!(st.count("MATCH (q:Question) RETURN count(q)"), 2);
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 1);
    assert_eq!(st.count("MATCH (m:MasteryChange) RETURN count(m)"), 0);

    // The Cypher guard holds on its own: bypass the Rust check and pass null straight to Relate.
    for (q, p, field) in cases() {
        let mut p = p;
        if field == "cooldown_until" {
            continue;
        }
        p.insert(field.into(), Value::Null);
        let r = st.conn.query_with_params(q.text, p).unwrap();
        assert!(r.rows.is_empty(), "{} accepted a null {field}", q.name);
    }
    assert_eq!(st.count("MATCH (c:Concept) RETURN count(c)"), 1);
    assert_eq!(st.count("MATCH (m:Material) RETURN count(m)"), 0);
    assert_eq!(st.count("MATCH (q:Question) RETURN count(q)"), 2);
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 1);
    assert_eq!(st.count("MATCH (m:MasteryChange) RETURN count(m)"), 0);
    // Read query due_for_review rejects null and non-UTC $now in Rust and returns no row on null
    // in Cypher, even when a mastered concept with last_correct_at exists (verified inside a
    // rolled-back transaction).
    st.conn.begin().unwrap();
    queries::RECORD_MASTERY_CHANGE
        .run_applied(
            &mut st.conn,
            Store::change_params("m-due-null-guard", "k", "mastered", &[]),
        )
        .unwrap();
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run_applied(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("at", s(NOW)),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(false)),
            ]),
        )
        .unwrap();
    // Positive control: with a later UTC timestamp, the mastered concept is due and returned.
    assert_eq!(
        st.conn
            .query_with_params(
                queries::DUE_FOR_REVIEW.text,
                params([
                    ("now", s("2026-12-10T00:00:00Z")),
                    ("subject_id", Value::Null),
                ]),
            )
            .unwrap()
            .rows
            .len(),
        1
    );
    for bad in [
        Value::Null,
        s("2026-12-01T09:00Z"),
        s("2026-12-01T09:00:00+05:30"),
    ] {
        let err = queries::DUE_FOR_REVIEW
            .run(
                &mut st.conn,
                params([("now", bad), ("subject_id", Value::Null)]),
            )
            .unwrap_err();
        assert!(matches!(&err, Error::BadTimestamp { param, .. } if param == "now"));
    }
    assert!(
        st.conn
            .query_with_params(
                queries::DUE_FOR_REVIEW.text,
                params([("now", Value::Null), ("subject_id", Value::Null)]),
            )
            .unwrap()
            .rows
            .is_empty()
    );
    st.conn.rollback().unwrap();
    // meta_init guards its $now too (checked directly: the Meta node exists, so a null now
    // returns no row instead of the existing node).
    let r = st
        .conn
        .query_with_params(
            queries::META_INIT.text,
            params([
                ("now", Value::Null),
                ("schema_version", Value::Int(2)),
                ("embedding_model", s("m")),
                ("embedding_dim", Value::Int(1)),
                ("embedding_metric", s("cosine")),
                ("embedding_normalized", Value::Bool(true)),
                ("timezone", s("UTC")),
            ]),
        )
        .unwrap();
    assert!(r.rows.is_empty());
    assert!(matches!(
        queries::META_INIT.run(&mut st.conn, Params::new()),
        Err(Error::BadTimestamp { .. })
    ));
}

#[test]
fn utc_timestamps_with_z_are_accepted_and_stored_as_given() {
    let mut st = store();
    st.concept("k");
    st.question("q", "k", "numeric");
    let r = st.answer("a1", "q", "2026-12-01T09:00:00.250Z");
    assert_eq!(r.day, "2026-12-01");
    let r = queries::LIST_ANSWERS
        .run(&mut st.conn, Params::new())
        .unwrap();
    let at = format!("{:?}", col(&r, 0, "answered_at"));
    assert!(at.contains("2026-12-01T09:00:00.25"), "{at}");
}

/// Finding 3: `Answer.day` was a caller-supplied `$day`, not tied to `$answered_at` (an answer at
/// 2026-12-01T09:00Z with day 1999-01-01 was stored as is). Now the answer queries compute it from
/// `$answered_at` and `Meta.timezone`, and a `$day` passed in is ignored.
#[test]
fn answer_day_is_computed_from_answered_at_and_the_store_timezone() {
    let mut st = store_with(&StoreConfig {
        timezone: "Asia/Kolkata".into(),
        ..Default::default()
    });
    st.concept("k");
    st.question("q", "k", "numeric");
    st.question("q-ft", "k", "free_text");
    for q in [queries::SUBMIT_ANSWER, queries::RECORD_ANSWER] {
        assert!(!q.uses_param("day"), "{} takes a day", q.name);
    }
    let mut p = Store::answer_params("a1", "q", "2026-12-01T09:00:00Z");
    p.insert("day".into(), s("1999-01-01"));
    let r = queries::SUBMIT_ANSWER.run(&mut st.conn, p).unwrap();
    assert_eq!(col(&r, 0, "day"), &s("2026-12-01"));
    let p = params([
        ("id", s("a2")),
        ("question_id", s("q-ft")),
        ("verbatim", s("v")),
        ("answered_at", s("2026-12-01T18:45:00Z")),
        ("day", s("1999-01-01")),
    ]);
    let r = queries::RECORD_ANSWER.run(&mut st.conn, p).unwrap();
    assert_eq!(col(&r, 0, "day"), &s("2026-12-02"));
    assert_eq!(
        st.count("MATCH (a:Answer) WHERE a.day = '1999-01-01' RETURN count(a)"),
        0
    );

    // The day Relate computes is the local day, across midnight, the new year and DST changes, in
    // zones ahead of and behind UTC, with :45 offsets. Checked against jiff (time::local_day) at
    // instants where the two tz databases agree; they do not agree everywhere (see
    // docs/graph-model.md, Time), and the stored day is the source of truth.
    let cases = [
        ("Asia/Kolkata", "2026-12-01T18:29:59Z"),
        ("Asia/Kolkata", "2026-12-01T18:30:00Z"),
        ("Asia/Kolkata", "2026-12-31T20:00:00Z"),
        ("America/New_York", "2026-12-01T04:59:59Z"),
        ("America/New_York", "2026-12-01T05:00:00Z"),
        ("America/New_York", "2026-07-01T03:59:59Z"),
        ("America/New_York", "2026-07-01T04:00:00Z"),
        ("America/New_York", "2026-03-08T06:59:59Z"),
        ("America/New_York", "2026-11-01T05:30:00Z"),
        ("Pacific/Chatham", "2026-12-01T10:14:59Z"),
        ("Pacific/Chatham", "2026-12-01T10:15:00Z"),
        ("Pacific/Kiritimati", "2026-12-01T09:59:59Z"),
        ("Pacific/Kiritimati", "2026-12-01T10:00:00Z"),
        ("Pacific/Pago_Pago", "2026-12-01T10:59:59Z"),
        ("Pacific/Pago_Pago", "2026-12-01T11:00:00Z"),
        ("UTC", "2026-12-01T23:59:59.999999999Z"),
    ];
    for tz in [
        "Asia/Kolkata",
        "America/New_York",
        "Pacific/Chatham",
        "Pacific/Kiritimati",
        "Pacific/Pago_Pago",
        "UTC",
    ] {
        let mut st = store_with(&StoreConfig {
            timezone: tz.into(),
            ..Default::default()
        });
        st.concept("k");
        st.question("q", "k", "numeric");
        for (i, (_, at)) in cases.iter().filter(|(z, _)| *z == tz).enumerate() {
            let a = st.answer(&format!("a{i}"), "q", at);
            assert_eq!(a.day, time::local_day(at, tz).unwrap(), "{tz} {at}");
        }
    }
}

/// Finding 4: `check_utc` accepted `T09:00Z` and a leap second, and a space passed Rust but failed
/// in Relate. Only `YYYY-MM-DDTHH:MM:SS[.f{1,9}]Z` passes now.
#[test]
fn check_utc_accepts_only_the_stored_form() {
    let ok = |v: &str| time::check_utc("t", Some(&s(v))).is_ok();
    for good in [
        "2026-12-01T09:00:00Z",
        "2026-12-01T09:00:00.1Z",
        "2026-12-01T09:00:00.250Z",
        "2026-12-01T09:00:00.123456789Z",
        "2024-02-29T23:59:59Z",
        "1900-01-01T00:00:00Z",
        "9998-12-31T23:59:59Z",
    ] {
        assert!(ok(good), "{good}");
    }
    // Review round 1, item 8: years outside 1900..=9998 give local days that are not
    // `YYYY-MM-DD` in some zones, and Relate and jiff format them differently.
    for bad in [
        "0000-12-01T09:00:00Z",
        "0001-01-01T00:00:00Z",
        "1899-12-31T23:59:59Z",
        "9999-12-31T23:00:00Z",
    ] {
        assert!(!ok(bad), "{bad}");
    }
    let day = |v: &str| time::check_day("d", Some(&s(v))).is_ok();
    assert!(day("1899-12-31") && day("2026-12-01") && day("9999-12-31"));
    assert!(!day("0001-01-01") && !day("1898-12-31"));
    for bad in [
        "2026-12-01T09:00Z",
        "2026-12-01T09Z",
        "2016-12-31T23:59:60Z",
        "2016-12-31T23:59:60.5Z",
        "2026-12-01 09:00:00Z",
        "2026-12-01t09:00:00Z",
        "2026-12-01T09:00:00z",
        "20261201T090000Z",
        "2026-12-01T09:00:00.Z",
        "2026-12-01T09:00:00.1234567891Z",
        "2026-12-01T09:00:00,5Z",
        "+2026-12-01T09:00:00Z",
        "12026-12-01T09:00:00Z",
        "2026-02-29T09:00:00Z",
        "2026-12-01T24:00:00Z",
        "2026-12-01T09:60:00Z",
        "2026-12-01T09:00:00+00:00",
        "2026-12-01T09:00:00Z ",
        " 2026-12-01T09:00:00Z",
        "2026-12-01T09:00:00ZZ",
        "2026-12-01T09:00:00",
        "",
        "Z",
        "2026-12-01T09:00:0ÄZ",
    ] {
        assert!(!ok(bad), "{bad}");
    }
    // local_day refuses a leap second rather than reading it as :59 (jiff) and storing :60
    // (Relate), which would put the same instant on two different days in a zone at midnight.
    assert!(matches!(
        time::local_day("2016-12-31T23:59:60Z", "UTC"),
        Err(Error::BadTimestamp { .. })
    ));
    assert!(matches!(
        time::local_day("2016-12-31T23:59:60Z", "Asia/Kolkata"),
        Err(Error::BadTimestamp { .. })
    ));
    assert_eq!(
        time::local_day("2016-12-31T23:59:59.999999999Z", "UTC").unwrap(),
        "2016-12-31"
    );
}

#[test]
fn local_day_crosses_midnight_in_the_students_timezone() {
    // Asia/Kolkata is UTC+05:30: local midnight is 18:30 UTC the day before.
    let day = |at: &str| time::local_day(at, "Asia/Kolkata").unwrap();
    assert_eq!(day("2026-12-01T18:29:59Z"), "2026-12-01");
    assert_eq!(day("2026-12-01T18:30:00Z"), "2026-12-02");
    assert_eq!(day("2026-12-01T00:00:00Z"), "2026-12-01");
    assert_eq!(day("2026-12-31T20:00:00Z"), "2027-01-01");
    // A zone behind UTC, across a DST change (New York is UTC-5 in winter, UTC-4 in summer).
    assert_eq!(
        time::local_day("2026-12-01T04:59:59Z", "America/New_York").unwrap(),
        "2026-11-30"
    );
    assert_eq!(
        time::local_day("2026-07-01T04:00:00Z", "America/New_York").unwrap(),
        "2026-07-01"
    );
    assert_eq!(
        time::local_day("2026-12-01T23:59:59Z", "UTC").unwrap(),
        "2026-12-01"
    );
    assert!(matches!(
        time::local_day("2026-12-01T09:00:00Z", "Mars/Olympus"),
        Err(Error::BadTimezone(_))
    ));
    assert!(matches!(
        time::local_day("2026-12-01T09:00:00+05:30", "UTC"),
        Err(Error::BadTimestamp { .. })
    ));
    assert!(matches!(
        schema::open(
            tempfile::tempdir().unwrap().path().join("z.rl"),
            &StoreConfig {
                timezone: "Not/AZone".into(),
                ..Default::default()
            }
        ),
        Err(Error::BadTimezone(_))
    ));

    // End to end: an answer at 18:45 UTC on 1 Dec is on 2 Dec for a student in Kolkata.
    let mut st = store_with(&StoreConfig {
        timezone: "Asia/Kolkata".into(),
        ..Default::default()
    });
    assert_eq!(schema::meta(&mut st.conn).unwrap().timezone, "Asia/Kolkata");
    st.concept("k");
    st.question("q", "k", "numeric");
    let r = st.answer("a1", "q", "2026-12-01T18:45:00Z");
    assert_eq!(r.day, "2026-12-02");
}

// 5/6. Concept fields and update_concept ------------------------------------------------------

#[test]
fn update_concept_corrects_name_and_description_only() {
    let mut st = store();
    st.concept("k");
    // create_concept stays idempotent: a repeat does not change anything.
    let r = queries::CREATE_CONCEPT
        .run(
            &mut st.conn,
            params([
                ("id", s("k")),
                ("name", s("other")),
                ("description", s("other")),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    assert_eq!(col(&r, 0, "name"), &s("k"));

    queries::RECORD_MASTERY_CHANGE
        .run_applied(&mut st.conn, Store::change_params("m1", "k", "seen", &[]))
        .unwrap();
    let r = queries::UPDATE_CONCEPT
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("k")),
                ("name", s("Kinetics")),
                ("description", s("Motion without regard to force")),
            ]),
        )
        .unwrap();
    assert_eq!(col(&r, 0, "name"), &s("Kinetics"));
    assert_eq!(col(&r, 0, "status"), &s("seen"));
    let r = queries::READ_CONCEPT
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    assert_eq!(col(&r, 0, "name"), &s("Kinetics"));
    assert_eq!(col(&r, 0, "review_interval_days"), &Value::Int(3));
    // The full-text index follows the update.
    let hits = st
        .conn
        .query(
            "MATCH (c:Concept) SEARCH c IN (FULLTEXT INDEX concept_text FOR 'regard' LIMIT 5) \
             RETURN c.id",
        )
        .unwrap();
    assert_eq!(hits.rows, vec![vec![s("k")]]);

    // Unknown id and null fields: no row, nothing written.
    for p in [
        params([("id", s("nope")), ("name", s("n")), ("description", s("d"))]),
        params([
            ("id", s("k")),
            ("name", Value::Null),
            ("description", s("d")),
        ]),
        params([
            ("id", s("k")),
            ("name", s("n")),
            ("description", Value::Null),
        ]),
    ] {
        assert!(matches!(
            queries::UPDATE_CONCEPT.run(&mut st.conn, p.clone()),
            Err(Error::NotApplied { .. })
        ));
        assert!(matches!(
            queries::UPDATE_CONCEPT.run_applied(&mut st.conn, p),
            Err(Error::NotApplied {
                query: "update_concept"
            })
        ));
    }
    let r = queries::READ_CONCEPT
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    assert_eq!(col(&r, 0, "name"), &s("Kinetics"));
}

// 7. Guards -----------------------------------------------------------------------------------

#[test]
fn answer_guards() {
    let mut st = store();
    st.concept("k");
    st.question("q-num", "k", "numeric");
    st.question("q-ft", "k", "free_text");

    // question_kind and grader are set by the query, whatever a caller passes.
    let mut p = Store::answer_params("a1", "q-num", NOW);
    p.insert("question_kind".into(), s("free_text"));
    p.insert("grader".into(), s("model"));
    p.insert("correct".into(), Value::Bool(false));
    let r = queries::SUBMIT_ANSWER.run(&mut st.conn, p).unwrap();
    assert_eq!(col(&r, 0, "question_kind"), &s("numeric"));
    assert_eq!(col(&r, 0, "grader"), &s("keystone"));
    assert_eq!(col(&r, 0, "correct"), &Value::Bool(true));
    let ft = |id: &str, q: &str| {
        params([
            ("id", s(id)),
            ("question_id", s(q)),
            ("verbatim", s("v")),
            ("answered_at", s(NOW)),
            ("grader", s("keystone")),
            ("correct", Value::Bool(true)),
        ])
    };
    let r = queries::RECORD_ANSWER
        .run(&mut st.conn, ft("a2", "q-ft"))
        .unwrap();
    assert_eq!(col(&r, 0, "question_kind"), &s("free_text"));
    assert_eq!(col(&r, 0, "grader"), &s("model"));
    assert_eq!(col(&r, 0, "correct"), &Value::Null);

    // Refused, and nothing written: record_answer on a question Keystone grades or an unknown
    // one; submit_answer on free text, an unknown question, or without a parsed answer.
    let mut no_number = Store::answer_params("a5", "q-num", NOW);
    no_number.insert("number".into(), Value::Null);
    let mut nan = Store::answer_params("a6", "q-num", NOW);
    nan.insert("number".into(), Value::Float(f64::NAN));
    let mut inf = Store::answer_params("a7", "q-num", NOW);
    inf.insert("number".into(), Value::Float(f64::INFINITY));
    let mut no_verbatim = Store::answer_params("a8", "q-num", NOW);
    no_verbatim.insert("verbatim".into(), Value::Null);
    let refused = [
        (queries::RECORD_ANSWER, ft("a3", "q-num")),
        (queries::RECORD_ANSWER, ft("a4", "missing")),
        (
            queries::SUBMIT_ANSWER,
            Store::answer_params("a4", "q-ft", NOW),
        ),
        (
            queries::SUBMIT_ANSWER,
            Store::answer_params("a4", "missing", NOW),
        ),
        (queries::SUBMIT_ANSWER, no_number),
        (queries::SUBMIT_ANSWER, nan),
        (queries::SUBMIT_ANSWER, inf),
        (queries::SUBMIT_ANSWER, no_verbatim),
    ];
    for (q, p) in refused {
        let err = q.run(&mut st.conn, p.clone()).unwrap_err();
        assert!(
            matches!(&err, Error::NotApplied { query } if *query == q.name),
            "{} {p:?}: {err}",
            q.name
        );
        // The Cypher guard on its own, bypassing Rust.
        assert!(
            st.conn
                .query_with_params(q.text, p)
                .unwrap()
                .rows
                .is_empty()
        );
    }
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 2);
    // Finding 3: a Keystone-graded answer always carries a result.
    assert_eq!(
        st.count(
            "MATCH (a:Answer) WHERE a.grader = 'keystone' AND a.correct IS NULL RETURN count(a)"
        ),
        0
    );
    // A refused write does not consume a sequence number.
    let r = st.answer("a9", "q-num", NOW);
    assert_eq!(r.seq, 3);
}

#[test]
fn record_mastery_change_guards() {
    let mut st = store();
    for c in ["k", "other"] {
        st.concept(c);
    }
    st.question("q-k", "k", "numeric");
    st.question("q-o", "other", "numeric");
    st.answer("a-k", "q-k", NOW);
    st.answer("a-o", "q-o", NOW);

    // Only answers to questions that TEST this concept are linked, and the count is returned.
    let r = queries::RECORD_MASTERY_CHANGE
        .run_applied(
            &mut st.conn,
            Store::change_params("m1", "k", "seen", &["a-k", "a-o", "a-nope"]),
        )
        .unwrap();
    assert_eq!(col(&r, 0, "linked"), &Value::Int(1));
    assert_eq!(col(&r, 0, "from"), &s("not_started"));
    let h = queries::CONCEPT_HISTORY
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    assert_eq!(
        col(&h, 0, "evidence"),
        &str_list(["a-k"]),
        "evidence from another concept was linked"
    );
    assert_eq!(
        st.count("MATCH (:MasteryChange)-[e:EVIDENCE]->(a:Answer {id: 'a-o'}) RETURN count(e)"),
        0
    );
    // No evidence at all links none.
    let r = queries::RECORD_MASTERY_CHANGE
        .run_applied(
            &mut st.conn,
            Store::change_params("m2", "k", "practising", &[]),
        )
        .unwrap();
    assert_eq!(col(&r, 0, "linked"), &Value::Int(0));

    // Unknown status, unknown concept and null ladder fields are refused and write nothing.
    let mut null_score = Store::change_params("m3", "k", "seen", &[]);
    null_score.insert("score".into(), Value::Null);
    let mut null_spread = Store::change_params("m3", "k", "seen", &[]);
    null_spread.insert("spread_met".into(), Value::Null);
    for p in [
        Store::change_params("m3", "k", "legendary", &["a-k"]),
        Store::change_params("m3", "k", "Mastered", &["a-k"]),
        Store::change_params("m3", "k", "", &["a-k"]),
        Store::change_params("m3", "nope", "seen", &["a-k"]),
        null_score,
        null_spread,
    ] {
        assert!(matches!(
            queries::RECORD_MASTERY_CHANGE.run(&mut st.conn, p.clone()),
            Err(Error::NotApplied { .. })
        ));
        assert!(matches!(
            queries::RECORD_MASTERY_CHANGE.run_applied(&mut st.conn, p),
            Err(Error::NotApplied {
                query: "record_mastery_change"
            })
        ));
    }
    let r = queries::READ_CONCEPT
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    assert_eq!(col(&r, 0, "status"), &s("practising"));
    assert_eq!(st.count("MATCH (m:MasteryChange) RETURN count(m)"), 2);
}

// 8. Schema version and read-only open --------------------------------------------------------

#[test]
fn schema_version_mismatch_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.rl");
    let config = StoreConfig::default();
    {
        let (db, meta) = schema::open(&path, &config).unwrap();
        assert_eq!(meta.schema_version, 5);
        assert_eq!(schema::SCHEMA_VERSION, 5);
        db.connect()
            .unwrap()
            .query("MATCH (m:Meta) SET m.schema_version = 6")
            .unwrap();
    }
    for _ in 0..2 {
        assert!(matches!(
            schema::open(&path, &config),
            Err(Error::SchemaVersion {
                stored: 6,
                supported: 5
            })
        ));
        assert!(matches!(
            schema::open_read_only(&path),
            Err(Error::SchemaVersion { stored: 6, .. })
        ));
    }
    // Nothing was applied on the refused open: the store was not touched.
    {
        let db = Database::open(path.to_str().unwrap()).unwrap();
        let mut c = db.connect().unwrap();
        assert_eq!(
            c.query("MATCH (m:Meta) RETURN m.schema_version")
                .unwrap()
                .rows,
            vec![vec![Value::Int(6)]]
        );
        c.query("MATCH (m:Meta) SET m.schema_version = 4").unwrap();
    }
    // An older store (here one from before embeddings) has no migration either.
    assert!(matches!(
        schema::open(&path, &config),
        Err(Error::SchemaVersion {
            stored: 4,
            supported: 5
        })
    ));
}

#[test]
fn open_read_only_returns_meta_and_applies_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ro.rl");
    let config = StoreConfig {
        timezone: "Europe/Paris".into(),
        ..Default::default()
    };
    drop(schema::open(&path, &config).unwrap());
    let (db, meta) = schema::open_read_only(&path).unwrap();
    assert_eq!(meta.timezone, "Europe/Paris");
    assert_eq!(meta.embedding, config.embedding);
    assert!(meta.check_embedding(&config.embedding).is_ok());
    let mut c = db.connect().unwrap();
    // Writes are refused on a read-only handle.
    assert!(c.query("CREATE (:Concept {id: 'x'})").is_err());

    // A file that was never opened with the schema has no Meta.
    let bare = dir.path().join("bare.rl");
    drop(Database::open(bare.to_str().unwrap()).unwrap());
    assert!(matches!(
        schema::open_read_only(&bare),
        Err(Error::MissingMeta)
    ));
}

// 9. Ordering ---------------------------------------------------------------------------------

#[test]
fn history_is_ordered_by_seq_not_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("o.rl");
    let config = StoreConfig::default();
    {
        let (db, _) = schema::open(&path, &config).unwrap();
        let mut st = Store {
            _dir: tempfile::tempdir().unwrap(),
            conn: db.connect().unwrap(),
            db,
        };
        st.concept("k");
        st.question("q", "k", "numeric");
        // Same timestamp for every answer; ids sort the opposite way to insertion order.
        for id in ["z", "y", "x"] {
            st.answer(id, "q", NOW);
        }
        let r = queries::RECORD_MASTERY_CHANGE
            .run_applied(&mut st.conn, Store::change_params("m-b", "k", "seen", &[]))
            .unwrap();
        let first = r.rows.len();
        assert_eq!(first, 1);
        queries::RECORD_MASTERY_CHANGE
            .run_applied(
                &mut st.conn,
                Store::change_params("m-a", "k", "practising", &[]),
            )
            .unwrap();
    }
    // The counter survives reopening.
    let (db, _) = schema::open(&path, &config).unwrap();
    let mut st = Store {
        _dir: tempfile::tempdir().unwrap(),
        conn: db.connect().unwrap(),
        db,
    };
    let r = st.answer("w", "q", NOW);
    assert_eq!(r.seq, 6);

    let r = queries::LIST_ANSWERS
        .run(&mut st.conn, Params::new())
        .unwrap();
    let ids: Vec<_> = (0..r.rows.len())
        .map(|i| col(&r, i, "id").clone())
        .collect();
    assert_eq!(ids, ["w", "x", "y", "z"].map(s));
    let seqs: Vec<_> = (0..r.rows.len())
        .map(|i| col(&r, i, "seq").clone())
        .collect();
    assert_eq!(seqs, [6, 3, 2, 1].map(Value::Int));

    let r = queries::CONCEPT_HISTORY
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    let ids: Vec<_> = (0..r.rows.len())
        .map(|i| col(&r, i, "id").clone())
        .collect();
    assert_eq!(
        ids,
        ["m-b", "m-a"].map(s),
        "history must follow seq, not id"
    );
    let _ = &st.db;
}

// 10. Embedding contract ----------------------------------------------------------------------

#[test]
fn embedding_contract_includes_metric_and_normalisation() {
    let mut st = store();
    let meta = schema::meta(&mut st.conn).unwrap();
    assert_eq!(meta.embedding.metric, "cosine");
    assert!(meta.embedding.normalized);
    assert!(meta.check_embedding(&EmbeddingContract::default()).is_ok());
    for other in [
        EmbeddingContract {
            metric: "dot".into(),
            ..Default::default()
        },
        EmbeddingContract {
            normalized: false,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            meta.check_embedding(&other),
            Err(Error::EmbeddingMismatch { .. })
        ));
    }
}

// 11. Review findings carried over to T2.1 ----------------------------------------------------
// (Findings 3 and 4: answer_day_is_computed_from_answered_at_and_the_store_timezone,
// answer_guards and check_utc_accepts_only_the_stored_form, above.)

/// Finding 1: `Query::run` returned `Ok` with no rows when a guard refused a write (an answer to
/// an unknown question was "recorded" with `Ok(rows = 0)`). Every write now raises
/// `Error::NotApplied` from `run` itself.
#[test]
fn guarded_writes_never_refuse_silently() {
    let mut st = store();
    st.concept("k");
    st.question("q-ft", "k", "free_text");
    let unknown = params([
        ("id", s("a1")),
        ("question_id", s("missing")),
        ("verbatim", s("v")),
        ("answered_at", s(NOW)),
    ]);
    assert!(matches!(
        queries::RECORD_ANSWER.run(&mut st.conn, unknown.clone()),
        Err(Error::NotApplied {
            query: "record_answer"
        })
    ));
    // By name too.
    assert!(matches!(
        queries::run(&mut st.conn, "record_answer", unknown),
        Err(Error::NotApplied { .. })
    ));
    assert!(matches!(
        queries::SUBMIT_ANSWER.run(&mut st.conn, Store::answer_params("a1", "missing", NOW)),
        Err(Error::NotApplied {
            query: "submit_answer"
        })
    ));
    assert!(matches!(
        queries::UPDATE_CONCEPT.run(
            &mut st.conn,
            params([("id", s("nope")), ("name", s("n")), ("description", s("d"))])
        ),
        Err(Error::NotApplied { .. })
    ));
    assert!(matches!(
        queries::RECORD_MASTERY_CHANGE
            .run(&mut st.conn, Store::change_params("m", "nope", "seen", &[])),
        Err(Error::NotApplied { .. })
    ));
    assert!(matches!(
        queries::MASTERY_TOUCH_TIMESTAMPS.run(
            &mut st.conn,
            params([
                ("concept_id", s("nope")),
                ("at", s(NOW)),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(false)),
                ("set_slipped", Value::Bool(false)),
            ])
        ),
        Err(Error::NotApplied { .. })
    ));
    for (cid, days) in [
        ("nope", Value::Int(6)),
        ("k", Value::Null),
        ("k", Value::Int(0)),
        ("k", Value::Int(-3)),
        ("k", Value::Int(36_501)),
        ("k", Value::Float(1.5)),
        ("k", Value::Float(6.0)),
        ("k", Value::Float(f64::INFINITY)),
        ("k", Value::Float(f64::NAN)),
        ("k", Value::Bool(true)),
        ("k", s("6")),
    ] {
        let p = params([("concept_id", s(cid)), ("review_interval_days", days)]);
        assert!(matches!(
            queries::MASTERY_SET_REVIEW_INTERVAL.run(&mut st.conn, p.clone()),
            Err(Error::NotApplied {
                query: "mastery_set_review_interval"
            })
        ));
        assert!(
            st.conn
                .query_with_params(queries::MASTERY_SET_REVIEW_INTERVAL.text, p)
                .unwrap()
                .rows
                .is_empty()
        );
    }
    assert_eq!(
        col(
            &queries::READ_CONCEPT
                .run(&mut st.conn, params([("id", s("k"))]))
                .unwrap(),
            0,
            "review_interval_days"
        ),
        &Value::Int(3)
    );
    for valid_days in [1, 36_500] {
        let p = params([
            ("concept_id", s("k")),
            ("review_interval_days", Value::Int(valid_days)),
        ]);
        let r = queries::MASTERY_SET_REVIEW_INTERVAL
            .run(&mut st.conn, p)
            .unwrap();
        assert_eq!(col(&r, 0, "review_interval_days"), &Value::Int(valid_days));
        assert_eq!(
            col(
                &queries::READ_CONCEPT
                    .run(&mut st.conn, params([("id", s("k"))]))
                    .unwrap(),
                0,
                "review_interval_days"
            ),
            &Value::Int(valid_days)
        );
    }
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 0);

    // Reads still return their empty results.
    let r = queries::GET_QUESTION
        .run(&mut st.conn, params([("id", s("missing"))]))
        .unwrap();
    assert!(r.rows.is_empty());

    // The classifier: exactly these registered queries are writes. A new write is a write
    // automatically; this list only pins the classifier.
    let writes: Vec<_> = queries::ALL
        .iter()
        .filter(|q| q.is_write())
        .map(|q| q.name)
        .collect();
    assert_eq!(
        writes,
        [
            "meta_init",
            "graph_clock_init",
            "bump_graph_clock",
            "create_concept",
            "update_concept",
            "create_requires",
            "delete_requires",
            "set_dependents",
            "create_material",
            "create_subject",
            "link_concept_subject",
            "link_all_concepts_to_subject",
            "delete_concept_subject",
            "link_concept_material",
            "questions_create_mcq",
            "questions_create_numeric",
            "questions_create_short_exact",
            "questions_create_free_text",
            "submit_answer",
            "record_answer",
            "export_remove_keys",
            "questions_grade_free_text",
            "record_mastery_change",
            "mastery_touch_timestamps",
            "mastery_set_review_interval",
            "merge_questions",
            "merge_history",
            "merge_materials",
            "merge_related_out",
            "merge_related_in",
            "merge_related_between",
            "merge_delete",
            "link_related",
            "retire_concept",
            "restore_concept",
            "vector_set_embeddings",
        ]
    );
    let q = |text: &'static str| Query { name: "t", text };
    assert!(!q("MATCH (n) WHERE n.set = 'CREATE' RETURN n.merge AS m").is_write());
    assert!(!q("MATCH (n:SET) RETURN $create // CREATE (x)").is_write());
    assert!(q("match (n) set n.x = 1 return n").is_write());
    assert!(q("MATCH (n) DETACH DELETE n RETURN count(*)").is_write());
    assert!(q("MATCH (n) REMOVE n.x RETURN n").is_write());
    assert!(!q("CREATE CONSTRAINT c IF NOT EXISTS FOR (n:N) REQUIRE n.id IS UNIQUE").is_write());
    assert!(!q("CREATE VECTOR INDEX v IF NOT EXISTS FOR (n:N) ON n.e").is_write());
}

/// Review round 1, item 3: the classifier was fooled by `//` inside a string, escaped quotes,
/// block comments, map keys and aliases.
#[test]
fn write_classifier_handles_literals_comments_keys_and_aliases() {
    let q = |text: &'static str| Query { name: "t", text };
    for (text, write) in [
        // `//` inside a string is not a comment: the SET after it still counts.
        (
            "MATCH (n) WITH n, 'http://x' AS u SET n.u = u RETURN n",
            true,
        ),
        ("MATCH (n) WITH n, \"a//b\" AS u SET n.u = u RETURN n", true),
        // An escaped quote does not end the string early.
        ("MATCH (n) WHERE n.s = 'it\\'s SET x' RETURN n", false),
        ("MATCH (n) WHERE n.s = 'it\\'s' SET n.x = 1 RETURN n", true),
        // Block comments are comments.
        ("MATCH (n) /* CREATE (x) */ RETURN n", false),
        ("MATCH (n) /* a\nmulti-line SET */ RETURN n", false),
        ("MATCH (n) /* c */ SET n.x = 1 RETURN n", true),
        // Map keys and aliases are names, not clauses.
        ("RETURN {set: 1, create: 2} AS m", false),
        ("MATCH (n) WITH n AS set RETURN set", false),
        ("MATCH (n) WITH n AS merge RETURN merge.x AS delete", false),
        ("MATCH (`SET`) RETURN `CREATE`", false),
        ("MATCH (n) WITH n AS m SET m.x = 1 RETURN m", true),
    ] {
        assert_eq!(q(text).is_write(), write, "{text}");
    }
    // A `//` inside a string survives in code().
    assert!(
        q("RETURN 'http://x' AS u // note")
            .code()
            .contains("http://x")
    );
    assert!(!q("RETURN 'http://x' AS u // note").code().contains("note"));

    // Every registered write ends in a RETURN, so an applied write returns a row and only a
    // refusal returns none.
    for w in queries::ALL.iter().filter(|w| w.is_write()) {
        assert!(w.has_return(), "{} writes without RETURN", w.name);
    }
    assert!(!q("MATCH (n) SET n.x = 1").has_return());
    assert!(!q("MATCH (n) SET n.x = 1 // RETURN n").has_return());
}

/// Finding 2 (and review round 1, item 2): Rust checked time parameters only by name, and then
/// only `datetime($x)` / `date($x)` written directly, so `datetime({datetime: $when})` or
/// `localdatetime($l)` let an unchecked value reach Relate. Every parameter inside any temporal
/// call is found now, and one that is not the whole argument of `datetime` or `date` is refused.
#[test]
fn every_temporal_parameter_is_checked() {
    let checked: Vec<&str> = queries::REQUIRED_TIME_PARAMS
        .iter()
        .chain(queries::OPTIONAL_TIME_PARAMS)
        .chain(queries::DAY_PARAMS)
        .chain(queries::TIMEZONE_PARAMS)
        .copied()
        .collect();
    // Independent rule: every parameter that looks like a time (by name) and every parameter
    // inside a temporal call is on a checked list.
    for q in queries::ALL {
        let code = q.code();
        let names: Vec<String> = code
            .split('$')
            .skip(1)
            .map(|rest| {
                rest.chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect()
            })
            .collect();
        for n in &names {
            let timeish = n.ends_with("_at")
                || n.ends_with("_until")
                || ["at", "now", "day", "timezone"].contains(&n.as_str());
            assert!(
                !timeish || checked.contains(&n.as_str()),
                "{}: `${n}` looks like a time but is not on a checked list",
                q.name
            );
        }
        for p in q.temporal_params() {
            assert!(
                checked.contains(&p.name.as_str()),
                "{}: `${}` is used in {}(...) but is not on a checked list",
                q.name,
                p.name,
                p.func
            );
        }
    }

    // Each form is detected; (function, name, direct).
    let tp = |text: &'static str| -> Vec<(&'static str, String, bool)> {
        Query { name: "t", text }
            .temporal_params()
            .into_iter()
            .map(|p| (p.func, p.name, p.direct))
            .collect()
    };
    let one = |f: &'static str, n: &str, d: bool| vec![(f, n.to_string(), d)];
    assert_eq!(tp("RETURN datetime($when)"), one("datetime", "when", true));
    assert_eq!(tp("RETURN date( $on )"), one("date", "on", true));
    assert_eq!(tp("RETURN DateTime($w)"), one("datetime", "w", true));
    assert_eq!(
        tp("RETURN datetime({datetime: $when})"),
        one("datetime", "when", false)
    );
    assert_eq!(
        tp("RETURN datetime({epochSeconds: $x})"),
        one("datetime", "x", false)
    );
    assert_eq!(
        tp("RETURN datetime(coalesce($x, '2026-01-01T00:00:00Z'))"),
        one("datetime", "x", false)
    );
    assert_eq!(
        tp("RETURN localdatetime($l)"),
        one("localdatetime", "l", true)
    );
    assert_eq!(tp("RETURN time($t)"), one("time", "t", true));
    assert_eq!(tp("RETURN localtime($t)"), one("localtime", "t", true));
    assert_eq!(tp("RETURN duration($d)"), one("duration", "d", true));
    assert_eq!(
        tp("RETURN datetime.fromepoch($s, 0)"),
        one("datetime", "s", false)
    );
    assert_eq!(
        tp("RETURN date(datetime({datetime: datetime($a), timezone: $timezone}))"),
        vec![
            ("datetime", "a".to_string(), true),
            ("datetime", "timezone".to_string(), false)
        ]
    );
    // Not temporal, or in a comment or string: not found.
    assert!(tp("RETURN toUpper($x), 'datetime($y)' // datetime($z)").is_empty());
    assert!(tp("RETURN mydatetime($x), n.date($y)").is_empty());

    // At run time: the direct forms are checked whatever the name; any other form is refused
    // before it reaches Relate.
    let mut st = store();
    let run = |st: &mut Store, text: &'static str, p: Params| {
        Query { name: "t", text }.run(&mut st.conn, p)
    };
    let bad = s("2026-12-01T09:00Z");
    for text in [
        "RETURN datetime( $when ) AS t",
        "RETURN datetime({datetime: $when}) AS t",
        "RETURN localdatetime($when) AS t",
        "RETURN time($when) AS t",
        "RETURN datetime({epochSeconds: $when}) AS t",
        "RETURN datetime(coalesce($when, '2026-01-01T00:00:00Z')) AS t",
    ] {
        let err = run(&mut st, text, params([("when", bad.clone())])).unwrap_err();
        assert!(
            matches!(
                &err,
                Error::BadTimestamp { param, .. } | Error::UncheckedTimeParam { param, .. }
                    if param == "when"
            ),
            "{text}: {err}"
        );
    }
    assert!(matches!(
        run(
            &mut st,
            "RETURN datetime({datetime: $when}) AS t",
            params([("when", s("2026-12-01T09:00:00Z"))])
        ),
        Err(Error::UncheckedTimeParam { .. })
    ));
    assert!(matches!(
        run(
            &mut st,
            "RETURN date($on) AS d",
            params([("on", s("2026-12-1"))])
        ),
        Err(Error::BadDay { .. })
    ));
    run(
        &mut st,
        "RETURN datetime($when) AS t, date($on) AS d",
        params([("when", s("2026-12-01T09:00:00Z")), ("on", s("2026-12-01"))]),
    )
    .unwrap();
}

/// Review round 1, item 9: answer and question ids were not validated (`""`, spaces, a NUL were
/// stored, and a null `$id` created an Answer with no id).
#[test]
fn answer_and_question_ids_are_validated() {
    let mut st = store();
    st.concept("k");
    st.question("q", "k", "numeric");
    for bad in ["", " ", "a b", "x\0y", "A1", "-a", &"a".repeat(65), "é"] {
        assert!(
            matches!(
                grade::submit_answer(&mut st.conn, "q", bad, "17", NOW),
                Err(Error::BadId { what: "answer", .. })
            ),
            "{bad:?}"
        );
        let q = NewQuestion {
            id: bad.to_string(),
            concept_id: "k".into(),
            prompt: "p".into(),
            choices: vec![],
            key: Key::Numeric {
                value: 1.0,
                tolerance: 0.0,
            },
        };
        assert!(
            matches!(
                grade::create_question(&mut st.conn, &q, NOW),
                Err(Error::BadId {
                    what: "question",
                    ..
                })
            ),
            "{bad:?}"
        );
    }
    // The Cypher guards refuse a null or empty id on their own.
    for id in [Value::Null, s("")] {
        let mut p = Store::answer_params("x", "q", NOW);
        p.insert("id".into(), id.clone());
        assert!(matches!(
            queries::SUBMIT_ANSWER.run(&mut st.conn, p),
            Err(Error::NotApplied { .. })
        ));
        let p = params([
            ("id", id.clone()),
            ("concept_id", s("k")),
            ("prompt", s("p")),
            ("key_value", Value::Float(1.0)),
            ("key_tolerance", Value::Float(0.0)),
            ("now", s(NOW)),
        ]);
        assert!(matches!(
            queries::QUESTIONS_CREATE_NUMERIC.run(&mut st.conn, p),
            Err(Error::NotApplied { .. })
        ));
    }
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 0);
    assert_eq!(st.count("MATCH (q:Question) RETURN count(q)"), 1);
    st.answer("a-1_ok", "q", NOW);
}

/// Review round 1, item 7: `check_timezone` (jiff) accepts `Factory` and `posixrules`, which
/// Relate rejects, so every answer in such a store would fail. The store refuses them on open.
#[test]
fn timezones_relate_rejects_are_refused_on_open() {
    for tz in ["Factory", "posixrules"] {
        assert!(time::check_timezone(tz).is_ok(), "jiff knows {tz}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.rl");
        let r = schema::open(
            &path,
            &StoreConfig {
                timezone: tz.into(),
                ..Default::default()
            },
        );
        assert!(
            matches!(r, Err(Error::BadTimezone(ref z)) if z == tz),
            "{tz}"
        );
        // Review round 2, item 4: the zone is refused before the new store records it, so the
        // failed open leaves no Meta node (and so no bad zone) behind.
        let db = Database::open(path.to_str().unwrap()).unwrap();
        let mut c = db.connect().unwrap();
        assert_eq!(
            c.query("MATCH (m:Meta) RETURN count(m)").unwrap().rows,
            vec![vec![Value::Int(0)]],
            "{tz}"
        );
    }
    // A store whose stored timezone Relate rejects (written by an older build) is refused too.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.rl");
    {
        let (db, _) = schema::open(&path, &StoreConfig::default()).unwrap();
        db.connect()
            .unwrap()
            .query("MATCH (m:Meta) SET m.timezone = 'Factory'")
            .unwrap();
    }
    assert!(matches!(
        schema::open(&path, &StoreConfig::default()),
        Err(Error::BadTimezone(_))
    ));
}

/// An allowed temporal-call argument: a literal, a `$param`, a property of a node the query
/// MATCHes (a stored value, `meta.timezone`), or a map, list of arguments or temporal call made
/// of those. Anything else (a variable, an UNWIND row, a function call) could carry an unchecked
/// parameter in.
fn allowed_temporal_arg(arg: &str, code: &str) -> bool {
    let arg = arg.trim();
    let split_top = |s: &str| -> Vec<String> {
        let (mut depth, mut parts, mut cur) = (0, Vec::new(), String::new());
        for c in s.chars() {
            match c {
                '(' | '{' | '[' => depth += 1,
                ')' | '}' | ']' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
            cur.push(c);
        }
        parts.push(cur);
        parts
    };
    let parts = split_top(arg);
    if parts.len() > 1 {
        return parts.iter().all(|a| allowed_temporal_arg(a, code));
    }
    if arg == "''" || arg == "\"\"" {
        return true;
    }
    if !arg.is_empty()
        && arg.chars().next().unwrap().is_ascii_digit()
        && arg
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '-' | '+'))
    {
        return true;
    }
    let ident = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    if let Some(p) = arg.strip_prefix('$') {
        return ident(p);
    }
    if let Some(inner) = arg.strip_prefix('{').and_then(|a| a.strip_suffix('}')) {
        return split_top(inner).iter().all(|kv| {
            kv.split_once(':')
                .is_some_and(|(k, v)| ident(k.trim()) && allowed_temporal_arg(v, code))
        });
    }
    if let Some((var, prop)) = arg.split_once('.')
        && ident(var)
        && ident(prop)
    {
        return code.contains(&format!("({var}:"));
    }
    if let Some(open) = arg.find('(')
        && arg.ends_with(')')
    {
        let name = arg[..open].trim().trim_matches('`').to_lowercase();
        let base = name.split('.').next().unwrap_or("");
        return queries::TEMPORAL_FUNCTIONS.contains(&base)
            && split_top(&arg[open + 1..arg.len() - 1])
                .iter()
                .all(|a| allowed_temporal_arg(a, code));
    }
    false
}

/// Review round 2, item 3: a parameter can reach a temporal call through a variable (`WITH $w AS
/// w RETURN datetime(w)`) or a backtick-quoted name, where the scan cannot see it. No registered
/// query does that: every temporal call's argument is a literal, a parameter, a stored node
/// property, or a map or temporal call of those.
#[test]
fn every_temporal_call_argument_in_a_registered_query_is_checkable() {
    let mut calls = 0;
    for q in queries::ALL {
        let code = q.code();
        for (func, arg) in q.temporal_calls() {
            assert!(
                allowed_temporal_arg(&arg, &code),
                "{}: {func}({arg}) passes something the time check cannot see",
                q.name
            );
            calls += 1;
        }
    }
    assert!(calls >= 15, "{calls}");

    // The rule catches the indirect forms...
    let calls_of = |text: &'static str| Query { name: "t", text }.temporal_calls();
    for text in [
        "WITH $w AS w RETURN datetime(w)",
        "UNWIND $rows AS r RETURN datetime(r.at)",
        "RETURN datetime(coalesce($x, '2026-01-01T00:00:00Z'))",
        "RETURN datetime({datetime: toString($x)})",
        "WITH $w AS w RETURN duration.inSeconds(w, datetime($now))",
        "MATCH (c:Concept) RETURN duration.inSeconds(coalesce(c.last_correct_at, c.mastered_at), datetime($now))",
    ] {
        let code = Query { name: "t", text }.code();
        let calls = calls_of(text);
        assert!(!calls.is_empty(), "{text}");
        assert!(
            calls.iter().any(|(_, a)| !allowed_temporal_arg(a, &code)),
            "{text} was allowed"
        );
    }
    // ...and allows the forms the registered queries use.
    for text in [
        "RETURN datetime($now)",
        "MATCH (meta:Meta) RETURN date(datetime({datetime: datetime($a), timezone: meta.timezone}))",
        "RETURN datetime({datetime: datetime('2000-01-01T00:00:00Z'), timezone: $timezone})",
        "MATCH (c:Concept) RETURN duration.inSeconds(c.last_correct_at, datetime($now))",
    ] {
        let code = Query { name: "t", text }.code();
        for (f, a) in calls_of(text) {
            assert!(allowed_temporal_arg(&a, &code), "{text}: {f}({a})");
        }
    }

    // A backtick-quoted function name is still a temporal call, and is checked at run time.
    let q = Query {
        name: "t",
        text: "RETURN `datetime`($x) AS t, `DATE`( $d ) AS d",
    };
    let found: Vec<_> = q
        .temporal_params()
        .into_iter()
        .map(|p| (p.func, p.name, p.direct))
        .collect();
    assert_eq!(
        found,
        vec![
            ("datetime", "x".to_string(), true),
            ("date", "d".to_string(), true)
        ]
    );
    let mut st = store();
    assert!(matches!(
        q.run(
            &mut st.conn,
            params([("x", s("2026-12-01T09:00Z")), ("d", s("2026-12-01"))])
        ),
        Err(Error::BadTimestamp { .. })
    ));
    // A backtick-quoted name is still not a clause keyword.
    assert!(
        !Query {
            name: "t",
            text: "MATCH (`SET`) RETURN `CREATE`"
        }
        .is_write()
    );
}
