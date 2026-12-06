//! Review-fix tests: cycle checks of any length, polynomial prerequisite walks, answer-key
//! isolation, time handling, query guards, schema versioning and ordering.

use std::time::{Duration, Instant};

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

fn col<'a>(r: &'a QueryResult, row: usize, name: &str) -> &'a Value {
    let i = r.header.columns.iter().position(|c| c == name).unwrap();
    &r.rows[row][i]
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
        !queries::CREATE_REQUIRES
            .run(&mut self.conn, params([("from", s(from)), ("to", s(to))]))
            .unwrap()
            .rows
            .is_empty()
    }

    fn question(&mut self, id: &str, concept: &str, kind: &str, key: &str) {
        queries::CREATE_QUESTION
            .run_applied(
                &mut self.conn,
                params([
                    ("id", s(id)),
                    ("concept_id", s(concept)),
                    ("kind", s(kind)),
                    ("prompt", s("prompt")),
                    ("key", s(key)),
                    ("choices", Value::Null),
                    ("now", s(NOW)),
                ]),
            )
            .unwrap();
    }

    fn answer_params(&self, id: &str, question: &str, grader: &str, at: &str) -> Params {
        params([
            ("id", s(id)),
            ("question_id", s(question)),
            ("verbatim", s("v")),
            ("correct", Value::Bool(true)),
            ("grader", s(grader)),
            ("answered_at", s(at)),
            ("day", s(&time::local_day(at, "UTC").unwrap())),
        ])
    }

    fn answer(&mut self, id: &str, question: &str, grader: &str, at: &str) -> QueryResult {
        let p = self.answer_params(id, question, grader, at);
        queries::RECORD_ANSWER
            .run_applied(&mut self.conn, p)
            .unwrap()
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
fn no_query_but_read_question_key_returns_an_answer_key() {
    let mut st = store();
    st.concept("k");
    let keys = [
        ("q-num", "numeric", "KEYVAL-num-17"),
        ("q-mcq", "mcq", "KEYVAL-mcq-b"),
        ("q-ft", "free_text", "KEYVAL-rubric-ft"),
    ];
    for (id, kind, key) in keys {
        st.question(id, "k", kind, key);
    }
    st.answer("a1", "q-num", "keystone", NOW);
    st.answer("a2", "q-ft", "model", NOW);
    st.concept("j");
    assert!(st.requires("k", "j"));
    queries::LINK_CONCEPT_MATERIAL
        .run(
            &mut st.conn,
            params([("concept_id", s("k")), ("material_id", s("m"))]),
        )
        .unwrap();
    queries::RECORD_MASTERY_CHANGE
        .run_applied(
            &mut st.conn,
            Store::change_params("m1", "k", "seen", &["a1"]),
        )
        .unwrap();

    let leaks = |rows: &QueryResult| -> bool {
        let dump = format!("{:?}", rows.rows);
        keys.iter().any(|(_, _, k)| dump.contains(k))
    };

    // Negative control: the scanner does see a key returned as a whole node, a map or a list.
    for q in [
        "MATCH (:Question)-[:HAS_KEY]->(k) RETURN k",
        "MATCH (q:Question)-[:HAS_KEY]->(k) RETURN {q: q.id, k: k} AS m",
        "MATCH (:Question)-[:HAS_KEY]->(k) RETURN collect(k.key) AS keys",
    ] {
        assert!(leaks(&st.conn.query(q).unwrap()), "scanner missed {q}");
    }

    let sample = |name: &str| -> Params {
        match name {
            "read_concept" | "concept_history" | "prerequisite_layer" | "update_concept" => {
                let mut p = params([("id", s("k")), ("name", s("k")), ("description", s("d"))]);
                p.insert("frontier".into(), str_list(["k"]));
                p
            }
            "dependent_layer" => params([("frontier", str_list(["j"]))]),
            "get_question" | "read_question_key" => params([("id", s("q-num"))]),
            n if n.starts_with("schema_") => Params::new(),
            _ => Params::new(),
        }
    };
    let mut checked = 0;
    for q in queries::ALL {
        // Only reads and the schema statements are run here; writes were run above and return
        // ids only (checked below with the same scanner).
        let reads = [
            "read_concept",
            "list_concepts",
            "list_requires",
            "prerequisite_layer",
            "dependent_layer",
            "list_dependents",
            "audit_dependents",
            "get_question",
            "list_answers",
            "concept_history",
            "meta_read",
        ];
        if q.name == "read_question_key" {
            let r = q.run(&mut st.conn, sample(q.name)).unwrap();
            assert_eq!(col(&r, 0, "key"), &s("KEYVAL-num-17"));
            assert!(leaks(&r));
            continue;
        }
        if reads.contains(&q.name) || q.name.starts_with("schema_") {
            let r = q.run(&mut st.conn, sample(q.name)).unwrap();
            assert!(!leaks(&r), "{} returned an answer key", q.name);
            checked += 1;
        }
    }
    assert!(checked >= 11);

    // Every question listing is key-free, and the text of every query other than the two that
    // write and read keys never mentions the key node.
    for q in queries::ALL {
        let mentions = q.code().contains("AnswerKey") || q.code().contains("HAS_KEY");
        assert_eq!(
            mentions,
            ["create_question", "read_question_key"].contains(&q.name),
            "{}",
            q.name
        );
    }
    // Writes return ids only.
    let r = queries::CREATE_QUESTION
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("q-extra")),
                ("concept_id", s("k")),
                ("kind", s("numeric")),
                ("prompt", s("p")),
                ("key", s("KEYVAL-extra")),
                ("choices", Value::Null),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    assert!(!format!("{:?}", r.rows).contains("KEYVAL"));
    // The Question node itself holds no key.
    assert_eq!(
        st.count("MATCH (q:Question) WHERE q.key IS NOT NULL RETURN count(q)"),
        0
    );
}

