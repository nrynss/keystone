//! T5.3: hybrid recall. One statement (`queries/recall.cypher`) searches by vector and by keyword,
//! walks `REQUIRES` to the prerequisites and ranks half on structure, half on relevance.
//!
//! The fixture: "confused about rates" should bring up Rates (the direct hit) and the weak
//! prerequisites under it, the slipped one first.
//!
//! ```text
//! speed -> rates -> ratios -> fractions   (mastered)
//!                        \-> division    (slipped, recently)
//! rates: seen, ratios: seen, speed: not_started; photosynthesis stands alone
//! ```

use keystone::embed::{self, Embedder, HashEmbedder};
use keystone::graph::{self, NewConcept};
use keystone::queries::{self, Params, params, s, str_list};
use keystone::recall::{self, Recall, Recalled, VectorHalf, Why};
use keystone::relate::{Connection, Database, Value};
use keystone::schema::{self, EmbeddingContract, StoreConfig};
use keystone::{Error, grade};

const NOW: &str = "2026-12-06T09:00:00Z";
const DIM: i64 = 384;

fn hash() -> HashEmbedder {
    HashEmbedder::new(DIM)
}

fn concept(id: &str, name: &str, description: &str, prerequisites: &[&str]) -> NewConcept {
    NewConcept {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        prerequisites: prerequisites.iter().map(|p| p.to_string()).collect(),
        materials: vec![],
    }
}

fn guide() -> Vec<NewConcept> {
    vec![
        concept("fractions", "Fractions", "Parts of a whole", &[]),
        concept("division", "Division", "Splitting into equal groups", &[]),
        concept(
            "ratios",
            "Ratios",
            "Comparing two quantities",
            &["fractions", "division"],
        ),
        concept(
            "rates",
            "Rates",
            "A ratio with units, such as kilometres per hour",
            &["ratios"],
        ),
        concept("speed", "Speed", "Distance travelled per hour", &["rates"]),
        concept(
            "photosynthesis",
            "Photosynthesis",
            "How plants make sugar from light",
            &[],
        ),
    ]
}

/// Moves `concept` to `to` at `at`, writing the MasteryChange as the ladder would.
fn set_status(conn: &mut Connection, change: &str, concept: &str, to: &str, at: &str) {
    let p: Params = params([
        ("id", s(change)),
        ("concept_id", s(concept)),
        ("to", s(to)),
        ("at", s(at)),
        ("reason", s("test")),
        ("evidence", str_list([])),
        ("score", Value::Int(0)),
        ("distinct_questions", Value::Int(0)),
        ("distinct_days", Value::Int(0)),
        ("spread_met", Value::Bool(false)),
        ("cooldown_until", Value::Null),
    ]);
    queries::RECORD_MASTERY_CHANGE.run(conn, p).unwrap();
}

/// The fixture store, embedded with the hash embedder, statuses set.
fn store() -> (tempfile::TempDir, Database, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let e = hash();
    let config = StoreConfig {
        embedding: e.contract().clone(),
        ..Default::default()
    };
    let (db, _) = schema::open(dir.path().join("guide.rl"), &config).unwrap();
    let mut conn = db.connect().unwrap();
    let out = embed::add_concepts(&mut conn, &e, &[], &guide(), NOW).unwrap();
    assert_eq!(out.embedded.unwrap().embedded.len(), 6);
    set_status(
        &mut conn,
        "m1",
        "fractions",
        "mastered",
        "2026-10-01T09:00:00Z",
    );
    // Division slipped twice: once long ago (not recent), once yesterday (recent).
    set_status(
        &mut conn,
        "m2",
        "division",
        "slipped",
        "2026-09-01T09:00:00Z",
    );
    set_status(
        &mut conn,
        "m3",
        "division",
        "mastered",
        "2026-10-01T09:00:00Z",
    );
    set_status(
        &mut conn,
        "m4",
        "division",
        "slipped",
        "2026-12-05T09:00:00Z",
    );
    set_status(&mut conn, "m5", "ratios", "seen", "2026-12-01T09:00:00Z");
    set_status(&mut conn, "m6", "rates", "seen", "2026-12-01T09:00:00Z");
    (dir, db, conn)
}

