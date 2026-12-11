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

use keystone::embed::{self, Calibration, Embedder, HashEmbedder};
use keystone::graph::{self, NewConcept};
use keystone::queries::{self, Params, params, s, str_list};
use keystone::recall::{self, Named, Recall, Recalled, VectorHalf, Why};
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
    store_with(&hash())
}

/// The fixture store embedded with `e`.
fn store_with(e: &dyn Embedder) -> (tempfile::TempDir, Database, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        embedding: e.contract().clone(),
        ..Default::default()
    };
    let (db, _) = schema::open(dir.path().join("guide.rl"), &config).unwrap();
    let mut conn = db.connect().unwrap();
    let out = embed::add_concepts(&mut conn, e, &[], &guide(), NOW).unwrap();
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
        // Relevance from the two absolute signals.
        let v = x.cosine.map_or(0.0, |c| r.calibration.relevance(c));
        assert!(close(x.vector_signal, v), "{x:?}");
        if let Some(cos) = x.cosine {
            assert!(cos > r.calibration.floor_cos, "{x:?}");
        }
        if x.keyword_score.is_none() {
            assert_eq!(x.keyword_signal, 0.0, "{x:?}");
        }
        assert!(
            close(
                x.relevance,
                1.0 - (1.0 - x.vector_signal) * (1.0 - x.keyword_signal)
            ),
            "{x:?}"
        );
        match &x.why {
            Why::Hit => {
                assert!(x.relevance >= recall::MIN_RELEVANCE, "{x:?}");
                assert!(close(x.anchor, x.relevance), "{x:?}");
            }
            Why::Prerequisite { of, .. } => {
                // A walk-only concept: its anchor is its best root's relevance.
                assert_eq!(x.relevance, 0.0, "{x:?}");
                assert!(!of.is_empty());
                let root = r.results.iter().find(|h| h.id == of[0].id);
                if let Some(root) = root {
                    assert!(close(x.anchor, root.relevance), "{x:?}");
                }
            }
        }
        assert!(
            close(x.score, 0.5 * x.relevance + 0.5 * x.anchor * x.structure),
            "{x:?}"
        );
        for v in [x.structure, x.relevance, x.anchor, x.score] {
            assert!((0.0..=1.0).contains(&v), "{x:?}");
        }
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
    assert_eq!(rates.depth, 0);
    // "about" is a stopword: the content terms are `confused` and `rates`, and Rates has one of
    // them, so the keyword signal is exactly 1/2; the vector signal adds to it.
    assert_eq!(
        recall::content_terms("confused about rates"),
        ["confused", "rates"]
    );
    assert_eq!(rates.matched_terms, Some(1));
    assert!(close(rates.keyword_signal, 0.5));
    assert!(rates.cosine.unwrap() > r.calibration.floor_cos);
    assert!(rates.vector_signal > 0.0);
    assert!(rates.relevance > 0.5 && rates.relevance < 1.0);
    assert!(rates.keyword_score.unwrap() > 0.0);
    let division = get(&r, "division");
    assert_eq!(division.depth, 2);
    assert_eq!(
        division.why,
        Why::Prerequisite {
            of: vec![named("rates", "Rates")],
            via: named("ratios", "Ratios"),
        }
    );
    assert_eq!(division.status, "slipped");
    assert_eq!(division.recent_slips, 1, "the September slip is not recent");
    let ratios = get(&r, "ratios");
    assert_eq!(ratios.depth, 1);
    assert_eq!(
        ratios.why,
        Why::Prerequisite {
            of: vec![named("rates", "Rates")],
            via: named("rates", "Rates"),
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
    assert!(close(
        rates.score,
        0.5 * rates.relevance * (1.0 + rates.structure)
    ));
    assert!(close(
        division.score,
        0.5 * rates.relevance * division.structure
    ));
    check_formula(&r, 3);
}

fn named(id: &str, name: &str) -> Named {
    Named {
        id: id.into(),
        name: name.into(),
    }
}

#[test]
fn a_walk_only_concept_ranks_on_structure_times_its_roots_relevance() {
    let (_dir, _db, mut conn) = store();
    let e = hash();
    let r = run(&mut conn, Some(&e), "confused about rates", 10, 2);
    let anchor = get(&r, "rates").relevance;
    for id in ["division", "ratios", "fractions"] {
        let x = get(&r, id);
        assert_eq!(x.relevance, 0.0, "{x:?}");
        assert_eq!((x.cosine, x.keyword_score), (None, None), "{x:?}");
        assert!(close(x.anchor, anchor), "{x:?}");
        assert!(close(x.score, 0.5 * anchor * x.structure), "{x:?}");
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
                    ("floor_cos", Value::Float(0.0)),
                    ("full_cos", Value::Float(0.5)),
                    ("terms", s(&embed::keyword_query(text))),
                    (
                        "term_list",
                        str_list(recall::content_terms(text).iter().map(String::as_str)),
                    ),
                    ("candidates", Value::Int(100)),
                    ("min_relevance", Value::Float(recall::MIN_RELEVANCE)),
                    ("limit", Value::Int(50)),
                    ("depth", Value::Int(4)),
                    ("rrf_k", Value::Float(embed::RRF_K)),
                    ("now", s(NOW)),
                    ("subject_id", Value::Null),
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
    assert_eq!(get(&none, "rates").cosine, None);
    assert!(get(&none, "rates").keyword_score.is_some());
    check_formula(&none, 3);
    // `hash`: the vector half runs too.
    let e = hash();
    let hybrid = run(&mut conn, Some(&e), "confused about rates", 10, 2);
    assert_eq!(hybrid.vector, VectorHalf::Used);
    assert!(get(&hybrid, "rates").cosine.is_some());
    // Without the embedder the vector half finds nothing; with it, a text sharing words with a
    // concept's text is a vector hit too.
    let v = run(&mut conn, Some(&e), "kilometres per hour", 10, 0);
    assert!(
        v.results
            .iter()
            .any(|x| x.id == "rates" && x.cosine.is_some())
    );
    let k = run(&mut conn, None, "kilometres per hour", 10, 0);
    assert!(k.results.iter().all(|x| x.cosine.is_none()));
}

#[test]
fn keyword_recall_handles_fulltext_syntax_as_plain_words() {
    let (_dir, _db, mut conn) = store();
    for text in ["\"rates\"", "rates*", "name:rates", "(rates)"] {
        let result = run(&mut conn, None, text, 10, 0);
        assert!(ids(&result).contains(&"rates"), "{text:?}: {result:?}");
    }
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
    assert_eq!(v.cosine, None);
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
fn another_model_falls_back_to_keyword_and_graph_and_so_does_a_failing_one() {
    let (_dir, _db, mut conn) = store();
    let both = run(&mut conn, Some(&hash()), "confused about rates", 10, 2);
    // bge's contract on a hash-embedded store: its vectors are in another space, so the vector
    // half is not run, and recall is keyword plus graph, the same as with no embedder at all.
    let other = HashEmbedder::with_contract(EmbeddingContract::default());
    let r = run(&mut conn, Some(&other), "confused about rates", 10, 2);
    match &r.vector {
        VectorHalf::Mismatch(why) => assert!(why.contains("bge-small"), "{why}"),
        v => panic!("{v:?}"),
    }
    assert_eq!(ids(&r), ["rates", "division", "ratios", "fractions"]);
    assert!(r.results.iter().all(|x| x.cosine.is_none()));
    let none = run(&mut conn, None, "confused about rates", 10, 2);
    assert_eq!(r.results, none.results);
    assert!(get(&both, "rates").relevance > get(&r, "rates").relevance);
    check_formula(&r, 3);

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

// Relevance is absolute -------------------------------------------------------------------------

/// A fake anisotropic model, like real sentence embedders: every vector shares a common
/// direction, so *every* pair of texts has a cosine near 0.8, and texts sharing words score
/// higher. `v = sqrt(0.8) u + sqrt(0.2) h` with `u` fixed and `h` the unit hash vector, so
/// `cos(a, b) = 0.8 + 0.2 cos_hash(a, b)`. Calibrated as a real model would be: a hit must beat
/// 0.85 and is fully relevant at 0.95.
struct Anisotropic {
    hash: HashEmbedder,
}

impl Anisotropic {
    fn new() -> Self {
        Self {
            hash: HashEmbedder::with_contract(EmbeddingContract {
                model: "test/anisotropic".into(),
                dim: DIM,
                metric: "cosine".into(),
                normalized: true,
            }),
        }
    }
    fn cos(&self, a: &str, b: &str) -> f64 {
        let v = self.embed_texts(&[a.into(), b.into()]).unwrap();
        v[0].iter().zip(&v[1]).map(|(x, y)| f64::from(x * y)).sum()
    }
}

impl Embedder for Anisotropic {
    fn contract(&self) -> &EmbeddingContract {
        self.hash.contract()
    }
    fn embed_texts(&self, texts: &[String]) -> keystone::Result<Vec<Vec<f32>>> {
        let (shared, own) = (0.8f32.sqrt(), 0.2f32.sqrt());
        let u = 1.0 / (DIM as f32).sqrt();
        Ok(self
            .hash
            .embed_texts(texts)?
            .into_iter()
            .map(|h| {
                // The hash part, made orthogonal to the shared direction and unit length, so the
                // sum is unit length and the cosines are exact.
                let along: f32 = h.iter().map(|x| x * u).sum();
                let h: Vec<f32> = h.iter().map(|x| x - along * u).collect();
                let n = h.iter().map(|x| x * x).sum::<f32>().sqrt();
                h.iter().map(|x| shared * u + own * x / n).collect()
            })
            .collect())
    }
    fn calibration(&self) -> Calibration {
        Calibration {
            floor_cos: 0.85,
            full_cos: 0.95,
        }
    }
}

#[test]
fn with_an_anisotropic_model_gibberish_finds_nothing_and_structure_cannot_beat_relevance() {
    let e = Anisotropic::new();
    // The anisotropy: unrelated texts sit near 0.8, far above 0; a real match is higher.
    let unrelated = e.cos("zxqv blorf", "Division. Splitting into equal groups");
    assert!((0.75..0.85).contains(&unrelated), "{unrelated}");
    let real = e.cos("parts of a whole", "Fractions. Parts of a whole");
    assert!(real > 0.9, "{real}");
    let (_dir, _db, mut conn) = store_with(&e);

    // Gibberish: every concept is within the top candidates of the vector index (all at ~0.8),
    // but none clears the floor, and no word matches. A rank-only fusion would have called the
    // nearest of them relevant.
    let r = run(&mut conn, Some(&e), "zxqv blorf quuxle", 10, 2);
    assert_eq!(r.vector, VectorHalf::Used);
    assert!(r.results.is_empty(), "{:?}", ids(&r));

    // Fractions is the real hit, and mastered (structure 0.25). Division is slipped, recently,
    // with as many dependents (structure 0.83) but is unrelated to the text: it is not a hit,
    // and nothing structural lifts it over the real best hit.
    let r = run(&mut conn, Some(&e), "parts of a whole", 10, 2);
    assert_eq!(ids(&r)[0], "fractions", "{r:#?}");
    let f = get(&r, "fractions");
    assert_eq!(f.status, "mastered");
    assert!(f.vector_signal > 0.5 && f.relevance > 0.5, "{f:?}");
    for x in &r.results[1..] {
        assert!(x.score < f.score, "{x:?}");
        assert!(x.relevance < f.relevance, "{x:?}");
    }
    if let Some(d) = r.results.iter().find(|x| x.id == "division") {
        panic!("division is unrelated and not a prerequisite of fractions: {d:?}");
    }
    check_formula(&r, 3);

    // A weak vector match (one shared word with a long text) counts only for what it is worth.
    let r = run(&mut conn, Some(&e), "plants", 10, 0);
    assert_eq!(ids(&r), ["photosynthesis"]);
    let p = get(&r, "photosynthesis");
    assert!(p.relevance >= recall::MIN_RELEVANCE, "{p:?}");
}

#[test]
fn a_prerequisite_of_several_hits_names_them_all() {
    let (_dir, _db, mut conn) = store();
    graph::add_concepts(
        &mut conn,
        &[],
        &[concept(
            "percent",
            "Percentages",
            "Parts per hundred",
            &["fractions"],
        )],
        NOW,
    )
    .unwrap();
    // Two hits (Ratios, Percentages), each one hop above Fractions.
    let r = run(&mut conn, None, "ratios percentages", 10, 1);
    let f = get(&r, "fractions");
    assert_eq!(f.depth, 1);
    match &f.why {
        Why::Prerequisite { of, via } => {
            let mut roots: Vec<&str> = of.iter().map(|n| n.id.as_str()).collect();
            assert_eq!(
                &roots[0],
                &via.id.as_str(),
                "via is the first root at depth 1"
            );
            roots.sort();
            assert_eq!(roots, ["percent", "ratios"]);
            // Most relevant root first (the hits' own order: relevance, then fused rank, then id).
            let rel: Vec<f64> = of.iter().map(|n| get(&r, &n.id).relevance).collect();
            assert!(rel[0] >= rel[1], "{rel:?}");
            assert!(close(f.anchor, rel[0]));
        }
        w => panic!("{w:?}"),
    }
    // Division is a prerequisite of Ratios only.
    match &get(&r, "division").why {
        Why::Prerequisite { of, .. } => assert_eq!(of, &[named("ratios", "Ratios")]),
        w => panic!("{w:?}"),
    }
    check_formula(&r, 4); // Fractions now has 4 dependents.
}

// Calibration with the real model -------------------------------------------------------------

/// The cache the real model is read from: `FASTEMBED_CACHE_DIR`, else `~/.cache/fastembed`.
/// fastembed itself prefers `HF_HOME` when that is set, so run this with `HF_HOME` unset (or
/// pointing at a cache that has the model).
fn bge_cache() -> Option<std::path::PathBuf> {
    let dir = std::env::var("FASTEMBED_CACHE_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|_| {
            std::env::var("HOME").map(|h| std::path::Path::new(&h).join(".cache/fastembed"))
        })
        .ok()?;
    let root = std::env::var("HF_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| dir.clone());
    let model = root.join("models--Xenova--bge-small-en-v1.5/snapshots");
    let present = std::fs::read_dir(&model)
        .ok()?
        .flatten()
        .any(|s| s.path().join("onnx/model.onnx").exists());
    present.then_some(dir)
}

/// A realistic study guide across four subjects, for calibration.
fn calibration_guide() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
        (
            "fractions",
            "math",
            "Fractions",
            "Parts of a whole, written as a numerator over a denominator",
        ),
        (
            "division",
            "math",
            "Division",
            "Splitting a quantity into equal groups",
        ),
        (
            "ratios",
            "math",
            "Ratios",
            "Comparing two quantities by division",
        ),
        (
            "rates",
            "math",
            "Rates",
            "A ratio with units, such as kilometres per hour",
        ),
        (
            "percent",
            "math",
            "Percentages",
            "Parts per hundred; converting between fractions, decimals and percentages",
        ),
        (
            "linear-eq",
            "math",
            "Linear equations",
            "Solving equations like 3x + 2 = 11 for the unknown",
        ),
        (
            "pythagoras",
            "math",
            "Pythagoras' theorem",
            "In a right triangle the square on the hypotenuse equals the sum of the squares on the other two sides",
        ),
        (
            "photosynthesis",
            "bio",
            "Photosynthesis",
            "How plants use light, water and carbon dioxide to make glucose and oxygen",
        ),
        (
            "cell-resp",
            "bio",
            "Cellular respiration",
            "How cells release energy from glucose using oxygen",
        ),
        (
            "mitosis",
            "bio",
            "Mitosis",
            "Cell division that produces two identical daughter cells",
        ),
        (
            "dna",
            "bio",
            "DNA structure",
            "The double helix of nucleotides that stores genetic information",
        ),
        (
            "ecosystems",
            "bio",
            "Food webs",
            "How energy flows between producers, consumers and decomposers",
        ),
        (
            "atoms",
            "chem",
            "Atomic structure",
            "Protons, neutrons and electrons, and how they are arranged in an atom",
        ),
        (
            "bonding",
            "chem",
            "Chemical bonding",
            "Ionic and covalent bonds between atoms",
        ),
        (
            "acids",
            "chem",
            "Acids and bases",
            "The pH scale, neutralisation and indicators",
        ),
        (
            "moles",
            "chem",
            "The mole",
            "Counting particles with Avogadro's number and molar mass",
        ),
        (
            "ww1-causes",
            "hist",
            "Causes of the First World War",
            "Militarism, alliances, imperialism and nationalism before 1914",
        ),
        (
            "french-rev",
            "hist",
            "The French Revolution",
            "The fall of the monarchy in France from 1789 and the Reign of Terror",
        ),
        (
            "industrial",
            "hist",
            "The Industrial Revolution",
            "Factories, steam power and the move from farms to cities in Britain",
        ),
        (
            "cold-war",
            "hist",
            "The Cold War",
            "The rivalry between the United States and the Soviet Union after 1945",
        ),
    ]
}

/// (search text, the concept it is about, shares a content word with that concept's text)
fn calibration_queries() -> Vec<(&'static str, &'static str, bool)> {
    vec![
        ("I'm confused about rates", "rates", true),
        (
            "how do I add fractions with different denominators",
            "fractions",
            true,
        ),
        ("what is a ratio", "ratios", true),
        ("how to solve linear equations", "linear-eq", true),
        ("explain photosynthesis", "photosynthesis", true),
        ("what happens in mitosis", "mitosis", true),
        ("I don't understand covalent bonds", "bonding", true),
        ("what is the pH scale", "acids", true),
        ("why did the French Revolution happen", "french-rev", true),
        ("what caused the First World War", "ww1-causes", true),
        // Paraphrases: no content word in common with the concept's text.
        ("how fast is a car going in miles an hour", "rates", false),
        ("sharing a pizza into slices", "fractions", false),
        ("finding x in an algebra problem", "linear-eq", false),
        (
            "the longest side of a right-angled triangle",
            "pythagoras",
            false,
        ),
        (
            "how do leaves turn sunlight into food",
            "photosynthesis",
            false,
        ),
        ("why is lemon juice sour", "acids", false),
        ("the genetic code inside chromosomes", "dna", false),
        ("why did Germany go to war in 1914", "ww1-causes", false),
        (
            "the space race between America and Russia",
            "cold-war",
            false,
        ),
        ("how our bodies get energy from sugar", "cell-resp", false),
    ]
}

const GIBBERISH: &[&str] = &[
    "zxqv blorf quuxle",
    "asdf qwer zxcv",
    "lorem ipsum dolor sit amet",
    "xkcd fnord wibble",
    "ggggg hhhhh",
    "the of and to in",
];

fn quantile(sorted: &[f64], q: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * q).round() as usize]
}