// 4. Time -------------------------------------------------------------------------------------

#[test]
fn null_and_non_utc_times_are_rejected_in_rust_and_in_cypher() {
    let mut st = store();
    st.concept("k");
    st.question("q", "k", "numeric", "key");
    st.answer("a1", "q", "keystone", NOW);

    // Each write with its timestamp parameter.
    type Case = (Query, Params, &'static str);
    let cases = |st: &Store| -> Vec<Case> {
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
                queries::CREATE_QUESTION,
                params([
                    ("id", s("q2")),
                    ("concept_id", s("k")),
                    ("kind", s("numeric")),
                    ("prompt", s("p")),
                    ("key", s("key")),
                    ("choices", Value::Null),
                    ("now", s(NOW)),
                ]),
                "now",
            ),
            (
                queries::RECORD_ANSWER,
                st.answer_params("a2", "q", "keystone", NOW),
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
        ]
    };
    let bad_values = [
        Value::Null,
        s("2026-12-01T09:00:00"),
        s("2026-12-01T09:00:00+00:00"),
        s("2026-12-01T14:30:00+05:30"),
        s("2026-12-01T09:00:00z"),
        s("garbage"),
        Value::Int(5),
    ];
    for (q, p, field) in cases(&st) {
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
    assert_eq!(st.count("MATCH (q:Question) RETURN count(q)"), 1);
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 1);
    assert_eq!(st.count("MATCH (m:MasteryChange) RETURN count(m)"), 0);

    // The Cypher guard holds on its own: bypass the Rust check and pass null straight to Relate.
    for (q, p, field) in cases(&st) {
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
    assert_eq!(st.count("MATCH (q:Question) RETURN count(q)"), 1);
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 1);
    assert_eq!(st.count("MATCH (m:MasteryChange) RETURN count(m)"), 0);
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
    st.question("q", "k", "numeric", "key");
    let r = st.answer("a1", "q", "keystone", "2026-12-01T09:00:00.250Z");
    assert_eq!(col(&r, 0, "day"), &s("2026-12-01"));
    let r = queries::LIST_ANSWERS
        .run(&mut st.conn, Params::new())
        .unwrap();
    let at = format!("{:?}", col(&r, 0, "answered_at"));
    assert!(at.contains("2026-12-01T09:00:00.25"), "{at}");
}

