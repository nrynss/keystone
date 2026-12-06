//! T1.2 acceptance: concept-graph writes (src/graph.rs) and the stored `dependents` count.
//! Dependents match hand counts after adds and removals, stay fast on a dense diamond DAG,
//! refusals are typed errors, and a change commits with its recompute or not at all.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use keystone::graph::{self, NewConcept, NewMaterial, count_reachable};
use keystone::queries::{self, params, s};
use keystone::relate::{Connection, Database, Value};
use keystone::schema::{self, StoreConfig};
use keystone::{Error, graph_walk};

const NOW: &str = "2026-12-01T09:00:00Z";

struct Store {
    dir: tempfile::TempDir,
    _db: Database,
    conn: Connection,
}

fn store() -> Store {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = schema::open(dir.path().join("t.rl"), &StoreConfig::default()).unwrap();
    let conn = db.connect().unwrap();
    Store { dir, _db: db, conn }
}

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

fn count(conn: &mut Connection, q: &str) -> i64 {
    match conn.query(q).unwrap().rows[0][0] {
        Value::Int(n) => n,
        ref v => panic!("{v:?}"),
    }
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
    assert_eq!(added.concepts, ["fractions", "division", "ratios"]);
    assert_eq!(added.edges, 2);
    assert_eq!(added.dependents_changed, 2);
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
    assert_eq!(added.edges, 4);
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
    let mut raised: BTreeMap<_, _> = hand.iter().map(|(k, v)| (k.clone(), v + 1)).collect();
    raised.insert("unit_rates".into(), 0);
    assert_eq!(dependents(&mut st.conn), raised);

    // The counts are stored: a reopened store reads the same values.
    let path = st.dir.path().join("t.rl");
    drop(st.conn);
    drop(st._db);
    let (db, _) = schema::open(&path, &StoreConfig::default()).unwrap();
    assert_eq!(dependents(&mut db.connect().unwrap()), raised);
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
    // Removing an edge that is not there is harmless and writes nothing.
    assert!(!graph::remove_requires(&mut st.conn, "rates", "ratios").unwrap());
    assert!(!graph::remove_requires(&mut st.conn, "nope", "ratios").unwrap());

    // The second path to division keeps it at 4; removing it too drops rates and speed.
    assert!(graph::remove_requires(&mut st.conn, "rates", "division").unwrap());
    assert_eq!(dependents(&mut st.conn)["division"], 2);

    assert!(graph::add_requires(&mut st.conn, "rates", "ratios").unwrap() > 0);
    assert!(graph::add_requires(&mut st.conn, "rates", "division").unwrap() == 0);
    assert_eq!(dependents(&mut st.conn), before);

    // The dependents walk lists what rests on a concept, nearest first.
    let rest: Vec<_> = graph_walk::concept_dependents(&mut st.conn, "fractions")
        .unwrap()
        .into_iter()
        .map(|d| (d.id, d.depth))
        .collect();
    assert_eq!(
        rest,
        [("ratios", 1), ("percent", 2), ("rates", 2), ("speed", 3)]
            .map(|(id, d)| (id.to_string(), d))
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
    assert!(
        took < Duration::from_secs(2),
        "adding the diamond took {took:?}"
    );
    assert_eq!(added.edges, 8 * 16);
    // A concept in layer l is required, transitively, by every concept in the l layers above.
    let want: BTreeMap<String, i64> = (0..9)
        .flat_map(|l| (0..4).map(move |i| (format!("L{l}_{i}"), 4 * l as i64)))
        .collect();
    assert_eq!(dependents(&mut st.conn), want);

    // One edge change on the dense graph: a new top concept, then removing a bottom edge.
    let t = Instant::now();
    graph::add_concepts(&mut st.conn, &[], &[concept("top", &["L0_0"], &[])], NOW).unwrap();
    assert_eq!(dependents(&mut st.conn)["L8_3"], 33);
    assert!(graph::remove_requires(&mut st.conn, "L7_0", "L8_0").unwrap());
    let took = t.elapsed();
    assert!(took < Duration::from_secs(2), "two changes took {took:?}");
    // L8_0 is still required by L7_1..L7_3, so everything above them still reaches it; only
    // L7_0, whose prerequisites are all in layer 8, no longer does.
    assert_eq!(dependents(&mut st.conn)["L8_0"], 32);
    assert_eq!(dependents(&mut st.conn)["L8_1"], 33);
    assert_eq!(dependents(&mut st.conn)["L7_0"], 29);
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

    // 4. Inside a caller's transaction the change joins it, and the caller's rollback undoes it.
    let before = dependents(&mut st.conn);
    st.conn.begin().unwrap();
    graph::add_concepts(&mut st.conn, &[], &[concept("top", &["percent"], &[])], NOW).unwrap();
    assert!(st.conn.in_transaction());
    assert_eq!(dependents(&mut st.conn)["percent"], 1);
    st.conn.rollback().unwrap();
    assert_eq!(dependents(&mut st.conn), before);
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
           RETURN DISTINCT p.id AS id, p.name AS name, p.status AS status\n\
           ORDER BY id",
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
/// Run with `cargo test --release --test concept_graph -- --ignored --nocapture`.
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
