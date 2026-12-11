//! T2.6 acceptance: `keystone simulate` replays a seeded study history through the public APIs.
//! The same seed gives the same store contents; the default run shows every rung, a slip and a
//! due review.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, OnceLock};

use keystone::grade::{self, Kind};
use keystone::queries::{self, params, s};
use keystone::relate::{Connection, Database, QueryResult};
use keystone::schema::{self, StoreConfig};
use keystone::simulate::{self, RUNGS, Rng, SimConfig, SimReport, Summary};
use keystone::{Error, time};

struct Run {
    _dir: tempfile::TempDir,
    _db: Database,
    conn: Connection,
    report: SimReport,
    summary: Summary,
    dump: String,
}

fn run(cfg: &SimConfig) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sim.rl");
    let (report, _) = simulate::create(&path, cfg).unwrap();
    // Read it back from the file, as a later reader would.
    let (db, _) = schema::open(&path, &StoreConfig::default()).unwrap();
    let mut conn = db.connect().unwrap();
    let summary = simulate::summarize(&mut conn).unwrap();
    let dump = simulate::canonical_dump(&mut conn).unwrap();
    Run {
        _dir: dir,
        _db: db,
        conn,
        report,
        summary,
        dump,
    }
}

/// The default run, made once and shared by the tests that only read it.
fn default_run() -> MutexGuard<'static, Run> {
    static RUN: OnceLock<Mutex<Run>> = OnceLock::new();
    RUN.get_or_init(|| Mutex::new(run(&SimConfig::default())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The summaries of seeds 1 to SCAN_SEEDS, at most SCAN_THREADS at a time, once.
const SCAN_SEEDS: u64 = 30;
const SCAN_THREADS: usize = 4;
fn scan() -> &'static Vec<(u64, Summary)> {
    static SCAN: OnceLock<Vec<(u64, Summary)>> = OnceLock::new();
    SCAN.get_or_init(|| {
        let seeds: Vec<u64> = (1..=SCAN_SEEDS).collect();
        let mut out = Vec::new();
        for chunk in seeds.chunks(SCAN_THREADS) {
            std::thread::scope(|sc| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|&seed| {
                        sc.spawn(move || {
                            let r = run(&SimConfig {
                                seed,
                                ..SimConfig::default()
                            });
                            (seed, r.summary)
                        })
                    })
                    .collect();
                out.extend(handles.into_iter().map(|h| h.join().unwrap()));
            });
        }
        out
    })
}

/// Every `YYYY-MM-DDTHH:MM:SS` in `text`.
fn timestamps(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let shape = b"dddd-dd-ddTdd:dd:dd";
    let mut out = Vec::new();
    let mut i = 0;
    while i + shape.len() <= b.len() {
        let ok = shape.iter().enumerate().all(|(k, c)| match c {
            b'd' => b[i + k].is_ascii_digit(),
            c => b[i + k] == *c,
        });
        if ok {
            out.push(&text[i..i + shape.len()]);
            i += shape.len();
        } else {
            i += 1;
        }
    }
    out
}

/// FNV-1a, 64 bit: a fixed, documented hash (std's hashers are not guaranteed stable).
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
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
    let a = default_run();
    let b = run(&SimConfig::default());
    assert!(a.dump.len() > 10_000, "a real dump: {} bytes", a.dump.len());
    assert_eq!(a.dump, b.dump, "same seed, same store contents");
    assert_eq!(a.report, b.report, "same seed, same visits");
    assert_eq!(a.summary, b.summary);
    let other = run(&SimConfig {
        seed: SimConfig::default().seed + 1,
        ..SimConfig::default()
    });
    assert_ne!(a.dump, other.dump, "another seed, another history");
}

/// The default run, pinned: any change to the ladder, grading, study order or the simulation
/// itself changes this. If you changed those on purpose, check the run still shows what the other
/// tests assert, then replace `GOLDEN` with the numbers in the failure message.
const GOLDEN: (usize, usize, usize, usize, u64) = (276, 67, 7, 112, 6749473925940056284);

#[test]
fn the_default_run_matches_its_golden_digest() {
    let r = default_run();
    let count = |prefix: &str| r.dump.lines().filter(|l| l.starts_with(prefix)).count();
    let mut all = r.dump.clone();
    all.push_str("\n-- visits --\n");
    all.push_str(&r.report.log.join("\n"));
    let got = (
        count("answer "),
        count("change "),
        r.summary.slips,
        r.report.log.len(),
        fnv1a(&all),
    );
    assert_eq!(
        got, GOLDEN,
        "the seed-27, 56-day run changed. If that is intended (a rule or the simulation changed), \
         set GOLDEN in tests/it/simulate.rs to {got:?} (answers, changes, slips, visits, FNV-1a of \
         the dump plus the visit log). If it is not, something leaked into the run: a wall-clock \
         time, a hash-map order, or an unintended rule change."
    );
}

