//! T1.2 acceptance: concept-graph writes (src/graph.rs) and the stored `dependents` count.
//! Dependents match hand counts after adds and removals, stay fast on a dense diamond DAG,
//! refusals are typed errors, and a change commits with its recompute or not at all.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::common::{Store, count, store};
use keystone::graph::{self, NewConcept, NewMaterial, count_reachable};
use keystone::queries::{self, params, s};
use keystone::relate::{Connection, Value};
use keystone::schema::{self, StoreConfig};
use keystone::{Error, grade, graph_walk};

const NOW: &str = "2026-12-01T09:00:00Z";

fn concept(id: &str, prerequisites: &[&str], materials: &[&str]) -> NewConcept {
    NewConcept {
        id: id.into(),
        name: id.to_uppercase(),
        description: format!("about {id}"),
        prerequisites: prerequisites.iter().map(|p| p.to_string()).collect(),
        materials: materials.iter().map(|m| m.to_string()).collect(),
    }
}

fn material(id: &str) -> NewMaterial {
    NewMaterial {
        id: id.into(),
        title: format!("Chapter {id}"),
        source: "notes".into(),
    }
}

/// Every concept's stored `dependents`, by id.
fn dependents(conn: &mut Connection) -> BTreeMap<String, i64> {
    let r = queries::LIST_DEPENDENTS
        .run(conn, Default::default())
        .unwrap();
    r.rows
        .iter()
        .map(|row| match (&row[0], &row[1]) {
            (Value::String(id), Value::Int(n)) => (id.to_string(), *n),
            v => panic!("{v:?}"),
        })
        .collect()
}

fn want(pairs: &[(&str, i64)]) -> BTreeMap<String, i64> {
    pairs.iter().map(|(id, n)| (id.to_string(), *n)).collect()
}

/// The oracle: `audit_dependents` recounts every concept's dependents from scratch (by
/// shortest-path existence, independent of `count_reachable`) and returns the wrong ones.
fn audit(conn: &mut Connection) {
    let r = queries::AUDIT_DEPENDENTS
        .run(conn, Default::default())
        .unwrap();
    assert!(
        r.rows.is_empty(),
        "stored dependents are wrong: {:?}",
        r.rows
    );
}

fn edges(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// The hand-counted DAG (arrows point at prerequisites):
///
/// ```text
/// speed -> rates -> ratios -> fractions
///               \         \-> division
///                \-----------> division
/// percent -> ratios
/// ```
fn seed(st: &mut Store) {
    // Two calls: the second names prerequisites that the first stored.
    let added = graph::add_concepts(
        &mut st.conn,
        &[material("ch1")],
        &[
            concept("fractions", &[], &["ch1"]),
            concept("division", &[], &["ch1"]),
            concept("ratios", &["fractions", "division"], &["ch1"]),
        ],
        NOW,
    )
    .unwrap();
    assert_eq!(added.new_concepts, ["fractions", "division", "ratios"]);
    assert!(added.existing_concepts.is_empty());
    assert_eq!(
        added.new_edges,
        edges(&[("ratios", "fractions"), ("ratios", "division")])
    );
    assert!(added.existing_edges.is_empty());
    assert_eq!(added.dependents_changed, 2);
    audit(&mut st.conn);
    let added = graph::add_concepts(
        &mut st.conn,
        &[material("ch2")],
        &[
            concept("speed", &["rates"], &["ch2"]),
            concept("percent", &["ratios"], &["ch1", "ch2"]),
            concept("rates", &["ratios", "division"], &["ch2"]),
        ],
        NOW,
    )
    .unwrap();
    assert_eq!(added.new_edges.len(), 4);
    audit(&mut st.conn);
}

#[test]
fn dependents_match_a_hand_counted_dag_after_adds() {
    let mut st = store();
    seed(&mut st);
    let hand = want(&[
        ("speed", 0),
        ("percent", 0),
        ("rates", 1),     // speed
        ("ratios", 3),    // percent, rates, speed
        ("division", 4),  // ratios, rates, percent, speed (rates twice: counted once)
        ("fractions", 4), // ratios, percent, rates, speed
    ]);
    assert_eq!(dependents(&mut st.conn), hand);

    // read_concept and list_concepts show the same stored value.
    let r = queries::READ_CONCEPT
        .run(&mut st.conn, params([("id", s("division"))]))
        .unwrap();
    let i = r
        .header
        .columns
        .iter()
        .position(|c| c == "dependents")
        .unwrap();
    assert_eq!(r.rows[0][i], Value::Int(4));

    // Materials and links were written in the same calls.
    assert_eq!(count(&mut st.conn, "MATCH (m:Material) RETURN count(m)"), 2);
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (:Concept)-[l:FROM_MATERIAL]->(:Material) RETURN count(l)"
        ),
        7
    );

    // Repeating a call changes nothing: concepts, edges and counts are kept.
    let again = graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("rates", &["ratios"], &[])],
        NOW,
    )
    .unwrap();
    assert_eq!(again.dependents_changed, 0);
    assert!(again.new_concepts.is_empty());
    assert_eq!(again.existing_concepts, ["rates"]);
    assert!(again.new_edges.is_empty());
    assert_eq!(again.existing_edges, edges(&[("rates", "ratios")]));
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[r:REQUIRES]->() RETURN count(r)"),
        6
    );
    assert_eq!(dependents(&mut st.conn), hand);

    // A new concept on top raises every count below it by one.
    let added = graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("unit_rates", &["speed", "percent"], &[])],
        NOW,
    )
    .unwrap();
    assert_eq!(added.dependents_changed, 6);
    assert_eq!(added.new_concepts, ["unit_rates"]);
    assert_eq!(
        added.new_edges,
        edges(&[("unit_rates", "speed"), ("unit_rates", "percent")])
    );
    audit(&mut st.conn);
    let mut raised: BTreeMap<_, _> = hand.iter().map(|(k, v)| (k.clone(), v + 1)).collect();
    raised.insert("unit_rates".into(), 0);
    assert_eq!(dependents(&mut st.conn), raised);

    // The counts are stored: a reopened store reads the same values.
    let path = st.dir.path().join("t.rl");
    drop(st.conn);
    drop(st._db);
    let (db, _) = schema::open(&path, &StoreConfig::default()).unwrap();
    let mut c = db.connect().unwrap();
    assert_eq!(dependents(&mut c), raised);
    audit(&mut c);
}