fn run(
    conn: &mut Connection,
    e: Option<&dyn Embedder>,
    text: &str,
    limit: usize,
    depth: u32,
) -> Recall {
    recall::recall(conn, e, text, limit, depth, NOW).unwrap()
}

fn ids(r: &Recall) -> Vec<&str> {
    r.results.iter().map(|x| x.id.as_str()).collect()
}

fn get<'a>(r: &'a Recall, id: &str) -> &'a Recalled {
    r.results.iter().find(|x| x.id == id).unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// Every score follows the documented formula from its parts, and the parts from the concept.
fn check_formula(r: &Recall, max_dependents: i64) {
    for x in &r.results {
        assert!(close(x.need, recall::status_need(&x.status)), "{x:?}");
        let slips = (x.recent_slips.min(3) as f64) / 3.0;
        assert!(close(x.slip_signal, slips), "{x:?}");
        assert!(
            close(x.load, x.dependents as f64 / max_dependents as f64),
            "{x:?}"
        );
        let structure = 0.5 * x.need + 0.25 * x.slip_signal + 0.25 * x.load;
        assert!(close(x.structure, structure), "{x:?}");
        assert!(
            close(x.score, 0.5 * x.structure + 0.5 * x.relevance),
            "{x:?}"
        );
        assert!((0.0..=1.0).contains(&x.structure) && (0.0..=1.0).contains(&x.relevance));
    }
    // Best first: score, then depth, then id.
    for w in r.results.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        assert!(
            a.score > b.score
                || (a.score == b.score
                    && (a.depth < b.depth || (a.depth == b.depth && a.id < b.id))),
            "{a:?} before {b:?}"
        );
    }
}

// Done when -----------------------------------------------------------------------------------------

#[test]
fn confused_about_rates_returns_rates_then_its_weak_prerequisites_in_order() {
    let (_dir, _db, mut conn) = store();
    let e = hash();
    let r = run(&mut conn, Some(&e), "confused about rates", 10, 2);
    assert_eq!(r.vector, VectorHalf::Used);
    // Rates is the hit; then the slipped Division (weakest, load-bearing, a recent slip), then
    // Ratios (seen), then the mastered Fractions last. Speed requires rates (a dependent, not a
    // prerequisite) and Photosynthesis is unrelated: neither appears.
    assert_eq!(ids(&r), ["rates", "division", "ratios", "fractions"]);
    let rates = get(&r, "rates");
    assert_eq!(rates.why, Why::Hit);
    assert_eq!((rates.depth, rates.relevance), (0, 1.0));
    assert!(rates.similarity.unwrap() > recall::MIN_SIMILARITY);
    assert!(rates.keyword_score.unwrap() > 0.0);
    let division = get(&r, "division");
    assert_eq!(division.depth, 2);
    assert_eq!(
        division.why,
        Why::Prerequisite {
            of: "rates".into(),
            of_name: "Rates".into(),
            via: "ratios".into(),
            via_name: "Ratios".into(),
        }
    );
    assert_eq!(division.status, "slipped");
    assert_eq!(division.recent_slips, 1, "the September slip is not recent");
    let ratios = get(&r, "ratios");
    assert_eq!(ratios.depth, 1);
    assert_eq!(
        ratios.why,
        Why::Prerequisite {
            of: "rates".into(),
            of_name: "Rates".into(),
            via: "rates".into(),
            via_name: "Rates".into(),
        }
    );
    // The exact numbers (dependents: fractions 3, division 3, ratios 2, rates 1; max 3).
    assert!(close(rates.structure, 0.5 * 0.6 + 0.25 * 0.0 + 0.25 / 3.0));
    assert!(close(
        division.structure,
        0.5 * 1.0 + 0.25 / 3.0 + 0.25 * 1.0
    ));
    assert!(close(ratios.structure, 0.5 * 0.6 + 0.25 * 2.0 / 3.0));
    assert!(close(get(&r, "fractions").structure, 0.25));
    assert!(close(rates.score, 0.5 * rates.structure + 0.5));
    check_formula(&r, 3);
}