#[test]
fn every_timestamp_in_the_store_and_the_visit_log_is_simulated_time() {
    let r = default_run();
    let (first, last) = (&simulate::START[..19], &r.report.ended_at[..19]);
    // A slip's `cooldown_until` lies 48 hours after the slipping answer, so stored timestamps
    // may run that far past the end of the run.
    let end: jiff::Timestamp = r.report.ended_at.parse().unwrap();
    let limit = jiff::Timestamp::from_second(end.as_second() + 48 * 3600)
        .unwrap()
        .to_string();
    let limit = &limit[..19];
    let found = timestamps(&r.dump);
    assert!(found.len() > 300, "{} timestamps", found.len());
    for t in found {
        assert!(
            first <= t && t <= limit,
            "timestamp {t} is outside the simulated window {first} to {limit}: the wall clock leaked in"
        );
    }
    assert!(!r.dump.contains("created_at"));
    assert!(!r.report.log.is_empty());
    for line in &r.report.log {
        let t = &line[..19];
        assert!(first <= t && t <= last, "{line}");
    }
}

#[test]
fn the_dump_has_no_answer_keys_and_lists_every_question() {
    let r = default_run();
    for forbidden in ["key_", "rubric", "accepted", "case_sensitive"] {
        assert!(!r.dump.contains(forbidden), "{forbidden} leaked");
    }
    let questions = r
        .dump
        .lines()
        .filter(|l| l.starts_with("question "))
        .count();
    assert_eq!(questions, simulate::curriculum().questions.len());
}

#[test]
fn the_default_run_shows_every_rung_a_slip_and_a_due_review() {
    // Read back from the store, as the task states it.
    let mut r = default_run();
    let sum = simulate::summarize(&mut r.conn).unwrap();
    assert_eq!(
        sum.rungs_reached,
        RUNGS.to_vec(),
        "a rung was never reached"
    );
    assert!(sum.slips >= 1, "no slip: {sum}");
    assert!(sum.due_reviews >= 1, "no due review: {sum}");
    assert!(
        sum.reviews_passed >= 1,
        "no due concept was reviewed back to mastered: {sum}"
    );
    assert!(sum.graded_answers > 100);
    assert!(
        sum.graded_right < sum.graded_answers,
        "some answers are wrong"
    );
}

#[test]
#[ignore = "30 full simulations, several CPU-minutes; run with `cargo test --test it simulate:: -- --ignored` after changing the ladder or the student"]
fn seeds_reach_every_rung_and_some_seed_shows_all_of_them_at_once_with_a_warning() {
    let scan = scan();
    for (seed, sum) in scan {
        assert_eq!(sum.rungs_reached, RUNGS.to_vec(), "seed {seed}: {sum}");
        assert!(sum.slips >= 1 && sum.due_reviews >= 1, "seed {seed}: {sum}");
    }
    assert!(
        scan.iter().any(|(_, s)| s.every_rung_now()),
        "none of seeds 1..={SCAN_SEEDS} ends with every rung occupied; the ladder or the student \
         changed. Look at `rungs now` per seed (`keystone simulate --seed N --out F`) and, if \
         that is intended, move DEFAULT_SEED and GOLDEN to a seed that does"
    );
    assert!(
        scan.iter().any(|(_, s)| s.at_risk >= 1),
        "no seed has an at-risk warning"
    );
    assert!(scan.iter().any(|(_, s)| s.load_bearing >= 1));
}

#[test]
fn the_default_seed_is_one_that_fills_every_rung() {
    let r = default_run();
    assert!(
        r.summary.every_rung_now() && r.summary.at_risk >= 1 && r.summary.load_bearing >= 1,
        "seed {} no longer fills every rung with warnings ({}); pick one from the seed scan test (`--ignored`) \
         and update GOLDEN",
        SimConfig::default().seed,
        r.summary
    );
}

#[test]
fn free_text_answers_are_recorded_and_graded_but_never_evidence() {
    let mut r = default_run();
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

/// The names in a directory.
fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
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
    assert_eq!(names(dir.path()), ["sim.rl"], "no temporary file is left");
    let before = std::fs::read(&path).unwrap();
    match simulate::create(&path, &cfg) {
        Err(Error::OutputExists(p)) => assert!(p.ends_with("sim.rl")),
        other => panic!("expected OutputExists, got {other:?}"),
    }
    assert_eq!(std::fs::read(&path).unwrap(), before, "left as it was");
    assert_eq!(names(dir.path()), ["sim.rl"]);
    // Nothing is created for a bad argument or a missing directory.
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
    }
    match simulate::create(&dir.path().join("no-such-dir").join("x.rl"), &cfg) {
        Err(Error::OutputDirMissing(d)) => assert!(d.ends_with("no-such-dir")),
        other => panic!("expected OutputDirMissing, got {other:?}"),
    }
    assert_eq!(names(dir.path()), ["sim.rl"]);
}