#[test]
fn dependents_follow_edge_removal_and_re_adding() {
    let mut st = store();
    seed(&mut st);
    let before = dependents(&mut st.conn);

    assert!(graph::remove_requires(&mut st.conn, "rates", "ratios").unwrap());
    assert_eq!(
        dependents(&mut st.conn),
        want(&[
            ("speed", 0),
            ("percent", 0),
            ("rates", 1),     // speed
            ("ratios", 1),    // percent
            ("division", 4),  // ratios, percent, rates (direct), speed
            ("fractions", 2), // ratios, percent
        ])
    );
    audit(&mut st.conn);
    // Removing an edge that is not there is harmless and writes nothing.
    assert!(!graph::remove_requires(&mut st.conn, "rates", "ratios").unwrap());
    // An unknown concept is an error, as for add_requires.
    assert!(matches!(
        graph::remove_requires(&mut st.conn, "nope", "ratios"),
        Err(Error::UnknownConcept(id)) if id == "nope"
    ));
    assert!(matches!(
        graph::remove_requires(&mut st.conn, "ratios", "nope"),
        Err(Error::UnknownConcept(id)) if id == "nope"
    ));

    // The second path to division keeps it at 4; removing it too drops rates and speed.
    assert!(graph::remove_requires(&mut st.conn, "rates", "division").unwrap());
    assert_eq!(dependents(&mut st.conn)["division"], 2);
    audit(&mut st.conn);

    assert!(graph::add_requires(&mut st.conn, "rates", "ratios").unwrap() > 0);
    assert!(graph::add_requires(&mut st.conn, "rates", "division").unwrap() == 0);
    assert_eq!(dependents(&mut st.conn), before);
    audit(&mut st.conn);

    // The dependents walk lists what rests on a concept, nearest first, with the concept each
    // was first reached through: speed -> rates -> ratios -> fractions.
    let rest: Vec<_> = graph_walk::concept_dependents(&mut st.conn, "fractions")
        .unwrap()
        .into_iter()
        .map(|d| (d.id, d.depth, d.via))
        .collect();
    assert_eq!(
        rest,
        [
            ("ratios", 1, "fractions"),
            ("percent", 2, "ratios"),
            ("rates", 2, "ratios"),
            ("speed", 3, "rates"),
        ]
        .map(|(id, d, via)| (id.to_string(), d, via.to_string()))
    );
    // Prerequisites the same way; division is reached at depth 1 from rates, not via ratios.
    let pre: Vec<_> = graph_walk::concept_prerequisites(&mut st.conn, "speed")
        .unwrap()
        .into_iter()
        .map(|d| (d.id, d.depth, d.via))
        .collect();
    assert_eq!(
        pre,
        [
            ("rates", 1, "speed"),
            ("division", 2, "rates"),
            ("ratios", 2, "rates"),
            ("fractions", 3, "ratios"),
        ]
        .map(|(id, d, via)| (id.to_string(), d, via.to_string()))
    );
}

/// `layers` layers of `width` concepts; every concept requires every concept in the next layer.
fn diamond(width: usize, layers: usize) -> Vec<NewConcept> {
    (0..layers)
        .flat_map(|l| {
            (0..width).map(move |i| NewConcept {
                id: format!("L{l}_{i}"),
                name: format!("L{l}_{i}"),
                description: "d".into(),
                prerequisites: if l + 1 < layers {
                    (0..width).map(|j| format!("L{}_{j}", l + 1)).collect()
                } else {
                    Vec::new()
                },
                materials: Vec::new(),
            })
        })
        .collect()
}

#[test]
fn dependents_on_the_4x9_diamond_are_correct_and_fast() {
    let mut st = store();
    let t = Instant::now();
    let added = graph::add_concepts(&mut st.conn, &[], &diamond(4, 9), NOW).unwrap();
    let took = t.elapsed();
    // 20 s, not 5 s: the bound guards the minutes-scale planner blowup of #53, and on a
    // loaded machine this add alone measured 5.1–6.2 s (passes unloaded in ~1 s), so 5 s
    // flaked under load variance. 20 s is still thirty times below the blowup.
    assert!(
        took < Duration::from_secs(20),
        "adding the diamond took {took:?}"
    );
    assert_eq!(added.new_edges.len(), 8 * 16);
    // A concept in layer l is required, transitively, by every concept in the l layers above.
    let want: BTreeMap<String, i64> = (0..9)
        .flat_map(|l| (0..4).map(move |i| (format!("L{l}_{i}"), 4 * l as i64)))
        .collect();
    assert_eq!(dependents(&mut st.conn), want);
    audit(&mut st.conn);

    // One edge change on the dense graph: a new top concept, then removing a bottom edge.
    let t = Instant::now();
    graph::add_concepts(&mut st.conn, &[], &[concept("top", &["L0_0"], &[])], NOW).unwrap();
    assert_eq!(dependents(&mut st.conn)["L8_3"], 33);
    assert!(graph::remove_requires(&mut st.conn, "L7_0", "L8_0").unwrap());
    let took = t.elapsed();
    assert!(took < Duration::from_secs(5), "two changes took {took:?}");
    // L8_0 is still required by L7_1..L7_3, so everything above them still reaches it; only
    // L7_0, whose prerequisites are all in layer 8, no longer does.
    assert_eq!(dependents(&mut st.conn)["L8_0"], 32);
    assert_eq!(dependents(&mut st.conn)["L8_1"], 33);
    assert_eq!(dependents(&mut st.conn)["L7_0"], 29);
    audit(&mut st.conn);

    // Negative control: the audit reports a wrong stored count.
    st.conn
        .query("MATCH (c:Concept {id: 'L8_0'}) SET c.dependents = 0")
        .unwrap();
    let r = queries::AUDIT_DEPENDENTS
        .run(&mut st.conn, Default::default())
        .unwrap();
    assert_eq!(r.rows, vec![vec![s("L8_0"), Value::Int(0), Value::Int(32)]]);

    // A missing stored count is reported too, not hidden by `n <> null`.
    st.conn
        .query("MATCH (c:Concept {id: 'L8_0'}) REMOVE c.dependents")
        .unwrap();
    let r = queries::AUDIT_DEPENDENTS
        .run(&mut st.conn, Default::default())
        .unwrap();
    assert_eq!(r.rows, vec![vec![s("L8_0"), Value::Null, Value::Int(32)]]);
}