/// Measures bge-small-en-v1.5's cosines on [`calibration_guide`] and checks
/// [`Calibration::BGE_SMALL_EN_V15`] against them. Needs the model in the cache (see
/// [`bge_cache`]); never downloads it.
///
/// `env -u HF_HOME FASTEMBED_CACHE_DIR=$HOME/.cache/fastembed cargo test --release --test it
/// recall::bge_calibration_with_the_real_model -- --ignored --nocapture`
#[test]
#[ignore = "needs the bge-small-en-v1.5 model in the local cache"]
fn bge_calibration_with_the_real_model() {
    let Some(cache) = bge_cache() else {
        eprintln!("bge-small-en-v1.5 is not in the cache: skipped (nothing is downloaded)");
        return;
    };
    let e = embed::FastEmbedder::with_cache_dir(cache).unwrap();
    let guide = calibration_guide();
    let texts: Vec<String> = guide
        .iter()
        .map(|(_, _, n, d)| embed::concept_text(n, d))
        .collect();
    let cv = embed::embed(&e, &texts).unwrap();
    let cos =
        |a: &[f32], b: &[f32]| -> f64 { a.iter().zip(b).map(|(x, y)| f64::from(x * y)).sum() };
    let subject = |id: &str| guide.iter().find(|g| g.0 == id).unwrap().1;

    let (mut shared, mut para, mut related, mut unrelated, mut gib) =
        (vec![], vec![], vec![], vec![], vec![]);
    let mut top1 = 0;
    let queries = calibration_queries();
    for (q, target, shares) in &queries {
        let qv = embed::embed(&e, &[q.to_string()]).unwrap().remove(0);
        let mut best = ("", f64::MIN);
        for ((id, subj, _, _), v) in guide.iter().zip(&cv) {
            let c = cos(&qv, v);
            if c > best.1 {
                best = (id, c);
            }
            if id == target {
                if *shares { &mut shared } else { &mut para }.push(c);
            } else if *subj == subject(target) {
                related.push(c);
            } else {
                unrelated.push(c);
            }
        }
        if best.0 == *target {
            top1 += 1;
        } else {
            eprintln!(
                "  top hit for {q:?} is {} ({:.3}), not {target}",
                best.0, best.1
            );
        }
    }
    for g in GIBBERISH {
        let qv = embed::embed(&e, &[g.to_string()]).unwrap().remove(0);
        for v in &cv {
            gib.push(cos(&qv, v));
        }
    }
    for xs in [
        &mut shared,
        &mut para,
        &mut related,
        &mut unrelated,
        &mut gib,
    ] {
        xs.sort_by(f64::total_cmp);
    }
    let show = |name: &str, xs: &[f64]| {
        eprintln!(
            "{name:<34} n={:<4} min {:.3}  p05 {:.3}  median {:.3}  p95 {:.3}  max {:.3}",
            xs.len(),
            xs[0],
            quantile(xs, 0.05),
            quantile(xs, 0.5),
            quantile(xs, 0.95),
            xs[xs.len() - 1]
        )
    };
    eprintln!(
        "bge-small-en-v1.5, {} concepts, {} queries:",
        guide.len(),
        queries.len()
    );
    show("true match, shares a word", &shared);
    show("true match, paraphrase", &para);
    show("other concept, same subject", &related);
    show("other concept, other subject", &unrelated);
    show("gibberish vs any concept", &gib);
    eprintln!("top-1 correct: {top1}/{}", queries.len());

    let c = Calibration::BGE_SMALL_EN_V15;
    eprintln!("calibration: floor {} full {}", c.floor_cos, c.full_cos);
    // The floor sits above every gibberish pair and every concept of another subject, and below
    // every true match that shares a word and most paraphrases.
    assert!(
        gib[gib.len() - 1] < c.floor_cos,
        "gibberish above the floor"
    );
    assert!(
        unrelated[unrelated.len() - 1] < c.floor_cos,
        "unrelated above the floor"
    );
    assert!(shared[0] > c.floor_cos, "a true match below the floor");
    let lost = para.iter().filter(|x| **x <= c.floor_cos).count();
    eprintln!("paraphrases at or below the floor: {lost}/{}", para.len());
    assert!(lost <= 2, "{lost} paraphrases below the floor");
    // `full` is about the typical true match that shares a word.
    assert!((quantile(&shared, 0.5) - c.full_cos).abs() <= 0.02);
    assert!(top1 >= queries.len() - 2);

    // End to end, through the store and the statement.
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        embedding: e.contract().clone(),
        ..Default::default()
    };
    let (db, _) = schema::open(dir.path().join("bge.rl"), &config).unwrap();
    let mut conn = db.connect().unwrap();
    let concepts: Vec<NewConcept> = guide
        .iter()
        .map(|(id, _, n, d)| concept(id, n, d, &[]))
        .collect();
    embed::add_concepts(&mut conn, &e, &[], &concepts, NOW).unwrap();
    for g in GIBBERISH {
        let r = run(&mut conn, Some(&e), g, 10, 0);
        let hits: Vec<_> = r.results.iter().map(|x| (&x.id, x.relevance)).collect();
        eprintln!("recall {g:?}: {hits:?}");
        assert!(hits.is_empty(), "gibberish {g:?} found {hits:?}");
    }
    let mut missed = 0;
    for (q, target, shares) in &queries {
        let r = run(&mut conn, Some(&e), q, 10, 0);
        let top: Vec<_> = r
            .results
            .iter()
            .take(3)
            .map(|x| format!("{} {:.2}", x.id, x.relevance))
            .collect();
        eprintln!("recall {q:?}: {top:?}");
        let found = r.results.iter().take(3).any(|x| x.id == *target);
        assert!(found || !shares, "{q:?}: {:?}", ids(&r));
        if !found {
            missed += 1;
        }
    }
    assert!(missed <= 2, "{missed} paraphrases not in the top 3");
}