#[test]
fn a_walk_only_concept_ranks_on_structure_alone() {
    let (_dir, _db, mut conn) = store();
    let e = hash();
    let r = run(&mut conn, Some(&e), "confused about rates", 10, 2);
    for id in ["division", "ratios", "fractions"] {
        let x = get(&r, id);
        assert_eq!(x.relevance, 0.0, "{x:?}");
        assert_eq!((x.similarity, x.keyword_score), (None, None), "{x:?}");
        assert!(close(x.score, 0.5 * x.structure), "{x:?}");
    }
    // Structure alone decides their order: once Division is mastered again (no longer weak), it
    // drops below Ratios. Relevance did not change.
    set_status(
        &mut conn,
        "m7",
        "division",
        "mastered",
        "2026-12-06T08:00:00Z",
    );
    let r = run(&mut conn, Some(&e), "confused about rates", 10, 2);
    assert_eq!(ids(&r), ["rates", "ratios", "division", "fractions"]);
    check_formula(&r, 3);
}

#[test]
fn depth_and_limit_bound_the_results() {
    let (_dir, _db, mut conn) = store();
    let e = hash();
    let q = "confused about rates";
    assert_eq!(ids(&run(&mut conn, Some(&e), q, 10, 0)), ["rates"]);
    assert_eq!(
        ids(&run(&mut conn, Some(&e), q, 10, 1)),
        ["rates", "ratios"]
    );
    assert_eq!(
        ids(&run(&mut conn, Some(&e), q, 10, 2)),
        ["rates", "division", "ratios", "fractions"]
    );
    assert_eq!(
        ids(&run(&mut conn, Some(&e), q, 2, 2)),
        ["rates", "division"]
    );
    assert!(run(&mut conn, Some(&e), q, 0, 2).results.is_empty());
    assert!(run(&mut conn, Some(&e), "   ", 10, 2).results.is_empty());

    // A chain deeper than MAX_DEPTH: the walk stops at MAX_DEPTH hops, however deep it is asked.
    let mut chain: Vec<NewConcept> = (0..8)
        .map(|i| {
            let pre = format!("link{}", i + 1);
            let pres: Vec<&str> = if i < 7 { vec![pre.as_str()] } else { vec![] };
            concept(&format!("link{i}"), &format!("Link {i}"), "", &pres)
        })
        .collect();
    chain.push(concept("start", "Starting point", "", &["link0"]));
    graph::add_concepts(&mut conn, &[], &chain, NOW).unwrap();
    let r = run(&mut conn, None, "starting point", 50, 99);
    let depths: Vec<(&str, u32)> = r.results.iter().map(|x| (x.id.as_str(), x.depth)).collect();
    let mut by_depth = depths.clone();
    by_depth.sort_by_key(|(id, d)| (*d, *id));
    assert_eq!(
        by_depth,
        [
            ("start", 0),
            ("link0", 1),
            ("link1", 2),
            ("link2", 3),
            ("link3", 4)
        ],
        "{depths:?}"
    );
    assert_eq!(recall::MAX_DEPTH, 4);
}