#[test]
fn refused_edges_are_typed_errors_and_write_nothing() {
    let mut st = store();
    seed(&mut st);
    let before = dependents(&mut st.conn);
    let edges = |c: &mut Connection| count(c, "MATCH ()-[r:REQUIRES]->() RETURN count(r)");
    let n = edges(&mut st.conn);

    let err = graph::add_requires(&mut st.conn, "fractions", "speed").unwrap_err();
    assert!(
        matches!(&err, Error::Cycle { from, to } if from == "fractions" && to == "speed"),
        "{err:?}"
    );
    assert!(err.to_string().contains("cycle"), "{err}");
    // A 2-cycle, the shortest kind.
    assert!(matches!(
        graph::add_requires(&mut st.conn, "ratios", "rates"),
        Err(Error::Cycle { .. })
    ));
    assert!(matches!(
        graph::add_requires(&mut st.conn, "rates", "rates"),
        Err(Error::SelfRequires(id)) if id == "rates"
    ));
    assert!(matches!(
        graph::add_requires(&mut st.conn, "rates", "nope"),
        Err(Error::UnknownConcept(id)) if id == "nope"
    ));
    assert!(matches!(
        graph::add_requires(&mut st.conn, "nope", "rates"),
        Err(Error::UnknownConcept(id)) if id == "nope"
    ));
    assert_eq!(edges(&mut st.conn), n);
    assert_eq!(dependents(&mut st.conn), before);

    // The same refusals inside add_concepts.
    assert!(matches!(
        graph::add_concepts(&mut st.conn, &[], &[concept("x", &["x"], &[])], NOW),
        Err(Error::SelfRequires(id)) if id == "x"
    ));
    assert!(matches!(
        graph::add_concepts(&mut st.conn, &[], &[concept("x", &["missing"], &[])], NOW),
        Err(Error::UnknownConcept(id)) if id == "missing"
    ));
    assert!(matches!(
        graph::add_concepts(&mut st.conn, &[], &[concept("x", &[], &["ch9"])], NOW),
        Err(Error::UnknownMaterial(id)) if id == "ch9"
    ));
    assert!(matches!(
        graph::add_concepts(
            &mut st.conn,
            &[],
            &[concept("x", &[], &[])],
            "2026-12-01T09:00:00+05:30"
        ),
        Err(Error::BadTimestamp { .. })
    ));
    assert_eq!(
        count(&mut st.conn, "MATCH (c:Concept {id: 'x'}) RETURN count(c)"),
        0
    );
    audit(&mut st.conn);
}

#[test]
fn a_change_commits_with_its_recompute_or_not_at_all() {
    let mut st = store();
    seed(&mut st);
    let before = dependents(&mut st.conn);
    let snapshot = |c: &mut Connection| {
        (
            count(c, "MATCH (n) RETURN count(n)"),
            count(c, "MATCH ()-[r]->() RETURN count(r)"),
        )
    };
    let state = snapshot(&mut st.conn);

    // 1. A batch refused at its last edge leaves none of its materials, concepts or edges.
    let err = graph::add_concepts(
        &mut st.conn,
        &[material("ch3")],
        &[
            concept("a", &["speed"], &["ch3"]),
            concept("b", &["a"], &["ch3"]),
            concept("division2", &["b"], &[]),
            // fractions <- ratios <- rates <- speed <- a <- b: closing it is a cycle.
            concept("fractions", &["b"], &[]),
        ],
        NOW,
    )
    .unwrap_err();
    assert!(matches!(err, Error::Cycle { .. }), "{err:?}");
    assert_eq!(snapshot(&mut st.conn), state);
    assert_eq!(dependents(&mut st.conn), before);
    assert!(
        !st.conn.in_transaction(),
        "the failed batch was rolled back"
    );
    audit(&mut st.conn);

    // 2. A failure in the recompute itself undoes the change it followed. The change adds an edge
    //    (which would raise counts) and a concept with no id, which the recompute refuses
    //    (Error::BadValue) after the edge is written.
    let err = graph::change(&mut st.conn, |conn| {
        queries::CREATE_REQUIRES
            .run_applied(conn, params([("from", s("percent")), ("to", s("speed"))]))?;
        conn.query("CREATE (:Concept {name: 'no id'})")?;
        Ok(())
    })
    .unwrap_err();
    assert!(
        matches!(err, Error::BadValue { field: "id", .. }),
        "{err:?}"
    );
    assert_eq!(snapshot(&mut st.conn), state);
    assert_eq!(dependents(&mut st.conn), before);

    // 3. The recompute sees the change's uncommitted writes, and both commit together.
    let (_, changed) = graph::change(&mut st.conn, |conn| {
        queries::CREATE_REQUIRES
            .run_applied(conn, params([("from", s("percent")), ("to", s("speed"))]))?;
        Ok(())
    })
    .unwrap();
    assert_eq!(changed, 2, "speed and rates gain percent");
    assert_eq!(dependents(&mut st.conn)["speed"], 1);
    audit(&mut st.conn);

    // 4. Inside a caller's transaction the change joins it, and the caller's rollback undoes it.
    let before = dependents(&mut st.conn);
    st.conn.begin().unwrap();
    graph::add_concepts(&mut st.conn, &[], &[concept("top", &["percent"], &[])], NOW).unwrap();
    assert!(st.conn.in_transaction());
    assert_eq!(dependents(&mut st.conn)["percent"], 1);
    st.conn.rollback().unwrap();
    assert_eq!(dependents(&mut st.conn), before);
    audit(&mut st.conn);
}

