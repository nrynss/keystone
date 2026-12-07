//! T2.6 acceptance: `keystone simulate` replays a seeded study history through the public APIs.
//! The same seed gives the same store contents; the default run shows every rung, a slip and a
//! due review.

use std::collections::{BTreeMap, BTreeSet};

use keystone::grade::{self, Kind};
use keystone::mastery::Status;
use keystone::queries::{self, params, s};
use keystone::relate::{Connection, Database, QueryResult};
use keystone::schema::{self, StoreConfig};
use keystone::simulate::{self, RUNGS, Rng, SimConfig, Summary};
use keystone::{Error, study};

struct Run {
    _dir: tempfile::TempDir,
    _db: Database,
    conn: Connection,
    summary: Summary,
    dump: String,
}

fn run(cfg: &SimConfig) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sim.rl");
    simulate::create(&path, cfg).unwrap();
    // Read it back from the file, as a later reader would.
    let (db, _) = schema::open(&path, &StoreConfig::default()).unwrap();
    let mut conn = db.connect().unwrap();
    let summary = simulate::summarize(&mut conn).unwrap();
    let dump = simulate::canonical_dump(&mut conn).unwrap();
    Run {
        _dir: dir,
        _db: db,
        conn,
        summary,
        dump,
    }
}

fn column(r: &QueryResult, name: &str) -> Vec<String> {
    let i = r.header.columns.iter().position(|c| c == name).unwrap();
    r.rows
        .iter()
        .map(|row| row[i].to_display_string())
        .collect()
}

#[test]
fn splitmix64_matches_its_reference_and_is_seeded() {
    // The published SplitMix64 outputs for seed 0.
    let mut r = Rng::new(0);
    assert_eq!(r.next_u64(), 0xE220_A839_7B1D_CDAF);
    assert_eq!(r.next_u64(), 0x6E78_9E6A_A1B9_65F4);
    let (mut a, mut b, mut c) = (Rng::new(5), Rng::new(5), Rng::new(6));
    let (xs, ys, zs): (Vec<u64>, Vec<u64>, Vec<u64>) = (
        (0..8).map(|_| a.next_u64()).collect(),
        (0..8).map(|_| b.next_u64()).collect(),
        (0..8).map(|_| c.next_u64()).collect(),
    );
    assert_eq!(xs, ys);
    assert_ne!(xs, zs);
    let mut r = Rng::new(1);
    for _ in 0..1000 {
        let u = r.unit();
        assert!((0.0..1.0).contains(&u));
        assert!(r.below(7) < 7);
    }
}

#[test]
fn the_same_seed_gives_the_same_store_and_another_seed_differs() {
    let cfg = SimConfig::default();
    let (a, b) = (run(&cfg), run(&cfg));
    assert!(a.dump.len() > 10_000, "a real dump: {} bytes", a.dump.len());
    assert_eq!(a.dump, b.dump, "same seed, same store contents");
    assert_eq!(a.summary, b.summary);
    let other = run(&SimConfig {
        seed: cfg.seed + 1,
        ..cfg
    });
    assert_ne!(a.dump, other.dump, "another seed, another history");
}

#[test]
fn the_dump_has_no_wall_clock_or_answer_keys() {
    let r = run(&SimConfig {
        days: 14,
        ..SimConfig::default()
    });
    // Every timestamp is in simulated time: weeks from START, never the year the test runs.
    assert!(!r.dump.contains("created_at"));
    assert!(r.dump.contains("2026-09-"));
    for forbidden in ["key_", "rubric", "accepted", "case_sensitive"] {
        assert!(!r.dump.contains(forbidden), "{forbidden} leaked");
    }
}

#[test]
fn the_default_run_shows_every_rung_a_slip_and_a_due_review() {
    let r = run(&SimConfig::default());
    let sum = &r.summary;
    // Every rung is occupied at the end of the run ...
    assert!(sum.every_rung_now(), "rungs now: {:?}", sum.rungs_now);
    for rung in RUNGS {
        assert!(sum.now(rung) >= 1, "{rung:?}");
    }
    // ... and every rung was reached along the way.
    assert_eq!(sum.rungs_reached, RUNGS.to_vec());
    // At least one slip, and at least one due review (one waiting now, one passed).
    assert!(sum.slips >= 1);
    assert!(sum.due_reviews >= 1);
    assert!(sum.now(Status::Due) >= 1);
    assert!(
        sum.reviews_passed >= 1,
        "a due concept was reviewed back to mastered"
    );
    assert!(sum.graded_answers > 100);
    assert!(
        sum.graded_right < sum.graded_answers,
        "some answers are wrong"
    );
}

#[test]
fn the_default_run_leaves_the_warnings_something_to_say() {
    let mut r = run(&SimConfig::default());
    let warnings = study::load_bearing_warnings(&mut r.conn).unwrap();
    assert_eq!(warnings.len(), r.summary.load_bearing);
    assert!(
        !warnings.is_empty(),
        "a slipped or due concept holds others up"
    );
}

#[test]
fn history_reaches_every_rung_for_several_seeds() {
    for seed in 1..=4 {
        let r = run(&SimConfig {
            seed,
            ..SimConfig::default()
        });
        assert_eq!(r.summary.rungs_reached, RUNGS.to_vec(), "seed {seed}");
        assert!(r.summary.slips >= 1, "seed {seed}");
        assert!(r.summary.due_reviews >= 1, "seed {seed}");
    }
}