#[test]
fn recall_never_returns_an_answer_key() {
    let (_dir, _db, mut conn) = store();
    let secrets = ["1234.5678", "0.0042", "KEYVAL-short", "KEYVAL-rubric"];
    for (id, key) in [
        (
            "q-num",
            grade::Key::Numeric {
                value: 1234.5678,
                tolerance: 0.0042,
            },
        ),
        (
            "q-short",
            grade::Key::ShortExact {
                accepted: vec!["KEYVAL-short".into()],
                case_sensitive: false,
            },
        ),
        (
            "q-ft",
            grade::Key::FreeText {
                rubric: "KEYVAL-rubric".into(),
            },
        ),
    ] {
        grade::create_question(
            &mut conn,
            &grade::NewQuestion {
                id: id.into(),
                concept_id: "rates".into(),
                prompt: "rates question".into(),
                choices: vec![],
                key,
            },
            NOW,
        )
        .unwrap();
    }
    grade::submit_answer(&mut conn, "q-num", "a1", "7", NOW).unwrap();
    let e = hash();
    for text in ["rates", "rates question", "KEYVAL short rubric 1234.5678"] {
        let r = run(&mut conn, Some(&e), text, 50, 4);
        let dump = format!("{r:?}");
        for k in secrets {
            assert!(!dump.contains(k), "{k} in {dump}");
        }
        // And the raw rows of the statement itself.
        let raw = queries::RECALL
            .run(
                &mut conn,
                params([
                    ("embedding", Value::Null),
                    ("dim", Value::Int(DIM)),
                    ("min_similarity", Value::Float(0.5)),
                    ("terms", s(&embed::keyword_query(text))),
                    ("candidates", Value::Int(100)),
                    ("limit", Value::Int(50)),
                    ("depth", Value::Int(4)),
                    ("rrf_k", Value::Float(embed::RRF_K)),
                    ("now", s(NOW)),
                ]),
            )
            .unwrap();
        let dump = format!("{:?}", raw.rows);
        for k in secrets {
            assert!(!dump.contains(k), "{k} in {dump}");
        }
    }
    assert!(!queries::RECALL.code().contains("AnswerKey"));
    assert!(!queries::RECALL.code().contains("HAS_KEY"));
}

#[test]
fn no_embedder_and_the_hash_embedder_both_work() {
    let (_dir, _db, mut conn) = store();
    // `--embedder none`: keyword plus graph. The same hit, the same walk.
    let none = run(&mut conn, None, "confused about rates", 10, 2);
    assert_eq!(none.vector, VectorHalf::NoEmbedder);
    assert_eq!(ids(&none), ["rates", "division", "ratios", "fractions"]);
    assert_eq!(get(&none, "rates").similarity, None);
    assert!(get(&none, "rates").keyword_score.is_some());
    check_formula(&none, 3);
    // `hash`: the vector half runs too.
    let e = hash();
    let hybrid = run(&mut conn, Some(&e), "confused about rates", 10, 2);
    assert_eq!(hybrid.vector, VectorHalf::Used);
    assert!(get(&hybrid, "rates").similarity.is_some());
    // Without the embedder the vector half finds nothing; with it, a text sharing words with a
    // concept's text is a vector hit too.
    let v = run(&mut conn, Some(&e), "kilometres per hour", 10, 0);
    assert!(
        v.results
            .iter()
            .any(|x| x.id == "rates" && x.similarity.is_some())
    );
    let k = run(&mut conn, None, "kilometres per hour", 10, 0);
    assert!(k.results.iter().all(|x| x.similarity.is_none()));
}

#[test]
fn a_concept_with_no_vector_is_found_by_keyword() {
    let (_dir, _db, mut conn) = store();
    // Added without an embedder (graph::add_concepts alone): no vector yet.
    graph::add_concepts(
        &mut conn,
        &[],
        &[concept(
            "velocity",
            "Velocity",
            "Speed with a direction",
            &["speed"],
        )],
        NOW,
    )
    .unwrap();
    assert_eq!(
        embed::stored_embedding(&mut conn, "velocity").unwrap(),
        None
    );
    let e = hash();
    let r = run(&mut conn, Some(&e), "velocity", 10, 1);
    assert_eq!(r.vector, VectorHalf::Used);
    let v = get(&r, "velocity");
    assert_eq!(v.why, Why::Hit);
    assert_eq!(v.similarity, None);
    assert!(v.keyword_score.unwrap() > 0.0);
    // And its prerequisite comes with it.
    assert_eq!(get(&r, "speed").depth, 1);

    // A stale vector (renamed with the raw query, no sync): the new words still find it.
    queries::UPDATE_CONCEPT
        .run(
            &mut conn,
            params([
                ("id", s("photosynthesis")),
                ("name", s("Photosynthesis")),
                ("description", s("Chlorophyll turns light into sugar")),
            ]),
        )
        .unwrap();
    let r = run(&mut conn, Some(&e), "chlorophyll", 10, 0);
    assert_eq!(ids(&r), ["photosynthesis"]);
}