#[test]
fn a_failed_joined_change_rolls_back_the_callers_transaction() {
    let mut st = store();
    seed(&mut st);
    let before = dependents(&mut st.conn);
    st.conn.begin().unwrap();
    // The caller's own write, earlier in the same transaction.
    queries::CREATE_MATERIAL
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("mine")),
                ("title", s("t")),
                ("source", s("s")),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    // new1 and a are written before a2 -> x is refused (x does not exist).
    let err = graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("new1", &[], &[]),
            concept("a", &["a2"], &[]),
            concept("a2", &["x"], &[]),
        ],
        NOW,
    )
    .unwrap_err();
    match &err {
        Error::RolledBack { cause } => {
            assert!(
                matches!(&**cause, Error::UnknownConcept(id) if id == "x"),
                "{cause:?}"
            )
        }
        e => panic!("{e:?}"),
    }
    assert!(err.to_string().contains("rolled back"), "{err}");
    assert!(
        !st.conn.in_transaction(),
        "the caller's transaction is gone"
    );
    for q in [
        "MATCH (c:Concept) WHERE c.id IN ['new1', 'a', 'a2'] RETURN count(c)",
        "MATCH (m:Material {id: 'mine'}) RETURN count(m)",
    ] {
        assert_eq!(count(&mut st.conn, q), 0, "{q}");
    }
    assert_eq!(dependents(&mut st.conn), before);
    audit(&mut st.conn);
}

/// Two connections on one store, interleaved by hand. A's change runs in its own transaction
/// (`graph::change`); on its first attempt, after A has bumped the graph clock and before A
/// commits, B runs a whole change and commits. A's commit then conflicts, and A retries on a
/// snapshot that holds B's edge. Returns how many attempts A made.
fn interleave(
    st: &mut Store,
    a: (&str, &str),
    b: (&str, &str),
) -> (Result<usize, Error>, Result<usize, Error>, u32) {
    let mut other = st._db.connect().unwrap();
    let mut attempts = 0;
    let mut b_result = None;
    let a_result = graph::change(&mut st.conn, |conn| {
        attempts += 1;
        if attempts == 1 {
            b_result = Some(graph::add_requires(&mut other, b.0, b.1));
        }
        // A's edge, through the raw guarded query (graph's own create_requires is private).
        queries::CREATE_REQUIRES.run_applied(conn, params([("from", s(a.0)), ("to", s(a.1))]))?;
        Ok(())
    })
    .map(|(_, n)| n);
    (a_result, b_result.unwrap(), attempts)
}

#[test]
fn concurrent_changes_to_different_concepts_are_serialised() {
    // (a) A adds x -> y while B adds y -> z: z's true count is 2 (x and y).
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("x", &[], &[]),
            concept("y", &[], &[]),
            concept("z", &[], &[]),
        ],
        NOW,
    )
    .unwrap();
    let (a, b, attempts) = interleave(&mut st, ("x", "y"), ("y", "z"));
    assert!(b.is_ok(), "{b:?}");
    assert!(a.is_ok(), "{a:?}");
    assert_eq!(attempts, 2, "A conflicted once and was retried");
    assert_eq!(
        dependents(&mut st.conn),
        want(&[("x", 0), ("y", 1), ("z", 2)])
    );
    audit(&mut st.conn);

    // (b) A adds u -> v while B adds v -> u: B commits first, so A's retry sees a cycle.
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("u", &[], &[]), concept("v", &[], &[])],
        NOW,
    )
    .unwrap();
    let (a, b, attempts) = interleave(&mut st, ("u", "v"), ("v", "u"));
    assert!(b.is_ok(), "{b:?}");
    assert!(
        matches!(
            a,
            Err(Error::NotApplied {
                query: "create_requires"
            })
        ),
        "the retry refuses the cycle: {a:?}"
    );
    assert_eq!(attempts, 2);
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[r:REQUIRES]->() RETURN count(r)"),
        1,
        "only B's edge is stored, no 2-cycle"
    );
    assert_eq!(dependents(&mut st.conn), want(&[("u", 1), ("v", 0)]));
    audit(&mut st.conn);
}

#[test]
fn joined_changes_surface_the_conflict_at_the_callers_commit() {
    // The reviewer's interleaving, with both sides in caller-owned transactions:
    // begin, begin, add, add, commit, commit.
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("x", &[], &[]),
            concept("y", &[], &[]),
            concept("z", &[], &[]),
        ],
        NOW,
    )
    .unwrap();
    let mut other = st._db.connect().unwrap();
    st.conn.begin().unwrap();
    other.begin().unwrap();
    graph::add_requires(&mut st.conn, "x", "y").unwrap();
    graph::add_requires(&mut other, "y", "z").unwrap();
    st.conn.commit().unwrap();
    let err = other.commit().unwrap_err();
    assert!(matches!(err, keystone::relate::Error::Conflict), "{err:?}");
    if other.in_transaction() {
        other.rollback().unwrap();
    }
    // The caller retries; the counts are then right.
    graph::add_requires(&mut other, "y", "z").unwrap();
    assert_eq!(
        dependents(&mut st.conn),
        want(&[("x", 0), ("y", 1), ("z", 2)])
    );
    audit(&mut st.conn);
}