#[test]
fn free_text_answers_are_recorded_and_graded_but_never_evidence() {
    let mut r = run(&SimConfig::default());
    let answers = queries::LIST_ANSWERS
        .run(&mut r.conn, Default::default())
        .unwrap();
    let (ids, graders, correct) = (
        column(&answers, "id"),
        column(&answers, "grader"),
        column(&answers, "correct"),
    );
    let model: BTreeSet<&String> = ids
        .iter()
        .zip(&graders)
        .filter(|(_, g)| *g == "model")
        .map(|(id, _)| id)
        .collect();
    assert!(!model.is_empty(), "the student wrote free-text answers");
    for ((id, g), c) in ids.iter().zip(&graders).zip(&correct) {
        if g == "model" {
            assert!(c == "true" || c == "false", "{id} was graded by the model");
        } else {
            assert_eq!(g, "keystone");
        }
    }
    // No status change cites a model-graded answer.
    let concepts = queries::LIST_CONCEPTS
        .run(&mut r.conn, Default::default())
        .unwrap();
    for id in column(&concepts, "id") {
        let h = queries::CONCEPT_HISTORY
            .run(&mut r.conn, params([("id", s(&id))]))
            .unwrap();
        let i = h
            .header
            .columns
            .iter()
            .position(|c| c == "evidence")
            .unwrap();
        for row in &h.rows {
            let text = row[i].to_display_string();
            for m in &model {
                assert!(!text.contains(m.as_str()), "{m} is evidence for {id}");
            }
        }
    }
}

#[test]
fn it_refuses_to_overwrite_and_checks_its_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sim.rl");
    let cfg = SimConfig {
        days: 7,
        ..SimConfig::default()
    };
    simulate::create(&path, &cfg).unwrap();
    let before = std::fs::read(&path).unwrap();
    match simulate::create(&path, &cfg) {
        Err(Error::Io { source, .. }) => {
            assert_eq!(source.kind(), std::io::ErrorKind::AlreadyExists)
        }
        other => panic!("expected AlreadyExists, got {other:?}"),
    }
    assert_eq!(std::fs::read(&path).unwrap(), before, "left as it was");
    // Nothing is created for a bad argument.
    let fresh = dir.path().join("other.rl");
    for bad in [
        SimConfig {
            days: 0,
            ..SimConfig::default()
        },
        SimConfig {
            days: simulate::MAX_DAYS + 1,
            ..SimConfig::default()
        },
        SimConfig {
            timezone: "Mars/Olympus".into(),
            ..SimConfig::default()
        },
    ] {
        assert!(simulate::create(&fresh, &bad).is_err());
        assert!(!fresh.exists());
    }
}

#[test]
fn another_timezone_is_stored_and_the_run_still_works() {
    let cfg = SimConfig {
        days: 21,
        timezone: "Asia/Kolkata".into(),
        ..SimConfig::default()
    };
    let mut r = run(&cfg);
    assert!(r.dump.contains("Asia/Kolkata"));
    let meta = schema::meta(&mut r.conn).unwrap();
    assert_eq!(meta.timezone, "Asia/Kolkata");
    assert!(r.summary.graded_answers > 0);
}

#[test]
fn the_curriculum_is_a_deep_graph_of_every_graded_kind_with_consistent_keys() {
    let cur = simulate::curriculum();
    assert!((10..=20).contains(&cur.concepts.len()));
    // Depth: the longest chain of prerequisites.
    let requires: BTreeMap<&str, &Vec<String>> = cur
        .concepts
        .iter()
        .map(|c| (c.id.as_str(), &c.prerequisites))
        .collect();
    fn depth(id: &str, requires: &BTreeMap<&str, &Vec<String>>) -> usize {
        1 + requires[id]
            .iter()
            .map(|p| depth(p, requires))
            .max()
            .unwrap_or(0)
    }
    let deepest = requires.keys().map(|c| depth(c, &requires)).max().unwrap();
    assert!(deepest >= 3, "depth {deepest}");
    let kinds: BTreeSet<&str> = cur
        .questions
        .iter()
        .map(|q| q.question.key.kind().as_str())
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from(["mcq", "numeric", "short_exact", "free_text"])
    );
    for c in &cur.concepts {
        let n = cur
            .questions
            .iter()
            .filter(|q| q.question.concept_id == c.id && q.question.key.kind() != Kind::FreeText)
            .count();
        assert!(n >= 3, "{} has {n} graded questions", c.id);
    }

    // Every right answer is graded right and every wrong one wrong, in a scratch store.
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = schema::open(dir.path().join("c.rl"), &StoreConfig::default()).unwrap();
    let mut conn = db.connect().unwrap();
    let t = "2026-09-07T09:00:00Z";
    keystone::graph::add_concepts(
        &mut conn,
        std::slice::from_ref(&cur.material),
        &cur.concepts,
        t,
    )
    .unwrap();
    let mut n = 0;
    for q in &cur.questions {
        grade::create_question(&mut conn, &q.question, t).unwrap();
        let tries = std::iter::once((&q.right, true)).chain(q.wrong.iter().map(|w| (w, false)));
        for (verbatim, expect) in tries {
            n += 1;
            let got =
                grade::submit_answer(&mut conn, &q.question.id, &format!("x{n}"), verbatim, t)
                    .unwrap();
            if q.question.key.kind() == Kind::FreeText {
                assert_eq!(got.correct, None);
            } else {
                assert_eq!(got.correct, Some(expect), "{} {verbatim}", q.question.id);
            }
        }
    }
}