#[test]
fn bad_day_is_rejected() {
    let mut st = store();
    st.concept("k");
    st.question("q", "k", "numeric", "key");
    for bad in [
        Value::Null,
        s("2026-12-1"),
        s("2026-13-01"),
        s("12/01/2026"),
        s("2026-12-01T00:00:00Z"),
    ] {
        let mut p = st.answer_params("a1", "q", "keystone", NOW);
        p.insert("day".into(), bad.clone());
        assert!(
            matches!(
                queries::RECORD_ANSWER.run(&mut st.conn, p).unwrap_err(),
                Error::BadDay { .. }
            ),
            "{bad:?}"
        );
    }
    // Null day is refused by the Cypher guard as well.
    let mut p = st.answer_params("a1", "q", "keystone", NOW);
    p.insert("day".into(), Value::Null);
    assert!(
        st.conn
            .query_with_params(queries::RECORD_ANSWER.text, p)
            .unwrap()
            .rows
            .is_empty()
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
    st.question("q", "k", "numeric", "key");
    let at = "2026-12-01T18:45:00Z";
    let tz = schema::meta(&mut st.conn).unwrap().timezone;
    let mut p = st.answer_params("a1", "q", "keystone", at);
    p.insert("day".into(), s(&time::local_day(at, &tz).unwrap()));
    let r = queries::RECORD_ANSWER.run_applied(&mut st.conn, p).unwrap();
    assert_eq!(col(&r, 0, "day"), &s("2026-12-02"));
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
        assert!(
            queries::UPDATE_CONCEPT
                .run(&mut st.conn, p.clone())
                .unwrap()
                .rows
                .is_empty()
        );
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
fn record_answer_guards() {
    let mut st = store();
    st.concept("k");
    st.question("q-num", "k", "numeric", "key");
    st.question("q-ft", "k", "free_text", "rubric");

    // question_kind is read from the Question, even if a caller passes another one.
    let mut p = st.answer_params("a1", "q-num", "keystone", NOW);
    p.insert("question_kind".into(), s("free_text"));
    let r = queries::RECORD_ANSWER.run_applied(&mut st.conn, p).unwrap();
    assert_eq!(col(&r, 0, "question_kind"), &s("numeric"));
    let r = st.answer("a2", "q-ft", "model", NOW);
    assert_eq!(col(&r, 0, "question_kind"), &s("free_text"));

    let refused = [
        ("a3", "q-ft", "keystone"),
        ("a4", "q-num", "student"),
        ("a5", "q-num", "Keystone"),
        ("a6", "q-num", ""),
        ("a7", "missing", "keystone"),
    ];
    for (id, q, grader) in refused {
        let p = st.answer_params(id, q, grader, NOW);
        assert!(
            queries::RECORD_ANSWER
                .run(&mut st.conn, p.clone())
                .unwrap()
                .rows
                .is_empty(),
            "{id}"
        );
        assert!(matches!(
            queries::RECORD_ANSWER.run_applied(&mut st.conn, p),
            Err(Error::NotApplied {
                query: "record_answer"
            })
        ));
    }
    let mut p = st.answer_params("a8", "q-num", "keystone", NOW);
    p.insert("grader".into(), Value::Null);
    assert!(
        queries::RECORD_ANSWER
            .run(&mut st.conn, p)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(st.count("MATCH (a:Answer) RETURN count(a)"), 2);
    // A refused write does not consume a sequence number.
    let r = st.answer("a9", "q-num", "keystone", NOW);
    assert_eq!(col(&r, 0, "seq"), &Value::Int(3));
}

#[test]
fn record_mastery_change_guards() {
    let mut st = store();
    for c in ["k", "other"] {
        st.concept(c);
    }
    st.question("q-k", "k", "numeric", "key");
    st.question("q-o", "other", "numeric", "key");
    st.answer("a-k", "q-k", "keystone", NOW);
    st.answer("a-o", "q-o", "keystone", NOW);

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
        assert!(
            queries::RECORD_MASTERY_CHANGE
                .run(&mut st.conn, p.clone())
                .unwrap()
                .rows
                .is_empty()
        );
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
        assert_eq!(meta.schema_version, 3);
        assert_eq!(schema::SCHEMA_VERSION, 3);
        db.connect()
            .unwrap()
            .query("MATCH (m:Meta) SET m.schema_version = 4")
            .unwrap();
    }
    for _ in 0..2 {
        assert!(matches!(
            schema::open(&path, &config),
            Err(Error::SchemaVersion {
                stored: 4,
                supported: 3
            })
        ));
        assert!(matches!(
            schema::open_read_only(&path),
            Err(Error::SchemaVersion { stored: 4, .. })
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
            vec![vec![Value::Int(4)]]
        );
        c.query("MATCH (m:Meta) SET m.schema_version = 2").unwrap();
    }
    // An older store has no migration either.
    assert!(matches!(
        schema::open(&path, &config),
        Err(Error::SchemaVersion {
            stored: 2,
            supported: 3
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
        st.question("q", "k", "numeric", "key");
        // Same timestamp for every answer; ids sort the opposite way to insertion order.
        for id in ["z", "y", "x"] {
            st.answer(id, "q", "keystone", NOW);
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
    let r = st.answer("w", "q", "keystone", NOW);
    assert_eq!(col(&r, 0, "seq"), &Value::Int(6));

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