#[test]
fn answers_do_not_conflict_with_graph_changes() {
    // An answer bumps Meta.seq, not the graph clock, so it never forces a graph change to retry.
    let mut st = store();
    seed(&mut st);
    grade::create_question(
        &mut st.conn,
        &grade::NewQuestion {
            id: "q1".into(),
            concept_id: "ratios".into(),
            prompt: "p".into(),
            choices: vec![],
            key: grade::Key::Numeric {
                value: 3.0,
                tolerance: 0.0,
            },
        },
        NOW,
    )
    .unwrap();
    let mut other = st._db.connect().unwrap();
    let mut attempts = 0;
    graph::change(&mut st.conn, |conn| {
        attempts += 1;
        if attempts == 1 {
            let a = grade::submit_answer(&mut other, "q1", "a1", "3", NOW).unwrap();
            assert_eq!(a.correct, Some(true));
        }
        queries::CREATE_REQUIRES
            .run_applied(conn, params([("from", s("percent")), ("to", s("speed"))]))?;
        Ok(())
    })
    .unwrap();
    assert_eq!(attempts, 1);
    audit(&mut st.conn);
}

/// Every `REQUIRES` write goes through src/graph.rs, which recomputes dependents: no other file
/// under src/ may name the two edge-writing queries (queries.rs defines them).
#[test]
fn only_graph_rs_writes_requires_edges() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src.clone()];
    let mut checked = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let rel = path
                .strip_prefix(&src)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            if rel == "graph.rs" || rel == "queries.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
            for name in ["create_requires", "delete_requires"] {
                assert!(
                    !text.contains(name),
                    "src/{rel} mentions {name}: write REQUIRES edges through src/graph.rs"
                );
            }
            // Inspect ordinary Rust string literals too, so inline Cypher cannot bypass
            // the named-query allowlist. Escaped characters remain inside the literal.
            let mut chars = text.chars();
            while let Some(ch) = chars.next() {
                if ch != '"' {
                    continue;
                }
                let mut literal = String::new();
                while let Some(ch) = chars.next() {
                    if ch == '\\' {
                        if let Some(next) = chars.next() {
                            literal.push(next);
                        }
                        continue;
                    }
                    if ch == '"' {
                        break;
                    }
                    literal.push(ch);
                }
                let literal = literal.to_lowercase();
                let words: Vec<_> = literal
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .collect();
                assert!(
                    !(words.contains(&"requires")
                        && ["create", "merge", "delete"]
                            .iter()
                            .any(|w| words.contains(w))),
                    "inline REQUIRES write in src/{rel}"
                );
            }
            checked += 1;
        }
    }
    assert!(checked >= 4, "scanned {checked} files");
    // Classify every query file, including unregistered additions: a new merge query
    // must not silently become an unsanctioned REQUIRES writer.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let allowed = ["create_requires", "delete_requires"];
    for entry in std::fs::read_dir(root.join("queries")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("cypher") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let q = queries::Query {
            name: "audit",
            text: Box::leak(text.into_boxed_str()),
        };
        let code = q.code().to_uppercase();
        let words: Vec<_> = code
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .collect();
        if q.is_write()
            && words.contains(&"REQUIRES")
            && ["CREATE", "MERGE", "DELETE"]
                .iter()
                .any(|w| words.contains(w))
        {
            assert!(
                allowed.contains(&name),
                "unreviewed REQUIRES writer: {name}"
            );
        }
    }
}

#[test]
fn count_reachable_counts_distinct_concepts_not_paths() {
    // a -> b, a -> c, b -> d, c -> d, d -> e: two paths from a to d and to e.
    let adj: BTreeMap<String, Vec<String>> = [
        ("a", vec!["b", "c"]),
        ("b", vec!["d"]),
        ("c", vec!["d"]),
        ("d", vec!["e"]),
        ("e", vec![]),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.into_iter().map(String::from).collect()))
    .collect();
    assert_eq!(
        count_reachable(&adj),
        want(&[("a", 4), ("b", 2), ("c", 2), ("d", 1), ("e", 0)])
    );
    // A cycle (never stored, but counted without looping): x -> y -> x, y -> z.
    let adj: BTreeMap<String, Vec<String>> =
        [("x", vec!["y"]), ("y", vec!["x", "z"]), ("z", vec![])]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.into_iter().map(String::from).collect()))
            .collect();
    assert_eq!(count_reachable(&adj), want(&[("x", 2), ("y", 2), ("z", 0)]));
    // More than 64 concepts, so the bitsets span several words: a 130-concept chain.
    let adj: BTreeMap<String, Vec<String>> = (0..130)
        .map(|i| {
            let next = if i < 129 {
                vec![format!("n{:03}", i + 1)]
            } else {
                vec![]
            };
            (format!("n{i:03}"), next)
        })
        .collect();
    let counts = count_reachable(&adj);
    assert_eq!(counts["n000"], 129);
    assert_eq!(counts["n064"], 65);
    assert_eq!(counts["n129"], 0);
}

// Benchmark ------------------------------------------------------------------------------------

/// The T1.1 form of `prerequisite_layer`, kept here to measure against: `WHERE c.id IN $frontier`
/// does not seek the `Concept.id` index, so every layer expands every `REQUIRES` edge.
const T1_1_PREREQUISITE_LAYER: queries::Query = queries::Query {
    name: "prerequisite_layer_t1_1",
    text: "MATCH (c:Concept)-[:REQUIRES]->(p:Concept)\n\
           WHERE c.id IN $frontier\n\
           RETURN DISTINCT p.id AS id, p.name AS name, p.status AS status, c.id AS via\n\
           ORDER BY id, via",
};

fn map(pairs: [(&str, Value); 2]) -> Value {
    Value::Map(std::sync::Arc::new(
        pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
    ))
}