// Cost ------------------------------------------------------------------------------------------

/// Times recall on 2,000 concepts with 6 prerequisites each (12,000 `REQUIRES` edges). Run on a
/// release build; the numbers are in `docs/graph-model.md`, "Recall".
///
/// `cargo test --release --test it recall::recall_timing_at_2000_concepts -- --ignored --nocapture`
#[test]
#[ignore = "a timing, for a release build"]
fn recall_timing_at_2000_concepts() {
    const N: usize = 2000;
    const PRE: usize = 6;
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rand = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let word = |i: usize| format!("w{i}");
    let concepts: Vec<NewConcept> = (0..N)
        .map(|i| {
            let mut pres: Vec<usize> = Vec::new();
            while pres.len() < PRE.min(i) {
                let j = rand(i);
                if !pres.contains(&j) {
                    pres.push(j);
                }
            }
            let pres: Vec<String> = pres.iter().map(|j| format!("c{j:04}")).collect();
            let pres: Vec<&str> = pres.iter().map(String::as_str).collect();
            let desc = format!(
                "{} {} {}",
                word(rand(300)),
                word(rand(300)),
                word(rand(300))
            );
            concept(
                &format!("c{i:04}"),
                &format!("Topic {i} {}", word(rand(300))),
                &desc,
                &pres,
            )
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let e = hash();
    let config = StoreConfig {
        embedding: e.contract().clone(),
        ..Default::default()
    };
    let (db, _) = schema::open(dir.path().join("big.rl"), &config).unwrap();
    let mut conn = db.connect().unwrap();
    let t = std::time::Instant::now();
    for chunk in concepts.chunks(200) {
        embed::add_concepts(&mut conn, &e, &[], chunk, NOW).unwrap();
    }
    let edges: i64 = match &conn
        .query("MATCH (:Concept)-[r:REQUIRES]->(:Concept) RETURN count(r) AS n")
        .unwrap()
        .rows[0][0]
    {
        Value::Int(n) => *n,
        v => panic!("{v:?}"),
    };
    eprintln!(
        "built {N} concepts, {edges} REQUIRES edges in {:.1?}",
        t.elapsed()
    );
    // Mastered or slipped statuses on a tenth of them, so structure varies.
    for i in (0..N).step_by(10) {
        let to = if i % 20 == 0 { "slipped" } else { "mastered" };
        set_status(
            &mut conn,
            &format!("m{i}"),
            &format!("c{i:04}"),
            to,
            "2026-12-01T09:00:00Z",
        );
    }
    for (label, text, limit, depth, emb) in [
        (
            "limit 10, depth 2, hash",
            "w17 w42 w99",
            10usize,
            2u32,
            true,
        ),
        (
            "limit 10, depth 2, keyword only",
            "w17 w42 w99",
            10,
            2,
            false,
        ),
        (
            "limit 50, depth 4, hash",
            "w17 w42 w99 w123 w200",
            50,
            4,
            true,
        ),
        (
            "limit 50, depth 4, keyword only",
            "w17 w42 w99 w123 w200",
            50,
            4,
            false,
        ),
    ] {
        let emb: Option<&dyn Embedder> = if emb { Some(&e) } else { None };
        let first = run(&mut conn, emb, text, limit, depth);
        let mut times: Vec<f64> = (0..7)
            .map(|_| {
                let t = std::time::Instant::now();
                let r = run(&mut conn, emb, text, limit, depth);
                assert_eq!(r, first);
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        let hits = first.results.iter().filter(|x| x.why == Why::Hit).count();
        eprintln!(
            "{label:<34} {} results ({hits} hits, deepest {}): median {:.1} ms, min {:.1} ms, max {:.1} ms",
            first.results.len(),
            first.results.iter().map(|x| x.depth).max().unwrap_or(0),
            times[3],
            times[0],
            times[6]
        );
    }
}