#[test]
fn requires_cannot_form_a_cycle_and_a_forged_one_does_not_loop() {
    let (_dir, _db, mut conn) = store();
    // graph.rs refuses an edge that closes a cycle of any length (create_requires checks it).
    assert!(matches!(
        graph::add_requires(&mut conn, "fractions", "speed"),
        Err(Error::Cycle { .. })
    ));
    // A cycle forged in the raw file (bypassing graph.rs) still cannot loop the walk: every
    // concept is reached once, at its shortest depth.
    conn.query(
        "MATCH (a:Concept {id: 'fractions'}), (b:Concept {id: 'speed'}) \
         CREATE (a)-[:REQUIRES]->(b)",
    )
    .unwrap();
    let e = hash();
    let r = run(&mut conn, Some(&e), "confused about rates", 50, 4);
    let mut seen = ids(&r);
    seen.sort();
    let mut dedup = seen.clone();
    dedup.dedup();
    assert_eq!(seen, dedup, "a concept appears twice");
    // speed is now reached through the forged edge: rates -> ratios -> fractions -> speed.
    assert_eq!(get(&r, "speed").depth, 3);
    assert_eq!(get(&r, "rates").depth, 0);
}

#[test]
fn ties_break_by_depth_then_id_and_runs_are_identical() {
    let (_dir, _db, mut conn) = store();
    // Fractions and Division: both mastered, same dependents, both at depth 2: equal scores.
    set_status(
        &mut conn,
        "m7",
        "division",
        "mastered",
        "2026-12-06T08:00:00Z",
    );
    // Clear division's recent slip from the score by moving `now` 60 days on.
    let later = "2027-02-06T09:00:00Z";
    let e = hash();
    let r = recall::recall(&mut conn, Some(&e), "confused about rates", 10, 2, later).unwrap();
    let (d, f) = (get(&r, "division"), get(&r, "fractions"));
    assert_eq!(d.score, f.score);
    assert_eq!(d.depth, f.depth);
    let pos = |id: &str| r.results.iter().position(|x| x.id == id).unwrap();
    assert!(pos("division") < pos("fractions"), "ties break by id");
    check_formula(&r, 3);
    let again = recall::recall(&mut conn, Some(&e), "confused about rates", 10, 2, later).unwrap();
    assert_eq!(r, again);
}

#[test]
fn another_model_is_refused_and_a_failing_model_falls_back_to_keywords() {
    let (_dir, _db, mut conn) = store();
    let other = HashEmbedder::with_contract(EmbeddingContract::default());
    assert!(matches!(
        recall::recall(&mut conn, Some(&other), "rates", 10, 2, NOW),
        Err(Error::EmbeddingMismatch { .. })
    ));
    struct Broken(HashEmbedder);
    impl Embedder for Broken {
        fn contract(&self) -> &EmbeddingContract {
            self.0.contract()
        }
        fn embed_texts(&self, _: &[String]) -> keystone::Result<Vec<Vec<f32>>> {
            Err(Error::Embedding("broken".into()))
        }
    }
    let r = run(
        &mut conn,
        Some(&Broken(hash())),
        "confused about rates",
        10,
        2,
    );
    assert!(matches!(r.vector, VectorHalf::Failed(_)));
    assert_eq!(ids(&r), ["rates", "division", "ratios", "fractions"]);
    // A bad `now` is refused before the statement runs.
    assert!(matches!(
        recall::recall(&mut conn, None, "rates", 10, 2, "2026-12-06 09:00"),
        Err(Error::BadTimestamp { .. })
    ));
}

#[test]
fn recall_works_on_a_read_only_store() {
    let (dir, db, conn) = store();
    drop(conn);
    drop(db);
    let (db, _) = schema::open_read_only(dir.path().join("guide.rl")).unwrap();
    let mut conn = db.connect().unwrap();
    let e = hash();
    let r = run(&mut conn, Some(&e), "confused about rates", 10, 2);
    assert_eq!(ids(&r), ["rates", "division", "ratios", "fractions"]);
}