/// Bulk-loads `n` concepts `c0..` and the edges `(from, to)` with raw UNWIND writes (the API's
/// per-edge cycle check is not what is measured here), then stores the dependents once.
fn bulk(conn: &mut Connection, n: usize, edges: &[(usize, usize)]) {
    let list = |v: Vec<Value>| Value::List(std::sync::Arc::new(v));
    let rows = (0..n)
        .map(|i| map([("id", s(&format!("c{i}"))), ("now", s(NOW))]))
        .collect();
    conn.query_with_params(
        "UNWIND $rows AS r CREATE (:Concept {id: r.id, name: r.id, description: 'd', \
         status: 'not_started', dependents: 0})",
        params([("rows", list(rows))]),
    )
    .unwrap();
    for chunk in edges.chunks(5000) {
        let rows = chunk
            .iter()
            .map(|(a, b)| map([("a", s(&format!("c{a}"))), ("b", s(&format!("c{b}")))]))
            .collect();
        conn.query_with_params(
            "UNWIND $rows AS r MATCH (a:Concept {id: r.a}), (b:Concept {id: r.b}) \
             CREATE (a)-[:REQUIRES]->(b)",
            params([("rows", list(rows))]),
        )
        .unwrap();
    }
    graph::change(conn, |_| Ok(())).unwrap();
}

fn avg(k: u32, mut f: impl FnMut()) -> Duration {
    let t = Instant::now();
    for _ in 0..k {
        f();
    }
    t.elapsed() / k
}

/// Measures the layer query (the T1.1 form against the index seek) and the dependents recompute.
/// Run with `cargo test --release --test it concept_graph:: -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_layer_query_and_dependents_recompute() {
    let mut seed = 42u64;
    let mut rand = move |m: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % m
    };
    for (shape, n) in [
        ("random", 36),
        ("random", 200),
        ("random", 2000),
        ("random", 10000),
        ("chain", 10000),
    ] {
        // random: each concept requires two concepts among the next 50 (c0 sits on top).
        let mut edges: Vec<(usize, usize)> = if shape == "chain" {
            (0..n - 1).map(|i| (i, i + 1)).collect()
        } else {
            (0..n - 1)
                .flat_map(|i| [i; 2])
                .map(|i| (i, i + 1 + rand((n - i - 1).min(50))))
                .collect()
        };
        edges.sort();
        edges.dedup();
        let mut st = store();
        bulk(&mut st.conn, n, &edges);
        let c = &mut st.conn;

        let frontier = |k: usize| -> Vec<String> {
            (0..k).map(|i| format!("c{}", i * (n / k).max(1))).collect()
        };
        let mut layer = |q: &queries::Query, k: usize| {
            let ids = frontier(k);
            avg(20, || {
                let f = queries::str_list(ids.iter().map(String::as_str));
                q.run(c, params([("frontier", f)])).unwrap();
            })
        };
        let old1 = layer(&T1_1_PREREQUISITE_LAYER, 1);
        let new1 = layer(&queries::PREREQUISITE_LAYER, 1);
        let old100 = layer(&T1_1_PREREQUISITE_LAYER, 100.min(n));
        let new100 = layer(&queries::PREREQUISITE_LAYER, 100.min(n));
        let mut walks = String::new();
        if shape == "chain" {
            // A 100-deep walk: 100 layers.
            let root = format!("c{}", n - 101);
            let old = avg(1, || {
                graph_walk::walk(c, &T1_1_PREREQUISITE_LAYER, &root).unwrap();
            });
            let new = avg(5, || {
                let pre = graph_walk::concept_prerequisites(c, &root).unwrap();
                assert_eq!(pre.len(), 100);
            });
            walks = format!("; 100-deep walk {old:.1?} -> {new:.1?}");
        }

        // One change near the top, one in the middle, one at the bottom, each added and removed.
        let mut per_change = Vec::new();
        for (from, to) in [(0, n / 2), (n / 2, n - 1), (n - 2, n - 1)] {
            let (from, to) = (format!("c{from}"), format!("c{to}"));
            per_change.push(
                avg(3, || {
                    graph::add_requires(c, &from, &to).unwrap();
                    graph::remove_requires(c, &from, &to).unwrap();
                }) / 2,
            );
        }
        let every = avg(1, || {
            c.query("MATCH (x:Concept) SET x.dependents = 0").unwrap();
            graph::change(c, |_| Ok(())).unwrap();
        });
        eprintln!(
            "{shape} {n} ({} edges): layer, 1 id {old1:.1?} -> {new1:.1?}, 100 ids {old100:.1?} \
             -> {new100:.1?}{walks}; change + recompute {per_change:.1?}; recompute writing \
             every count {every:.1?}",
            edges.len()
        );
    }
}

#[test]
fn merge_rewires_edges_and_related_links_atomically() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("a", &[], &[]),
            concept("b", &["a"], &[]),
            concept("c", &["b"], &[]),
        ],
        NOW,
    )
    .unwrap();
    assert!(graph::link_concepts(&mut st.conn, "a", "c").unwrap());
    assert!(!graph::link_concepts(&mut st.conn, "c", "a").unwrap());
    graph::merge_concepts(&mut st.conn, "a", "b").unwrap();
    assert_eq!(count(&mut st.conn, "MATCH (:Concept) RETURN count(*)"), 2);
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (:Concept)-[:RELATED_TO]->(:Concept) RETURN count(*)"
        ),
        1
    );
    assert_eq!(dependents(&mut st.conn), want(&[("b", 1), ("c", 0)]));
    audit(&mut st.conn);
}

#[test]
fn merge_refuses_indirect_cycle_and_rolls_back() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("a", &[], &[]),
            concept("b", &["a"], &[]),
            concept("c", &["b"], &[]),
        ],
        NOW,
    )
    .unwrap();
    assert!(graph::merge_concepts(&mut st.conn, "a", "c").is_err());
    assert_eq!(count(&mut st.conn, "MATCH (:Concept) RETURN count(*)"), 3);
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[:REQUIRES]->() RETURN count(*)"),
        2
    );
    audit(&mut st.conn);
}

#[test]
fn merge_refuses_unknown_incident_edges() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("a", &[], &[]), concept("b", &[], &[])],
        NOW,
    )
    .unwrap();
    st.conn
        .query("MATCH (a:Concept {id:'a'}), (b:Concept {id:'b'}) CREATE (a)-[:FUTURE_KIND]->(b)")
        .unwrap();
    assert!(graph::merge_concepts(&mut st.conn, "a", "b").is_err());
    assert_eq!(count(&mut st.conn, "MATCH (:Concept) RETURN count(*)"), 2);
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[:FUTURE_KIND]->() RETURN count(*)"),
        1
    );
}