#[test]
fn a_failed_run_leaves_nothing_behind_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sim.rl");
    let cfg = SimConfig {
        days: 7,
        ..SimConfig::default()
    };
    let failed = simulate::create_with(&path, &cfg, |_| Err(Error::MissingMeta));
    assert!(matches!(failed, Err(Error::MissingMeta)));
    assert_eq!(names(dir.path()), Vec::<String>::new(), "nothing left");
    simulate::create(&path, &cfg).unwrap();
    assert_eq!(names(dir.path()), ["sim.rl"]);
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[test]
fn arguments_are_parsed_strictly_and_errors_name_the_flag() {
    let (cfg, out) = simulate::parse_args(&args(&[
        "--out",
        "x.rl",
        "--seed",
        "9",
        "--days",
        "10",
        "--timezone",
        "Asia/Kolkata",
    ]))
    .unwrap();
    assert_eq!(
        (cfg.seed, cfg.days, cfg.timezone.as_str(), out.to_str()),
        (9, 10, "Asia/Kolkata", Some("x.rl"))
    );
    let (cfg, _) = simulate::parse_args(&args(&["--out", "x.rl"])).unwrap();
    assert_eq!(cfg, SimConfig::default());
    let err = |a: &[&str]| simulate::parse_args(&args(a)).unwrap_err();
    assert_eq!(
        err(&["--out", "x", "--days", "abc"]),
        "--days: invalid number 'abc'"
    );
    assert_eq!(
        err(&["--out", "x", "--seed", "-1"]),
        "--seed: invalid number '-1'"
    );
    assert!(err(&["--out", "a", "--out", "b"]).contains("--out given more than once"));
    assert!(err(&["--seed", "1", "--seed", "2", "--out", "x"]).contains("--seed given more"));
    assert!(err(&["--out"]).contains("--out needs a value"));
    assert!(err(&["--days", "3"]).contains("--out PATH is required"));
    assert!(err(&["--out", "x", "--bogus", "1"]).contains("unknown argument `--bogus`"));
}

/// Checks that every answer's stored `day` follows the store's timezone, and returns how many
/// answers fall on a different local day than their UTC date.
fn days_follow_the_zone(tz: &str, days: u32) -> usize {
    let mut r = run(&SimConfig {
        days,
        timezone: tz.into(),
        ..SimConfig::default()
    });
    assert_eq!(schema::meta(&mut r.conn).unwrap().timezone, tz);
    let answers = queries::LIST_ANSWERS
        .run(&mut r.conn, Default::default())
        .unwrap();
    let (at, day) = (column(&answers, "answered_at"), column(&answers, "day"));
    assert!(at.len() > 20);
    let mut shifted = 0;
    for (at, day) in at.iter().zip(&day) {
        let at = &at[..19];
        let utc = format!("{}Z", at);
        assert_eq!(*day, time::local_day(&utc, tz).unwrap(), "{at} in {tz}");
        shifted += usize::from(*day != at[..10]);
    }
    shifted
}

#[test]
fn answer_days_follow_the_store_timezone_including_across_a_dst_change() {
    // Sessions start 08:00 to 20:00 UTC and run on: in Kolkata (+5:30) an answer after 18:30 UTC
    // is on the next local day; in New York some are on the previous one (UTC-4, then UTC-5
    // after 2026-11-01, inside the default 56 days).
    assert!(
        days_follow_the_zone("Asia/Kolkata", 28) > 0,
        "no answer crossed midnight"
    );
    let mut r = run(&SimConfig {
        days: 56,
        timezone: "America/New_York".into(),
        ..SimConfig::default()
    });
    let answers = queries::LIST_ANSWERS
        .run(&mut r.conn, Default::default())
        .unwrap();
    let (at, day) = (column(&answers, "answered_at"), column(&answers, "day"));
    assert!(
        at.iter().any(|a| a.as_str() >= "2026-11-01"),
        "answers after the DST change"
    );
    assert!(
        at.iter().any(|a| a.as_str() < "2026-11-01"),
        "answers before it"
    );
    for (at, day) in at.iter().zip(&day) {
        let utc = format!("{}Z", &at[..19]);
        assert_eq!(
            *day,
            time::local_day(&utc, "America/New_York").unwrap(),
            "{at}"
        );
    }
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