#[test]
fn failed_merge_rolls_back_joined_transaction_including_prior_writes() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("a", &[], &[]),
            concept("b", &["a"], &[]),
            concept("c", &["b"], &[]),
        ],
        NOW,
    )
    .unwrap();
    st.conn.begin().unwrap();
    queries::CREATE_CONCEPT
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("prior")),
                ("name", s("prior")),
                ("description", s("")),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    assert!(matches!(
        graph::merge_concepts(&mut st.conn, "a", "c"),
        Err(Error::RolledBack { .. })
    ));
    assert!(!st.conn.in_transaction());
    assert_eq!(count(&mut st.conn, "MATCH (:Concept) RETURN count(*)"), 3);
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[:REQUIRES]->() RETURN count(*)"),
        2
    );
    audit(&mut st.conn);
}

// Retiring, restoring and unlinking ---------------------------------------------------------

fn graph_clock(conn: &mut Connection) -> i64 {
    let r = queries::GRAPH_CLOCK_INIT
        .run(conn, Default::default())
        .unwrap();
    match &r.rows[0][0] {
        Value::Int(n) => *n,
        v => panic!("{v:?}"),
    }
}

fn retired_at(conn: &mut Connection, id: &str) -> Option<String> {
    let r = queries::READ_CONCEPT
        .run(conn, params([("id", s(id))]))
        .unwrap();
    assert_eq!(r.rows.len(), 1, "{id}");
    let i = r
        .header
        .columns
        .iter()
        .position(|c| c == "retired_at")
        .unwrap();
    match &r.rows[0][i] {
        Value::Null => None,
        v => Some(v.to_display_string()),
    }
}

#[test]
fn retiring_unblocks_dependents_and_restore_reblocks() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("a", &[], &[]),
            concept("b", &["a"], &[]),
            concept("c", &["b"], &[]),
        ],
        NOW,
    )
    .unwrap();
    grade::create_question(
        &mut st.conn,
        &grade::NewQuestion {
            id: "q-b".into(),
            concept_id: "b".into(),
            prompt: "1+1?".into(),
            choices: vec![],
            key: grade::Key::Numeric {
                value: 2.0,
                tolerance: 0.0,
            },
        },
        NOW,
    )
    .unwrap();
    grade::submit_answer(&mut st.conn, "q-b", "ans-b", "3", NOW).unwrap();

    let clock = graph_clock(&mut st.conn);
    let impact = graph::retire_impact(&mut st.conn, "b").unwrap();
    assert_eq!(impact.dependents, ["c"]);
    assert_eq!(impact.questions, 1);
    assert_eq!(impact.answers, 1);
    assert!(
        impact
            .warning
            .as_deref()
            .unwrap()
            .contains("holds up 1 concept")
    );
    assert!(!impact.already_retired);
    assert_eq!(impact.retired_at, None);
    assert_eq!(graph_clock(&mut st.conn), clock);
    graph::retire_impact(&mut st.conn, "b").unwrap();
    assert_eq!(
        graph_clock(&mut st.conn),
        clock,
        "dry runs never bump the clock"
    );

    let done = graph::retire_concept(&mut st.conn, "b", NOW).unwrap();
    assert_eq!(done.dependents, impact.dependents, "dry run == real change");
    assert_eq!(done.questions, impact.questions);
    assert_eq!(done.answers, impact.answers);
    assert_eq!(done.retired_at.as_deref(), Some(NOW));
    assert!(
        graph_clock(&mut st.conn) > clock,
        "a real retire bumps the clock"
    );
    assert_eq!(retired_at(&mut st.conn, "b").as_deref(), Some(NOW));

    let deps = dependents(&mut st.conn);
    assert_eq!(deps["a"], 0);
    assert_eq!(deps["c"], 0);
    assert!(
        graph_walk::concept_prerequisites(&mut st.conn, "c")
            .unwrap()
            .is_empty()
    );
    assert!(
        graph_walk::concept_dependents(&mut st.conn, "a")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[:REQUIRES]->() RETURN count(*)"),
        2
    );
    assert_eq!(retired_at(&mut st.conn, "a"), None);

    let again = graph::retire_concept(&mut st.conn, "b", "2026-12-02T09:00:00Z").unwrap();
    assert!(again.already_retired);
    assert_eq!(again.retired_at.as_deref(), Some(NOW));
    assert!(again.dependents.is_empty());

    let restored = graph::restore_concept(&mut st.conn, "b").unwrap();
    assert!(restored.restored);
    assert_eq!(restored.dependents, ["c"]);
    assert_eq!(dependents(&mut st.conn)["a"], 2);
    audit(&mut st.conn);
    let restored_again = graph::restore_concept(&mut st.conn, "b").unwrap();
    assert!(!restored_again.restored);

    assert!(matches!(
        graph::retire_impact(&mut st.conn, "nope"),
        Err(Error::UnknownConcept(_))
    ));
    assert!(matches!(
        graph::retire_concept(&mut st.conn, "nope", NOW),
        Err(Error::UnknownConcept(_))
    ));
    assert!(matches!(
        graph::restore_concept(&mut st.conn, "nope"),
        Err(Error::UnknownConcept(_))
    ));
}

#[test]
fn re_adding_a_retired_id_restores_it_and_retired_endpoints_are_refused() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("a", &[], &[]), concept("b", &["a"], &[])],
        NOW,
    )
    .unwrap();
    graph::retire_concept(&mut st.conn, "a", NOW).unwrap();

    assert!(matches!(
        graph::add_requires(&mut st.conn, "b", "a"),
        Err(Error::ConceptRetired(_))
    ));
    assert!(matches!(
        graph::add_concepts(&mut st.conn, &[], &[concept("d", &["a"], &[])], NOW),
        Err(Error::ConceptRetired(_))
    ));
    assert!(matches!(
        graph::link_concepts(&mut st.conn, "a", "b"),
        Err(Error::ConceptRetired(_))
    ));
    assert!(matches!(
        graph::merge_concepts(&mut st.conn, "a", "b"),
        Err(Error::ConceptRetired(_))
    ));
    assert!(matches!(
        graph::merge_concepts(&mut st.conn, "b", "a"),
        Err(Error::ConceptRetired(_))
    ));

    let added = graph::add_concepts(
        &mut st.conn,
        &[],
        &[NewConcept {
            id: "a".into(),
            name: "RENAMED".into(),
            description: "changed".into(),
            prerequisites: vec![],
            materials: vec![],
        }],
        NOW,
    )
    .unwrap();
    assert_eq!(added.restored_concepts, ["a"]);
    assert!(added.new_concepts.is_empty() && added.existing_concepts.is_empty());
    assert_eq!(retired_at(&mut st.conn, "a"), None);
    let r = queries::READ_CONCEPT
        .run(&mut st.conn, params([("id", s("a"))]))
        .unwrap();
    let name_i = r.header.columns.iter().position(|c| c == "name").unwrap();
    assert_eq!(
        r.rows[0][name_i],
        Value::String("A".into()),
        "stored name kept"
    );
    assert_eq!(dependents(&mut st.conn)["a"], 1, "b counts again");
    audit(&mut st.conn);
}

#[test]
fn unlink_removes_only_the_prerequisite_edge() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("a", &[], &[]),
            concept("b", &["a"], &[]),
            concept("c", &["b"], &[]),
        ],
        NOW,
    )
    .unwrap();
    assert!(graph::link_concepts(&mut st.conn, "a", "b").unwrap());

    assert!(graph::unlink_concepts(&mut st.conn, "c", "b").unwrap());
    assert!(
        !graph::unlink_concepts(&mut st.conn, "c", "b").unwrap(),
        "a repeat is a no-op"
    );
    assert_eq!(dependents(&mut st.conn)["b"], 0);
    assert_eq!(dependents(&mut st.conn)["a"], 1);
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[:RELATED_TO]->() RETURN count(*)"),
        1
    );
    assert!(matches!(
        graph::unlink_concepts(&mut st.conn, "c", "nope"),
        Err(Error::UnknownConcept(_))
    ));
    assert!(matches!(
        graph::unlink_concepts(&mut st.conn, "b", "b"),
        Err(Error::SelfRequires(_))
    ));

    graph::retire_concept(&mut st.conn, "a", NOW).unwrap();
    assert!(graph::unlink_concepts(&mut st.conn, "b", "a").unwrap());
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[:REQUIRES]->() RETURN count(*)"),
        0
    );
}

#[test]
fn concurrent_retires_conflict_on_the_graph_clock_and_retry() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("x", &[], &[]),
            concept("y", &["x"], &[]),
            concept("z", &["y"], &[]),
        ],
        NOW,
    )
    .unwrap();
    let mut other = st._db.connect().unwrap();
    let mut attempts = 0;
    let mut b_result = None;
    let a_result = graph::change(&mut st.conn, |conn| {
        attempts += 1;
        if attempts == 1 {
            b_result = Some(graph::retire_concept(&mut other, "y", NOW));
        }
        queries::RETIRE_CONCEPT.run_applied(conn, params([("id", s("x")), ("now", s(NOW))]))?;
        Ok(())
    })
    .map(|(_, n)| n);
    assert_eq!(attempts, 2, "A conflicted on the graph clock and retried");
    assert!(a_result.is_ok(), "{a_result:?}");
    assert!(b_result.unwrap().is_ok());
    assert!(retired_at(&mut st.conn, "x").is_some());
    assert!(retired_at(&mut st.conn, "y").is_some());
    assert_eq!(dependents(&mut st.conn)["z"], 0);
    audit(&mut st.conn);
}

#[test]
fn merge_drops_related_links_to_retired_concepts() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("src", &[], &[]),
            concept("tgt", &[], &[]),
            concept("aret", &[], &[]),
            concept("trot", &[], &[]),
            concept("live1", &[], &[]),
            concept("wu", &[], &[]),
        ],
        NOW,
    )
    .unwrap();
    // Stored RELATED_TO points at the smaller id: src->trot and src->wu leave src;
    // aret->src and live1->src arrive at it. Retire one third party in each direction.
    assert!(graph::link_concepts(&mut st.conn, "src", "trot").unwrap());
    assert!(graph::link_concepts(&mut st.conn, "src", "wu").unwrap());
    assert!(graph::link_concepts(&mut st.conn, "aret", "src").unwrap());
    assert!(graph::link_concepts(&mut st.conn, "live1", "src").unwrap());
    graph::retire_concept(&mut st.conn, "aret", NOW).unwrap();
    graph::retire_concept(&mut st.conn, "trot", NOW).unwrap();

    graph::merge_concepts(&mut st.conn, "src", "tgt").unwrap();

    let mut pair = |a: &str, b: &str| {
        count(
            &mut st.conn,
            &format!(
                "MATCH (x:Concept {{id: '{a}'}})-[:RELATED_TO]-(y:Concept {{id: '{b}'}}) \
                 RETURN count(*)"
            ),
        )
    };
    assert_eq!(
        pair("tgt", "trot"),
        0,
        "no new RELATED_TO to a retired concept (out)"
    );
    assert_eq!(
        pair("tgt", "aret"),
        0,
        "no new RELATED_TO to a retired concept (in)"
    );
    assert_eq!(
        pair("tgt", "wu"),
        1,
        "the live related link still moves (out)"
    );
    assert_eq!(
        pair("tgt", "live1"),
        1,
        "the live related link still moves (in)"
    );
    assert_eq!(
        count(&mut st.conn, "MATCH ()-[:RELATED_TO]->() RETURN count(*)"),
        2,
        "the source's related edges to retired concepts were deleted, not moved"
    );
    audit(&mut st.conn);
}
