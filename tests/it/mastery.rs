//! T2.2 and T2.3 acceptance: mastery ladder earned from Keystone-graded evidence, forgetting,
//! and spaced-repetition review intervals.

use super::common::{col, count};
use keystone::grade::{self, Choice, Key, NewQuestion};
use keystone::mastery::{
    self, COOLDOWN_HOURS, Decision, DueConcept, EvidenceAnswer, INITIAL_REVIEW_INTERVAL_DAYS,
    LadderReport, MASTERED_SCORE, MAX_REVIEW_INTERVAL_DAYS, MIN_DISTINCT_DAYS,
    MIN_DISTINCT_QUESTIONS, PRACTISING_SCORE, SPREAD_CAP_DAYS, Status, SubmittedWithMastery,
    Transition,
};
use keystone::queries::{self, params, s};
use keystone::relate::{Connection, Database, Value};
use keystone::schema::{self, StoreConfig};
use keystone::{Error, graph};

const NOW: &str = "2026-12-01T00:00:00Z";

struct Store {
    _dir: tempfile::TempDir,
    db: Database,
    conn: Connection,
}

fn store_with_tz(timezone: &str) -> Store {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        timezone: timezone.into(),
        ..Default::default()
    };
    let (db, _) = schema::open(dir.path().join("t.rl"), &config).unwrap();
    let mut conn = db.connect().unwrap();
    let concept = |id: &str| graph::NewConcept {
        id: id.into(),
        name: id.into(),
        description: "d".into(),
        ..Default::default()
    };
    graph::add_concepts(&mut conn, &[], &[concept("k"), concept("other")], NOW).unwrap();
    Store {
        _dir: dir,
        db,
        conn,
    }
}

fn store() -> Store {
    store_with_tz("UTC")
}

fn add_questions(conn: &mut Connection, concept: &str, ids: &[&str]) {
    for qid in ids {
        let q = NewQuestion {
            id: (*qid).into(),
            concept_id: concept.into(),
            prompt: format!("Prompt {qid}"),
            choices: vec![],
            key: Key::Numeric {
                value: 17.0,
                tolerance: 0.0,
            },
        };
        grade::create_question(conn, &q, NOW).unwrap();
    }
}

fn add_free_text(conn: &mut Connection, concept: &str, qid: &str) {
    let q = NewQuestion {
        id: qid.into(),
        concept_id: concept.into(),
        prompt: format!("Explain {qid}"),
        choices: vec![],
        key: Key::FreeText {
            rubric: "Mentions core idea".into(),
        },
    };
    grade::create_question(conn, &q, NOW).unwrap();
}

fn add_mcq(conn: &mut Connection, concept: &str, qid: &str) {
    let q = NewQuestion {
        id: qid.into(),
        concept_id: concept.into(),
        prompt: format!("Pick {qid}"),
        choices: vec![
            Choice {
                id: "a".into(),
                text: "Wrong".into(),
            },
            Choice {
                id: "b".into(),
                text: "Right".into(),
            },
        ],
        key: Key::Mcq { choice: "b".into() },
    };
    grade::create_question(conn, &q, NOW).unwrap();
}

fn submit_ok(
    conn: &mut Connection,
    qid: &str,
    aid: &str,
    at: &str,
    cid: &str,
) -> SubmittedWithMastery {
    mastery::submit_and_evaluate(conn, qid, aid, "17", at, cid).unwrap()
}

fn submit_wrong(
    conn: &mut Connection,
    qid: &str,
    aid: &str,
    at: &str,
    cid: &str,
) -> SubmittedWithMastery {
    mastery::submit_and_evaluate(conn, qid, aid, "99", at, cid).unwrap()
}

fn strs(v: &Value) -> Vec<String> {
    match v {
        Value::List(xs) => xs
            .iter()
            .map(|x| match x {
                Value::String(s) => s.to_string(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

fn concept_timestamps(
    conn: &mut Connection,
    id: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let r = queries::READ_CONCEPT
        .run(conn, params([("id", s(id))]))
        .unwrap();
    let ts = |name: &str| match col(&r, 0, name) {
        Value::Null => None,
        v => Some(v.to_display_string()),
    };
    (ts("last_correct_at"), ts("mastered_at"), ts("slipped_at"))
}

fn ev(id: &str, q: &str, correct: bool, at: &str, day: &str) -> EvidenceAnswer {
    EvidenceAnswer {
        id: id.into(),
        question_id: q.into(),
        correct,
        answered_at: at.into(),
        day: day.into(),
    }
}

// 1. Status parsing & constants ------------------------------------------------------------------

#[test]
fn status_round_trip_and_constants() {
    assert_eq!(PRACTISING_SCORE, 3);
    assert_eq!(MASTERED_SCORE, 8);
    assert_eq!(MIN_DISTINCT_QUESTIONS, 2);
    assert_eq!(MIN_DISTINCT_DAYS, 3);
    assert_eq!(SPREAD_CAP_DAYS, 14);
    assert_eq!(COOLDOWN_HOURS, 48);
    assert_eq!(INITIAL_REVIEW_INTERVAL_DAYS, 3);
    assert_eq!(MAX_REVIEW_INTERVAL_DAYS, 36_500);

    for (status, name) in [
        (Status::NotStarted, "not_started"),
        (Status::Seen, "seen"),
        (Status::Practising, "practising"),
        (Status::Mastered, "mastered"),
        (Status::Slipped, "slipped"),
        (Status::Due, "due"),
    ] {
        assert_eq!(status.as_str(), name);
        assert_eq!(Status::parse(name).unwrap(), status);
    }
    assert!(matches!(
        Status::parse("Mastered"),
        Err(Error::BadValue {
            field: "status",
            ..
        })
    ));
    assert!(matches!(
        Status::parse(""),
        Err(Error::BadValue {
            field: "status",
            ..
        })
    ));
}

// 2. Table-driven pure `decide` tests: gates, score bands, rational spread, cooldown, rungs ----

#[test]
fn table_driven_gates_score_bands_and_transitions() {
    // Baseline 4-day, 2-question history (score 8, spread 100% since subject starts at Day 1).
    let day1 = "2026-12-01T09:00:00Z";
    let day2 = "2026-12-02T09:00:00Z";
    let day3 = "2026-12-03T09:00:00Z";
    let day4 = "2026-12-04T09:00:00Z";

    // (name, status, trigger_id, evidence, prior_slips, subject_start, hist_cu, slipped_at, want_next, want_trans, want_score, want_gates, want_spread, want_cooldown)
    #[allow(clippy::type_complexity)]
    let cases: Vec<(
        &str,
        Status,
        &str,
        Vec<EvidenceAnswer>,
        i64,
        Option<&str>,
        Option<&str>,
        Option<&str>,
        Status,
        bool,
        i64,
        bool,
        bool,
        bool,
    )> = vec![
        (
            "not_started wrong stays not_started",
            Status::NotStarted,
            "a1",
            vec![ev("a1", "q1", false, day1, "2026-12-01")],
            0,
            Some(day1),
            None,
            None,
            Status::NotStarted,
            false,
            0,
            false,
            false,
            false,
        ),
        (
            "not_started first correct caps at seen even with score 3",
            Status::NotStarted,
            "a1",
            vec![ev("a1", "q1", true, day1, "2026-12-01")],
            0,
            Some(day1),
            None,
            None,
            Status::Seen,
            true,
            3,
            false,
            false,
            false,
        ),
        (
            "seen wrong stays seen",
            Status::Seen,
            "a2",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", false, day2, "2026-12-02"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Seen,
            false,
            3,
            false,
            false,
            false,
        ),
        (
            "seen correct score 8 with gates met caps at practising (+1 rung)",
            Status::Seen,
            "a5",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
                ev("a3", "q2", true, day3, "2026-12-03"),
                ev("a5", "q2", true, day4, "2026-12-04"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Practising,
            true,
            8,
            true,
            true,
            false,
        ),
        (
            "seen blocked from practising at score 1 (2 days, 1 question, 1 prior slip)",
            Status::Seen,
            "a2",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
            ],
            1,
            Some(day1),
            None,
            None,
            Status::Seen,
            false,
            1, // 2*1 + 1*2 - 1*3 = 1
            false,
            true,
            false,
        ),
        (
            "seen blocked from practising at score 2 (1 day, 2 questions, 1 prior slip)",
            Status::Seen,
            "a2",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q2", true, "2026-12-01T10:00:00Z", "2026-12-01"),
            ],
            1,
            Some(day1),
            None,
            None,
            Status::Seen,
            false,
            2, // 1*1 + 2*2 - 1*3 = 2
            false,
            true,
            false,
        ),
        (
            "seen correct score 3 (1 day, 1 question, 0 slips) promotes to practising",
            Status::Seen,
            "a2",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, "2026-12-01T10:00:00Z", "2026-12-01"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Practising,
            true,
            3, // 1*1 + 1*2 = 3
            false,
            true,
            false,
        ),
        (
            "seen correct score 3 (2 days, 2 questions, 1 prior slip) promotes to practising",
            Status::Seen,
            "a2",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q2", true, day2, "2026-12-02"),
            ],
            1,
            Some(day1),
            None,
            None,
            Status::Practising,
            true,
            3, // 2*1 + 2*2 - 1*3 = 3
            false,
            true,
            false,
        ),
        (
            "seen blocked from practising when prior slip reduces score below 3",
            Status::Seen,
            "a1",
            vec![ev("a1", "q1", true, day1, "2026-12-01")],
            1,
            Some(day1),
            None,
            None,
            Status::Seen,
            false,
            0,
            false,
            false,
            false,
        ),
        (
            "practising score 7 (3 days, 2 questions) stays practising",
            Status::Practising,
            "a3",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
                ev("a3", "q2", true, day3, "2026-12-03"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Practising,
            false,
            7,
            true,
            true,
            false,
        ),
        (
            "practising score 8 (6 days, 1 question) blocked by min_distinct_questions",
            Status::Practising,
            "a6",
            vec![
                ev("a1", "q1", true, "2026-12-01T09:00:00Z", "2026-12-01"),
                ev("a2", "q1", true, "2026-12-02T09:00:00Z", "2026-12-02"),
                ev("a3", "q1", true, "2026-12-03T09:00:00Z", "2026-12-03"),
                ev("a4", "q1", true, "2026-12-04T09:00:00Z", "2026-12-04"),
                ev("a5", "q1", true, "2026-12-05T09:00:00Z", "2026-12-05"),
                ev("a6", "q1", true, "2026-12-06T09:00:00Z", "2026-12-06"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Practising,
            false,
            8,
            false,
            true,
            false,
        ),
        (
            "practising score 8 (2 days, 3 questions) blocked by min_distinct_days",
            Status::Practising,
            "a3",
            vec![
                ev("a1", "q1", true, "2026-12-01T09:00:00Z", "2026-12-01"),
                ev("a2", "q2", true, "2026-12-01T10:00:00Z", "2026-12-01"),
                ev("a3", "q3", true, "2026-12-02T09:00:00Z", "2026-12-02"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Practising,
            false,
            8,
            false,
            true,
            false,
        ),
        (
            "practising score 9 (3 days, 3 questions) blocked by spread_met when subject started much earlier",
            Status::Practising,
            "a3",
            vec![
                ev("a1", "q1", true, "2026-12-10T09:00:00Z", "2026-12-10"),
                ev("a2", "q2", true, "2026-12-11T09:00:00Z", "2026-12-11"),
                ev("a3", "q3", true, "2026-12-12T09:00:00Z", "2026-12-12"),
            ],
            0,
            // subject started 11 days before Dec 12 -> 30% of 11 days = 3.3 days > 2 days span
            Some("2026-12-01T09:00:00Z"),
            None,
            None,
            Status::Practising,
            false,
            9,
            false,
            false,
            false,
        ),
        (
            "practising reaches mastered when score == 8 and all gates met",
            Status::Practising,
            "a4",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
                ev("a3", "q2", true, day3, "2026-12-03"),
                ev("a4", "q2", true, day4, "2026-12-04"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Mastered,
            true,
            8,
            true,
            true,
            false,
        ),
        (
            "practising blocked from mastered while in cooldown",
            Status::Practising,
            "a4",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
                ev("a3", "q2", true, day3, "2026-12-03"),
                ev("a4", "q2", true, day4, "2026-12-04"),
            ],
            0,
            Some(day1),
            Some("2026-12-04T09:00:01Z"),
            None,
            Status::Practising,
            false,
            8,
            true,
            true,
            true,
        ),
        (
            "mastered wrong slips and includes new slip in score",
            Status::Mastered,
            "a5",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
                ev("a3", "q2", true, day3, "2026-12-03"),
                ev("a4", "q2", true, day4, "2026-12-04"),
                ev("a5", "q1", false, "2026-12-05T09:00:00Z", "2026-12-05"),
            ],
            0,
            Some(day1),
            None,
            None,
            Status::Slipped,
            true,
            5, // 4*1 + 2*2 - 1*3 = 5
            true,
            true,
            true,
        ),
        (
            "due wrong slips and includes new slip in score",
            Status::Due,
            "a5",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
                ev("a3", "q2", true, day3, "2026-12-03"),
                ev("a4", "q2", true, day4, "2026-12-04"),
                ev("a5", "q1", false, "2026-12-05T09:00:00Z", "2026-12-05"),
            ],
            1,
            Some(day1),
            None,
            None,
            Status::Slipped,
            true,
            2, // 4*1 + 2*2 - 2*3 = 2
            true,
            true,
            true,
        ),
        (
            "due correct with score < 8 stays due",
            Status::Due,
            "a4",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q1", true, day2, "2026-12-02"),
                ev("a3", "q2", true, day3, "2026-12-03"),
                ev("a4", "q2", true, day4, "2026-12-04"),
            ],
            1,
            Some(day1),
            None,
            None,
            Status::Due,
            false,
            5, // 8 - 3 = 5 < 8
            true,
            true,
            false,
        ),
        (
            "due correct at exact cooldown expiry recovers to mastered",
            Status::Due,
            "a5",
            vec![
                ev("a1", "q1", true, day1, "2026-12-01"),
                ev("a2", "q2", true, day2, "2026-12-02"),
                ev("a3", "q3", true, day3, "2026-12-03"),
                ev("a4", "q3", true, day4, "2026-12-04"),
                ev("a5", "q1", true, "2026-12-06T09:00:00Z", "2026-12-06"),
            ],
            1, // 5 days + 3 q*2 - 1*3 = 8
            Some(day1),
            Some("2026-12-06T09:00:00Z"),
            Some("2026-12-04T09:00:00Z"),
            Status::Mastered,
            true,
            8,
            true,
            true,
            false,
        ),
        (
            "slipped after cooldown with gates met and score 7 stays slipped",
            Status::Slipped,
            "a6",
            vec![
                ev("a1", "q1", true, "2026-12-01T09:00:00Z", "2026-12-01"),
                ev("a2", "q2", true, "2026-12-02T09:00:00Z", "2026-12-02"),
                ev("a3", "q1", true, "2026-12-03T09:00:00Z", "2026-12-03"),
                ev("a4", "q2", true, "2026-12-04T09:00:00Z", "2026-12-04"),
                ev("a5", "q1", true, "2026-12-05T09:00:00Z", "2026-12-05"),
                ev("a6", "q2", true, "2026-12-06T09:00:00Z", "2026-12-06"),
            ],
            1, // 6 days + 2 questions*2 - 1*3 = 7
            Some(day1),
            Some("2026-12-05T09:00:00Z"),
            Some("2026-12-03T09:00:00Z"),
            Status::Slipped,
            false,
            7,
            true,
            true,
            false,
        ),
        (
            "slipped after cooldown with gates met and score 8 promotes to mastered",
            Status::Slipped,
            "a7",
            vec![
                ev("a1", "q1", true, "2026-12-01T09:00:00Z", "2026-12-01"),
                ev("a2", "q2", true, "2026-12-02T09:00:00Z", "2026-12-02"),
                ev("a3", "q1", true, "2026-12-03T09:00:00Z", "2026-12-03"),
                ev("a4", "q2", true, "2026-12-04T09:00:00Z", "2026-12-04"),
                ev("a5", "q1", true, "2026-12-05T09:00:00Z", "2026-12-05"),
                ev("a6", "q2", true, "2026-12-06T09:00:00Z", "2026-12-06"),
                ev("a7", "q1", true, "2026-12-07T09:00:00Z", "2026-12-07"),
            ],
            1, // 7 days + 2 questions*2 - 1*3 = 8
            Some(day1),
            Some("2026-12-05T09:00:00Z"),
            Some("2026-12-03T09:00:00Z"),
            Status::Mastered,
            true,
            8,
            true,
            true,
            false,
        ),
    ];

    for (
        name,
        status,
        trigger_id,
        evidence,
        prior_slips,
        subject_start,
        hist_cu,
        slipped_at,
        want_next,
        want_trans,
        want_score,
        want_gates,
        want_spread,
        want_cooldown,
    ) in cases
    {
        let d: Decision = mastery::decide(
            "k",
            status,
            trigger_id,
            &evidence,
            prior_slips,
            subject_start,
            hist_cu,
            slipped_at,
            INITIAL_REVIEW_INTERVAL_DAYS,
            None,
            None,
        )
        .unwrap();
        assert_eq!(d.next_status, want_next, "{name}: next_status");
        assert_eq!(d.report.status, want_next, "{name}: report.status");
        assert_eq!(d.transition.is_some(), want_trans, "{name}: transition");
        assert_eq!(d.report.score, want_score, "{name}: score");
        assert_eq!(d.report.gates_met, want_gates, "{name}: gates_met");
        assert_eq!(d.report.spread_met, want_spread, "{name}: spread_met");
        assert_eq!(d.report.in_cooldown, want_cooldown, "{name}: in_cooldown");
    }
}

#[test]
fn spread_gate_exact_rational_boundaries_and_14_day_cap() {
    // 1. concept_span_secs == 0 is always false, even if subject_span_secs == 0.
    let d0 = mastery::decide(
        "k",
        Status::Practising,
        "a3",
        &[
            ev("a1", "q1", true, "2026-12-01T09:00:00Z", "2026-12-01"),
            ev("a2", "q2", true, "2026-12-01T09:00:00Z", "2026-12-02"),
            ev("a3", "q3", true, "2026-12-01T09:00:00Z", "2026-12-03"),
        ],
        0,
        Some("2026-12-01T09:00:00Z"),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        None,
        None,
    )
    .unwrap();
    assert_eq!(d0.report.concept_span_secs, 0);
    assert_eq!(d0.report.subject_span_secs, 0);
    assert!(!d0.report.spread_met);
    assert!(!d0.report.gates_met);
    assert_eq!(d0.next_status, Status::Practising);

    // 2. Exact 3/10 rational boundary: subject_span = 10s, concept_span = 3s passes; 2s fails.
    // Also check subject_span = 1001s, concept_span = 300s fails (3000 < 3003) while 301s passes.
    let pass_exact = mastery::decide(
        "k",
        Status::Practising,
        "a3",
        &[
            ev("a1", "q1", true, "2026-12-01T00:00:07Z", "2026-12-01"),
            ev("a2", "q2", true, "2026-12-01T00:00:08Z", "2026-12-02"),
            ev("a3", "q3", true, "2026-12-01T00:00:10Z", "2026-12-03"),
        ],
        0,
        Some("2026-12-01T00:00:00Z"),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        None,
        None,
    )
    .unwrap();
    assert_eq!(pass_exact.report.concept_span_secs, 3);
    assert_eq!(pass_exact.report.subject_span_secs, 10);
    assert_eq!(pass_exact.report.required_span_secs, 3);
    assert!(pass_exact.report.spread_met);
    assert_eq!(pass_exact.next_status, Status::Mastered);

    let fail_by_one = mastery::decide(
        "k",
        Status::Practising,
        "a3",
        &[
            ev("a1", "q1", true, "2026-12-01T00:11:41Z", "2026-12-01"),
            ev("a2", "q2", true, "2026-12-01T00:13:00Z", "2026-12-02"),
            ev("a3", "q3", true, "2026-12-01T00:16:41Z", "2026-12-03"),
        ],
        0,
        Some("2026-12-01T00:00:00Z"),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        None,
        None,
    )
    .unwrap();
    assert_eq!(fail_by_one.report.subject_span_secs, 1001);
    assert_eq!(fail_by_one.report.concept_span_secs, 300);
    assert_eq!(fail_by_one.report.required_span_secs, 301);
    assert!(!fail_by_one.report.spread_met);
    assert_eq!(fail_by_one.next_status, Status::Practising);

    // 3. 14-day cap (1_209_600 s): when subject_span is 100 days, 14d - 1s fails, 14d passes.
    let cap_fail = mastery::decide(
        "k",
        Status::Practising,
        "a3",
        &[
            ev("a1", "q1", true, "2026-11-01T00:00:01Z", "2026-11-01"),
            ev("a2", "q2", true, "2026-11-08T00:00:00Z", "2026-11-08"),
            ev("a3", "q3", true, "2026-11-15T00:00:00Z", "2026-11-15"),
        ],
        0,
        Some("2026-08-01T00:00:00Z"),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        None,
        None,
    )
    .unwrap();
    assert_eq!(cap_fail.report.concept_span_secs, 14 * 86_400 - 1);
    assert_eq!(cap_fail.report.required_span_secs, 14 * 86_400);
    assert!(!cap_fail.report.spread_met);

    let cap_pass = mastery::decide(
        "k",
        Status::Practising,
        "a3",
        &[
            ev("a1", "q1", true, "2026-11-01T00:00:00Z", "2026-11-01"),
            ev("a2", "q2", true, "2026-11-08T00:00:00Z", "2026-11-08"),
            ev("a3", "q3", true, "2026-11-15T00:00:00Z", "2026-11-15"),
        ],
        0,
        Some("2026-08-01T00:00:00Z"),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        None,
        None,
    )
    .unwrap();
    assert_eq!(cap_pass.report.concept_span_secs, 14 * 86_400);
    assert_eq!(cap_pass.report.required_span_secs, 14 * 86_400);
    assert!(cap_pass.report.spread_met);
    assert_eq!(cap_pass.next_status, Status::Mastered);
}

// 3. End-to-end store tests: full progression, evidence links, timestamps, wrong answers --------

#[test]
fn full_ladder_progression_links_evidence_and_sets_timestamps() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);

    // Fresh store: evaluate_concept works with 0 answers.
    let r0 = mastery::evaluate_concept(&mut st.conn, "k", NOW).unwrap();
    assert_eq!(
        r0,
        LadderReport {
            concept_id: "k".into(),
            status: Status::NotStarted,
            score: 0,
            distinct_questions: 0,
            distinct_days: 0,
            slips: 0,
            concept_span_secs: 0,
            subject_span_secs: 0,
            required_span_secs: 0,
            spread_met: false,
            gates_met: false,
            cooldown_until: None,
            in_cooldown: false,
            review_interval_days: INITIAL_REVIEW_INTERVAL_DAYS,
            due_at: None,
        }
    );

    // Wrong answer on NotStarted: stays NotStarted, no timestamps, no MasteryChange.
    let w1 = submit_wrong(&mut st.conn, "q1", "a0", "2026-12-01T08:00:00Z", "m0");
    assert_eq!(w1.submitted.correct, Some(false));
    let ev0 = w1.evaluation.unwrap();
    assert_eq!(ev0.report.status, Status::NotStarted);
    assert_eq!(ev0.report.distinct_questions, 0);
    assert_eq!(ev0.report.distinct_days, 0);
    assert_eq!(ev0.report.concept_span_secs, 0);
    assert!(ev0.transition.is_none());
    assert_eq!(concept_timestamps(&mut st.conn, "k"), (None, None, None));

    // Day 1: 1st correct -> NotStarted -> Seen (capped at +1 rung even though score = 3).
    let s1 = submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
    let e1 = s1.evaluation.unwrap();
    assert_eq!(e1.report.status, Status::Seen);
    assert_eq!(e1.report.score, 3);
    assert_eq!(e1.report.distinct_questions, 1);
    assert_eq!(e1.report.distinct_days, 1);
    assert_eq!(e1.report.concept_span_secs, 0);
    assert_eq!(e1.report.due_at, None);
    let t1 = e1.transition.unwrap();
    assert_eq!(t1.from, Status::NotStarted);
    assert_eq!(t1.to, Status::Seen);
    assert_eq!(t1.evidence, vec!["a1"]);
    assert_eq!(t1.linked, 1);
    assert_eq!(t1.cooldown_until, None);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-01T09:00:00Z".into()), None, None)
    );
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-01T09:00:00Z")
            .unwrap()
            .due_at,
        None
    );

    // Wrong answer on Seen: stays Seen, last_correct_at preserved, metrics unchanged, due_at None.
    let w2 = submit_wrong(&mut st.conn, "q1", "a1w", "2026-12-01T10:00:00Z", "m1w");
    let ev_w2 = w2.evaluation.unwrap();
    assert!(ev_w2.transition.is_none());
    assert_eq!(ev_w2.report.due_at, None);
    assert_eq!(ev_w2.report.distinct_questions, 1);
    assert_eq!(ev_w2.report.distinct_days, 1);
    assert_eq!(ev_w2.report.concept_span_secs, 0);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-01T09:00:00Z".into()), None, None)
    );

    // Day 2: 2nd correct -> Seen -> Practising (due_at remains None with non-null last_correct_at).
    let s2 = submit_ok(&mut st.conn, "q1", "a2", "2026-12-02T09:00:00Z", "m2");
    let e2 = s2.evaluation.unwrap();
    assert_eq!(e2.report.status, Status::Practising);
    assert_eq!(e2.report.score, 4); // 2 days + 1 q*2 = 4
    assert_eq!(e2.report.distinct_questions, 1);
    assert_eq!(e2.report.distinct_days, 2);
    assert_eq!(e2.report.concept_span_secs, 86_400);
    assert_eq!(e2.report.due_at, None);
    let t2 = e2.transition.unwrap();
    assert_eq!(t2.from, Status::Seen);
    assert_eq!(t2.to, Status::Practising);
    assert_eq!(t2.evidence, vec!["a1", "a2"]); // only correct answers
    assert_eq!(t2.linked, 2);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-02T09:00:00Z".into()), None, None)
    );
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-02T09:00:00Z")
            .unwrap()
            .due_at,
        None
    );

    // Wrong answers on Practising (including on a NEW question q3 and LATER day Dec 3):
    // must NOT increase distinct_questions, distinct_days, or concept_span_secs!
    let w3 = submit_wrong(&mut st.conn, "q2", "a2w", "2026-12-02T11:00:00Z", "m2w");
    let ev_w3 = w3.evaluation.unwrap();
    assert_eq!(ev_w3.report.status, Status::Practising);
    assert_eq!(ev_w3.report.distinct_questions, 1);
    assert_eq!(ev_w3.report.distinct_days, 2);
    assert_eq!(ev_w3.report.concept_span_secs, 86_400);
    assert_eq!(ev_w3.report.score, 4);
    let w3_new_day = submit_wrong(&mut st.conn, "q3", "a3w", "2026-12-03T08:00:00Z", "m3w");
    let ev_w3_new = w3_new_day.evaluation.unwrap();
    assert_eq!(ev_w3_new.report.status, Status::Practising);
    assert!(ev_w3_new.transition.is_none());
    assert_eq!(ev_w3_new.report.distinct_questions, 1);
    assert_eq!(ev_w3_new.report.distinct_days, 2);
    assert_eq!(ev_w3_new.report.concept_span_secs, 86_400);
    assert_eq!(ev_w3_new.report.score, 4);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-02T09:00:00Z".into()), None, None)
    );

    // Day 3: q2 correct -> score = 3 + 4 = 7 (< 8) -> stays Practising, updates last_correct_at.
    let s3 = submit_ok(&mut st.conn, "q2", "a3", "2026-12-03T09:00:00Z", "m3");
    let e3 = s3.evaluation.unwrap();
    assert_eq!(e3.report.status, Status::Practising);
    assert_eq!(e3.report.score, 7);
    assert!(e3.report.gates_met);
    assert_eq!(e3.report.due_at, None);
    assert!(e3.transition.is_none());
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-03T09:00:00Z".into()), None, None)
    );

    // Day 4: q2 correct -> score = 4 + 4 = 8 -> Practising -> Mastered!
    let s4 = submit_ok(&mut st.conn, "q2", "a4", "2026-12-04T09:00:00Z", "m4");
    let e4 = s4.evaluation.unwrap();
    assert_eq!(e4.report.status, Status::Mastered);
    assert_eq!(e4.report.score, 8);
    let t4 = e4.transition.unwrap();
    assert_eq!(t4.from, Status::Practising);
    assert_eq!(t4.to, Status::Mastered);
    assert_eq!(t4.evidence, vec!["a1", "a2", "a3", "a4"]);
    assert_eq!(t4.linked, 4);
    assert_eq!(t4.cooldown_until, None);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (
            Some("2026-12-04T09:00:00Z".into()),
            Some("2026-12-04T09:00:00Z".into()),
            None
        )
    );

    // Day 5: correct while Mastered -> stays Mastered, updates last_correct_at only!
    let s5 = submit_ok(&mut st.conn, "q3", "a5", "2026-12-05T09:00:00Z", "m5");
    let e5 = s5.evaluation.unwrap();
    assert_eq!(e5.report.status, Status::Mastered);
    assert!(e5.transition.is_none());
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (
            Some("2026-12-05T09:00:00Z".into()),
            Some("2026-12-04T09:00:00Z".into()),
            None
        )
    );

    // Check CONCEPT_HISTORY and :EVIDENCE links directly.
    let h = queries::CONCEPT_HISTORY
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    assert_eq!(h.rows.len(), 3);
    assert_eq!(col(&h, 0, "to"), &s("seen"));
    assert_eq!(col(&h, 1, "to"), &s("practising"));
    assert_eq!(col(&h, 2, "to"), &s("mastered"));
    assert_eq!(col(&h, 2, "score"), &Value::Int(8));
    assert_eq!(col(&h, 2, "distinct_questions"), &Value::Int(2));
    assert_eq!(col(&h, 2, "distinct_days"), &Value::Int(4));
    assert_eq!(col(&h, 2, "spread_met"), &Value::Bool(true));
    assert_eq!(col(&h, 2, "cooldown_until"), &Value::Null);
    let mut ev_m4 = strs(col(&h, 2, "evidence"));
    ev_m4.sort();
    assert_eq!(ev_m4, vec!["a1", "a2", "a3", "a4"]);
}

// 4. Free-text exclusion ------------------------------------------------------------------------

#[test]
fn free_text_answers_never_count_promote_or_slip() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);
    add_free_text(&mut st.conn, "k", "qft");
    add_mcq(&mut st.conn, "other", "qother");

    // 1. submit_and_evaluate on free_text skips mastery completely.
    let ft1 = mastery::submit_and_evaluate(
        &mut st.conn,
        "qft",
        "aft1",
        "Some explanation",
        "2026-12-01T08:00:00Z",
        "mft1",
    )
    .unwrap();
    assert!(ft1.evaluation.is_none());
    grade::grade_free_text(&mut st.conn, "aft1", true, "2026-12-01T08:05:00Z").unwrap();

    // Direct evaluate_after_answer on a free_text answer returns transition: None.
    let eval_ft = mastery::evaluate_after_answer(&mut st.conn, "k", "aft1", "mft1b").unwrap();
    assert!(eval_ft.transition.is_none());
    assert_eq!(eval_ft.report.status, Status::NotStarted);
    assert_eq!(eval_ft.report.score, 0);
    assert_eq!(concept_timestamps(&mut st.conn, "k"), (None, None, None));

    // Answer to another concept is also a no-op for `k`.
    let a_other = grade::submit_answer(&mut st.conn, "qother", "ao", "b", NOW).unwrap();
    let eval_other = mastery::evaluate_after_answer(&mut st.conn, "k", &a_other.id, "mo").unwrap();
    assert!(eval_other.transition.is_none());

    // Reach Mastered via Keystone-graded answers across 3 days and 3 questions (score = 9).
    // Note: subject_start is 2026-12-01T08:00:00Z (aft1!), so span from 10:00Z on Dec 1 to Dec 3
    // is 48h out of 50h = 96% >= 30%.
    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T10:00:00Z", "m1");
    submit_ok(&mut st.conn, "q2", "a2", "2026-12-02T10:00:00Z", "m2");
    let s3 = submit_ok(&mut st.conn, "q3", "a3", "2026-12-03T10:00:00Z", "m3");
    assert_eq!(s3.evaluation.unwrap().report.status, Status::Mastered);

    // Wrong free-text answer while Mastered NEVER triggers a slip!
    let ft2 = mastery::submit_and_evaluate(
        &mut st.conn,
        "qft",
        "aft2",
        "Completely wrong",
        "2026-12-04T10:00:00Z",
        "mft2",
    )
    .unwrap();
    assert!(ft2.evaluation.is_none());
    grade::grade_free_text(&mut st.conn, "aft2", false, "2026-12-04T10:05:00Z").unwrap();
    let eval_ft2 = mastery::evaluate_after_answer(&mut st.conn, "k", "aft2", "mft2b").unwrap();
    assert!(eval_ft2.transition.is_none());
    assert_eq!(eval_ft2.report.status, Status::Mastered);
    assert_eq!(eval_ft2.report.slips, 0);
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (:MasteryChange)-[:EVIDENCE]->(a:Answer) WHERE a.grader = 'model' RETURN count(a)"
        ),
        0
    );
}

// 5. Timezone-aware distinct days via stored Answer.day -----------------------------------------

#[test]
fn distinct_days_uses_stored_local_answer_day_not_utc_date() {
    // Asia/Kolkata is UTC+05:30: 18:29:59Z is Dec 1, 18:30:00Z is Dec 2!
    let mut st = store_with_tz("Asia/Kolkata");
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);

    // 18:29:59Z on Dec 1 -> local day 2026-12-01.
    let s1 = submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T18:29:59Z", "m1");
    assert_eq!(s1.submitted.day, "2026-12-01");
    assert_eq!(s1.evaluation.unwrap().report.distinct_days, 1);

    // 18:30:00Z on Dec 1 (1 second later, SAME UTC date) -> local day 2026-12-02!
    let s2 = submit_ok(&mut st.conn, "q2", "a2", "2026-12-01T18:30:00Z", "m2");
    assert_eq!(s2.submitted.day, "2026-12-02");
    let e2 = s2.evaluation.unwrap();
    assert_eq!(e2.report.distinct_days, 2);
    assert_eq!(e2.report.status, Status::Practising);

    // 18:30:00Z on Dec 2 (Dec 3 in Kolkata) -> local day 2026-12-03 -> 3 distinct local days!
    // Score = 3*1 + 3*2 = 9, span = 86_401 s out of 86_401 s (100% >= 30%) -> Mastered!
    let s3 = submit_ok(&mut st.conn, "q3", "a3", "2026-12-02T18:30:00Z", "m3");
    assert_eq!(s3.submitted.day, "2026-12-03");
    let e3 = s3.evaluation.unwrap();
    assert_eq!(e3.report.distinct_days, 3);
    assert_eq!(e3.report.status, Status::Mastered);

    // America/New_York (UTC-05:00 in December): 04:59:59Z on Dec 1 is 2026-11-30 locally.
    let mut ny = store_with_tz("America/New_York");
    add_questions(&mut ny.conn, "k", &["q1", "q2"]);
    let n1 = submit_ok(&mut ny.conn, "q1", "a1", "2026-12-01T04:59:59Z", "m1");
    assert_eq!(n1.submitted.day, "2026-11-30");
    let n2 = submit_ok(&mut ny.conn, "q2", "a2", "2026-12-01T05:00:00Z", "m2");
    assert_eq!(n2.submitted.day, "2026-12-01");
    assert_eq!(n2.evaluation.unwrap().report.distinct_days, 2);
}

// 6. Slips, exact 48h cooldown boundary, cooldown extension, and Due -> Slipped -----------------

#[test]
fn slip_cooldown_boundaries_and_extension_on_repeated_wrong_answers() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);

    // Reach Mastered with plenty of score (4 days, 3 questions -> score = 4 + 6 = 10; even after
    // 1 slip, score = 10 - 3 = 7 -> needs 1 more day/question, or 5 days -> score = 11 - 3 = 8).
    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
    submit_ok(&mut st.conn, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
    submit_ok(&mut st.conn, "q3", "a3", "2026-12-03T09:00:00Z", "m3"); // Mastered (score 9)
    submit_ok(&mut st.conn, "q1", "a4", "2026-12-04T09:00:00Z", "m4"); // Mastered (score 10)
    submit_ok(&mut st.conn, "q1", "a5", "2026-12-05T09:00:00Z", "m5"); // Mastered (score 11)

    // Slip at 2026-12-06T10:00:00Z -> cooldown_until = 2026-12-08T10:00:00Z, score = 11 - 3 = 8!
    let slip = submit_wrong(&mut st.conn, "q1", "a6", "2026-12-06T10:00:00Z", "m6");
    let ev_slip = slip.evaluation.unwrap();
    assert_eq!(ev_slip.report.status, Status::Slipped);
    assert_eq!(ev_slip.report.slips, 1);
    assert_eq!(ev_slip.report.score, 8);
    assert!(ev_slip.report.in_cooldown);
    assert_eq!(
        ev_slip.report.cooldown_until.as_deref(),
        Some("2026-12-08T10:00:00Z")
    );
    let t_slip = ev_slip.transition.unwrap();
    assert_eq!(t_slip.from, Status::Mastered);
    assert_eq!(t_slip.to, Status::Slipped);
    assert_eq!(t_slip.evidence, vec!["a6"]);
    assert_eq!(t_slip.linked, 1);
    assert_eq!(t_slip.score, 8);
    assert_eq!(
        t_slip.cooldown_until.as_deref(),
        Some("2026-12-08T10:00:00Z")
    );
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (
            Some("2026-12-05T09:00:00Z".into()),
            Some("2026-12-03T09:00:00Z".into()),
            Some("2026-12-06T10:00:00Z".into())
        )
    );

    // At 47h59m59s (2026-12-08T09:59:59Z), read-only evaluate_concept shows still in cooldown.
    let rep_before = mastery::evaluate_concept(&mut st.conn, "k", "2026-12-08T09:59:59Z").unwrap();
    assert!(rep_before.in_cooldown);
    // At exact 48h00m00s (2026-12-08T10:00:00Z), cooldown would be expired.
    let rep_exact = mastery::evaluate_concept(&mut st.conn, "k", "2026-12-08T10:00:00Z").unwrap();
    assert!(!rep_exact.in_cooldown);

    // Correct answer at 47h59m59s: blocked by cooldown! Updates last_correct_at, stays Slipped.
    let c1 = submit_ok(&mut st.conn, "q2", "a7", "2026-12-08T09:59:59Z", "m7");
    let ev_c1 = c1.evaluation.unwrap();
    assert_eq!(ev_c1.report.status, Status::Slipped);
    assert!(ev_c1.report.in_cooldown);
    assert!(ev_c1.transition.is_none());
    assert_eq!(
        concept_timestamps(&mut st.conn, "k").0.as_deref(),
        Some("2026-12-08T09:59:59Z")
    );

    // Another wrong answer at 2026-12-08T12:00:00Z while Slipped:
    // NO MasteryChange written, slips remains 1, slipped_at extends to 2026-12-08T12:00:00Z
    // -> effective cooldown extends to 2026-12-10T12:00:00Z!
    let w_ext = submit_wrong(&mut st.conn, "q1", "a8", "2026-12-08T12:00:00Z", "m8");
    let ev_ext = w_ext.evaluation.unwrap();
    assert_eq!(ev_ext.report.status, Status::Slipped);
    assert_eq!(ev_ext.report.slips, 1);
    assert!(ev_ext.transition.is_none());
    assert_eq!(
        ev_ext.report.cooldown_until.as_deref(),
        Some("2026-12-10T12:00:00Z")
    );
    assert_eq!(
        concept_timestamps(&mut st.conn, "k").2.as_deref(),
        Some("2026-12-08T12:00:00Z")
    );

    // At 2026-12-10T11:59:59Z (47h59m59s after latest wrong answer): still in cooldown!
    let c2 = submit_ok(&mut st.conn, "q2", "a9", "2026-12-10T11:59:59Z", "m9");
    let ev_c2 = c2.evaluation.unwrap();
    assert_eq!(ev_c2.report.status, Status::Slipped);
    assert!(ev_c2.report.in_cooldown);
    assert!(ev_c2.transition.is_none());

    // At exact 2026-12-10T12:00:00Z (48h00m00s after latest wrong answer): recovers to Mastered!
    let c3 = submit_ok(&mut st.conn, "q3", "a10", "2026-12-10T12:00:00Z", "m10");
    let ev_c3 = c3.evaluation.unwrap();
    assert_eq!(ev_c3.report.status, Status::Mastered);
    assert!(!ev_c3.report.in_cooldown);
    let t_rec = ev_c3.transition.unwrap();
    assert_eq!(t_rec.from, Status::Slipped);
    assert_eq!(t_rec.to, Status::Mastered);
    assert_eq!(t_rec.cooldown_until, None);
    // Links all correct Keystone answers (excluding wrong a6 and a8).
    assert_eq!(
        t_rec.evidence,
        vec!["a1", "a2", "a3", "a4", "a5", "a7", "a9", "a10"]
    );
    assert_eq!(t_rec.linked, 8);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (
            Some("2026-12-10T12:00:00Z".into()),
            Some("2026-12-10T12:00:00Z".into()),
            Some("2026-12-08T12:00:00Z".into())
        )
    );

    // Move to Due via record_mastery_change (simulating T2.3) and test Due -> Slipped.
    queries::RECORD_MASTERY_CHANGE
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("m-due")),
                ("concept_id", s("k")),
                ("to", s("due")),
                ("at", s("2026-12-15T00:00:00Z")),
                ("reason", s("review due")),
                ("evidence", queries::str_list([])),
                ("score", Value::Int(ev_c3.report.score)),
                (
                    "distinct_questions",
                    Value::Int(ev_c3.report.distinct_questions),
                ),
                ("distinct_days", Value::Int(ev_c3.report.distinct_days)),
                ("spread_met", Value::Bool(true)),
                ("cooldown_until", Value::Null),
            ]),
        )
        .unwrap();
    let due_slip = submit_wrong(&mut st.conn, "q1", "a11", "2026-12-15T10:00:00Z", "m11");
    let ev_due_slip = due_slip.evaluation.unwrap();
    assert_eq!(ev_due_slip.report.status, Status::Slipped);
    assert_eq!(ev_due_slip.report.slips, 2);
    let t_due_slip = ev_due_slip.transition.unwrap();
    assert_eq!(t_due_slip.from, Status::Due);
    assert_eq!(t_due_slip.to, Status::Slipped);
    assert_eq!(t_due_slip.evidence, vec!["a11"]);
    assert_eq!(t_due_slip.linked, 1);
    assert_eq!(
        t_due_slip.score,
        ev_due_slip.report.distinct_days + ev_due_slip.report.distinct_questions * 2 - 2 * 3
    );

    // Recover from Slipped, move to Due again, then pass a review -> Due -> Mastered!
    // Need score >= 8 with 2 slips (-6): currently dd=8, dq=3 (score = 8 + 6 - 6 = 8)!
    let rec2 = submit_ok(&mut st.conn, "q2", "a12", "2026-12-17T10:00:00Z", "m12");
    assert_eq!(rec2.evaluation.unwrap().report.status, Status::Mastered);
    queries::RECORD_MASTERY_CHANGE
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("m-due2")),
                ("concept_id", s("k")),
                ("to", s("due")),
                ("at", s("2026-12-20T00:00:00Z")),
                ("reason", s("review due")),
                ("evidence", queries::str_list([])),
                ("score", Value::Int(9)),
                ("distinct_questions", Value::Int(3)),
                ("distinct_days", Value::Int(9)),
                ("spread_met", Value::Bool(true)),
                ("cooldown_until", Value::Null),
            ]),
        )
        .unwrap();
    let due_ok = submit_ok(&mut st.conn, "q1", "a13", "2026-12-20T10:00:00Z", "m13");
    let ev_due_ok = due_ok.evaluation.unwrap();
    assert_eq!(ev_due_ok.report.status, Status::Mastered);
    let t_due_ok = ev_due_ok.transition.unwrap();
    assert_eq!(t_due_ok.from, Status::Due);
    assert_eq!(t_due_ok.to, Status::Mastered);
    assert_eq!(t_due_ok.cooldown_until, None);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (
            Some("2026-12-20T10:00:00Z".into()),
            Some("2026-12-20T10:00:00Z".into()),
            Some("2026-12-15T10:00:00Z".into())
        )
    );
}

// 7. Persistence across close/reopen & read-only open -------------------------------------------

#[test]
fn ladder_state_persists_across_reopen_and_works_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("persist.rl");
    let config = StoreConfig::default();
    let expected_report;
    {
        let (db, _) = schema::open(&path, &config).unwrap();
        let mut conn = db.connect().unwrap();
        graph::add_concepts(
            &mut conn,
            &[],
            &[graph::NewConcept {
                id: "k".into(),
                name: "k".into(),
                description: "d".into(),
                ..Default::default()
            }],
            NOW,
        )
        .unwrap();
        add_questions(&mut conn, "k", &["q1", "q2", "q3"]);
        submit_ok(&mut conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
        submit_ok(&mut conn, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
        let s3 = submit_ok(&mut conn, "q3", "a3", "2026-12-03T09:00:00Z", "m3");
        expected_report = s3.evaluation.unwrap().report;
        assert_eq!(expected_report.status, Status::Mastered);
    }

    // Reopen read-only: evaluate_concept works and matches.
    {
        let (db, _) = schema::open_read_only(&path).unwrap();
        let mut conn = db.connect().unwrap();
        let rep = mastery::evaluate_concept(&mut conn, "k", "2026-12-03T09:00:00Z").unwrap();
        assert_eq!(rep, expected_report);
    }

    // Reopen read-write: history, timestamps, subsequent slip, and extended cooldown work.
    {
        let (db, _) = schema::open(&path, &config).unwrap();
        let mut conn = db.connect().unwrap();
        assert_eq!(
            concept_timestamps(&mut conn, "k"),
            (
                Some("2026-12-03T09:00:00Z".into()),
                Some("2026-12-03T09:00:00Z".into()),
                None
            )
        );
        let slip = submit_wrong(&mut conn, "q1", "a4", "2026-12-04T10:00:00Z", "m4");
        let ev = slip.evaluation.unwrap();
        assert_eq!(ev.report.status, Status::Slipped);
        assert_eq!(ev.report.slips, 1);
        assert_eq!(
            ev.report.cooldown_until.as_deref(),
            Some("2026-12-06T10:00:00Z")
        );

        // Extend cooldown while Slipped via another wrong answer (updates slipped_at without
        // writing a second MasteryChange).
        let ext = submit_wrong(&mut conn, "q2", "a5", "2026-12-05T12:00:00Z", "m5");
        let ev_ext = ext.evaluation.unwrap();
        assert_eq!(ev_ext.report.status, Status::Slipped);
        assert_eq!(ev_ext.report.slips, 1);
        assert!(ev_ext.transition.is_none());
        assert_eq!(
            ev_ext.report.cooldown_until.as_deref(),
            Some("2026-12-07T12:00:00Z")
        );
    }

    // Reopen read-only again: extended slipped_at cooldown persists across close/reopen.
    {
        let (db, _) = schema::open_read_only(&path).unwrap();
        let mut conn = db.connect().unwrap();
        let rep_blocked =
            mastery::evaluate_concept(&mut conn, "k", "2026-12-07T11:59:59Z").unwrap();
        assert_eq!(rep_blocked.status, Status::Slipped);
        assert_eq!(rep_blocked.slips, 1);
        assert_eq!(
            rep_blocked.cooldown_until.as_deref(),
            Some("2026-12-07T12:00:00Z")
        );
        assert!(rep_blocked.in_cooldown);

        let rep_ready = mastery::evaluate_concept(&mut conn, "k", "2026-12-07T12:00:00Z").unwrap();
        assert!(!rep_ready.in_cooldown);
    }

    // Reopen read-write after extended slip: cooldown blocks before 48h and recovers at exact 48h.
    {
        let (db, _) = schema::open(&path, &config).unwrap();
        let mut conn = db.connect().unwrap();
        assert_eq!(
            concept_timestamps(&mut conn, "k"),
            (
                Some("2026-12-03T09:00:00Z".into()),
                Some("2026-12-03T09:00:00Z".into()),
                Some("2026-12-05T12:00:00Z".into()),
            )
        );
        // After initial slip's 48h (Dec 6 10:00Z), before extended slipped_at + 48h (Dec 7 12:00Z).
        let c1 = submit_ok(&mut conn, "q1", "a6", "2026-12-06T12:00:00Z", "m6");
        let e1 = c1.evaluation.unwrap();
        assert_eq!(e1.report.status, Status::Slipped);
        assert!(e1.report.in_cooldown);
        assert_eq!(e1.report.score, 7);

        // At 47h59m59s after extended slip, score is already 8 and gates met, but cooldown blocks!
        let c2 = submit_ok(&mut conn, "q2", "a7", "2026-12-07T11:59:59Z", "m7");
        let e2 = c2.evaluation.unwrap();
        assert_eq!(e2.report.status, Status::Slipped);
        assert_eq!(e2.report.score, 8);
        assert!(e2.report.gates_met);
        assert!(e2.report.in_cooldown);
        assert!(e2.transition.is_none());

        // At exact 48h00m00s post-reopen, recovers to Mastered!
        let c3 = submit_ok(&mut conn, "q3", "a8", "2026-12-07T12:00:00Z", "m8");
        let e3 = c3.evaluation.unwrap();
        assert_eq!(e3.report.status, Status::Mastered);
        assert!(!e3.report.in_cooldown);
        assert!(e3.transition.is_some());
    }
}

// 8. Transaction rollback & error safety --------------------------------------------------------

#[test]
fn transactions_roll_back_on_error_and_join_caller_transactions() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2"]);

    // First valid transition creates MasteryChange `m1`.
    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
    let seq_after_m1 = count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq");
    assert_eq!(seq_after_m1, 2); // 1 answer + 1 mastery change

    // 1. submit_and_evaluate with duplicate `change_id` ("m1") when a transition occurs
    //    (Seen -> Practising) must roll back BOTH the Answer (and Meta.seq!) and Concept timestamps!
    let err =
        mastery::submit_and_evaluate(&mut st.conn, "q2", "a2", "17", "2026-12-02T09:00:00Z", "m1")
            .unwrap_err();
    assert!(matches!(err, Error::Relate(_)), "{err:?}");
    assert!(!st.conn.in_transaction());
    assert_eq!(count(&mut st.conn, "MATCH (a:Answer) RETURN count(a)"), 1);
    assert_eq!(
        count(&mut st.conn, "MATCH (m:MasteryChange) RETURN count(m)"),
        1
    );
    assert_eq!(count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq"), 2);
    let rep = mastery::evaluate_concept(&mut st.conn, "k", "2026-12-02T09:00:00Z").unwrap();
    assert_eq!(rep.status, Status::Seen);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-01T09:00:00Z".into()), None, None)
    );

    // 2. evaluate_after_answer directly with duplicate `change_id` rolls back timestamp touch!
    grade::submit_answer(&mut st.conn, "q2", "a2", "17", "2026-12-02T09:00:00Z").unwrap();
    let err = mastery::evaluate_after_answer(&mut st.conn, "k", "a2", "m1").unwrap_err();
    assert!(matches!(err, Error::Relate(_)), "{err:?}");
    assert!(!st.conn.in_transaction());
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-01T09:00:00Z".into()), None, None)
    );
    let rep = mastery::evaluate_concept(&mut st.conn, "k", "2026-12-02T09:00:00Z").unwrap();
    assert_eq!(rep.status, Status::Seen);

    // 3. Joined transaction: rollback undoes everything; commit persists everything.
    st.conn.begin().unwrap();
    let res = mastery::evaluate_after_answer(&mut st.conn, "k", "a2", "m2").unwrap();
    assert_eq!(res.report.status, Status::Practising);
    assert!(st.conn.in_transaction());
    st.conn.rollback().unwrap();
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-02T09:00:00Z")
            .unwrap()
            .status,
        Status::Seen
    );
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-01T09:00:00Z".into()), None, None)
    );

    st.conn.begin().unwrap();
    let res = mastery::evaluate_after_answer(&mut st.conn, "k", "a2", "m2").unwrap();
    assert_eq!(res.report.status, Status::Practising);
    st.conn.commit().unwrap();
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-02T09:00:00Z")
            .unwrap()
            .status,
        Status::Practising
    );
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some("2026-12-02T09:00:00Z".into()), None, None)
    );

    // Also verify submit_and_evaluate inside a caller's transaction returns the key pre-commit,
    // stays in the caller's transaction, and rolls back if the caller rolls back.
    add_questions(&mut st.conn, "other", &["qo1"]);
    st.conn.begin().unwrap();
    let pre_commit = mastery::submit_and_evaluate(
        &mut st.conn,
        "qo1",
        "ao-pre",
        "17",
        "2026-12-03T09:00:00Z",
        "mo-pre",
    )
    .unwrap();
    assert_eq!(
        pre_commit.submitted.key,
        Key::Numeric {
            value: 17.0,
            tolerance: 0.0
        }
    );
    assert!(st.conn.in_transaction());
    st.conn.rollback().unwrap();
    assert_eq!(count(&mut st.conn, "MATCH (a:Answer) RETURN count(a)"), 2);
    assert_eq!(
        count(&mut st.conn, "MATCH (m:MasteryChange) RETURN count(m)"),
        2
    );

    // 4. Joined transaction failure: a failure inside the caller's transaction rolls back the
    //    caller's ENTIRE transaction (prior writes, Answer, Meta.seq, Concept timestamps) and
    //    returns Error::RolledBack with conn.in_transaction() == false.
    let seq_before_joined_fail = count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq");
    st.conn.begin().unwrap();
    queries::CREATE_MATERIAL
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("prior-mat")),
                ("title", s("Prior")),
                ("source", s("s")),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    let err = mastery::submit_and_evaluate(
        &mut st.conn,
        "qo1",
        "ao-fail",
        "17",
        "2026-12-03T09:00:00Z",
        "m1", // duplicate MasteryChange id triggers failure after Answer + timestamp writes
    )
    .unwrap_err();
    match &err {
        Error::RolledBack { cause } => {
            assert!(matches!(&**cause, Error::Relate(_)), "{cause:?}");
        }
        other => panic!("expected Error::RolledBack, got {other:?}"),
    }
    assert!(err.to_string().contains("rolled back"), "{err}");
    assert!(!st.conn.in_transaction());
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (m:Material {id: 'prior-mat'}) RETURN count(m)"
        ),
        0
    );
    assert_eq!(count(&mut st.conn, "MATCH (a:Answer) RETURN count(a)"), 2);
    assert_eq!(
        count(&mut st.conn, "MATCH (m:MasteryChange) RETURN count(m)"),
        2
    );
    assert_eq!(
        count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq"),
        seq_before_joined_fail
    );
    assert_eq!(
        concept_timestamps(&mut st.conn, "other"),
        (None, None, None)
    );
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "other", NOW)
            .unwrap()
            .status,
        Status::NotStarted
    );

    // Same joined-transaction rollback when evaluate_after_answer itself fails.
    st.conn.begin().unwrap();
    queries::CREATE_MATERIAL
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("prior-mat-2")),
                ("title", s("Prior 2")),
                ("source", s("s")),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    let err = mastery::evaluate_after_answer(&mut st.conn, "missing", "a1", "m99").unwrap_err();
    match &err {
        Error::RolledBack { cause } => {
            assert!(
                matches!(&**cause, Error::UnknownConcept(c) if c == "missing"),
                "{cause:?}"
            );
        }
        other => panic!("expected Error::RolledBack, got {other:?}"),
    }
    assert!(!st.conn.in_transaction());
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (m:Material {id: 'prior-mat-2'}) RETURN count(m)"
        ),
        0
    );

    // 5. Validation errors write nothing.
    assert!(matches!(
        mastery::submit_and_evaluate(&mut st.conn, "q1", "a3", "17", NOW, "BAD_ID"),
        Err(Error::BadId {
            what: "mastery_change",
            ..
        })
    ));
    assert!(matches!(
        mastery::evaluate_concept(&mut st.conn, "missing", NOW),
        Err(Error::UnknownConcept(c)) if c == "missing"
    ));
    assert!(matches!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-01T09:00:00+05:30"),
        Err(Error::BadTimestamp { param, .. }) if param == "at"
    ));
    assert!(matches!(
        mastery::evaluate_after_answer(&mut st.conn, "missing", "unknown-ans", "m99"),
        Err(Error::UnknownConcept(c)) if c == "missing"
    ));
    assert!(matches!(
        mastery::evaluate_after_answer(&mut st.conn, "k", "unknown-ans", "m99"),
        Err(Error::BadValue {
            field: "answer_id",
            ..
        })
    ));
    assert_eq!(count(&mut st.conn, "MATCH (a:Answer) RETURN count(a)"), 2);
}

#[test]
fn concurrent_submit_and_evaluate_retries_conflicts() {
    let st = store();
    let mut c_setup = st.db.connect().unwrap();
    add_questions(&mut c_setup, "k", &["q1", "q2"]);
    drop(c_setup);

    let barrier = std::sync::Barrier::new(2);
    let results: Vec<Result<Vec<Status>, Error>> = std::thread::scope(|sc| {
        let h1 = sc.spawn(|| {
            let mut conn = st.db.connect().unwrap();
            let mut out = Vec::new();
            for i in 0..10 {
                barrier.wait();
                let ts = format!("2026-12-{:02}T09:00:00Z", i + 1);
                let r = mastery::submit_and_evaluate(
                    &mut conn,
                    "q1",
                    &format!("t1-a{i}"),
                    "17",
                    &ts,
                    &format!("t1-m{i}"),
                )?;
                out.push(r.evaluation.unwrap().report.status);
            }
            Ok(out)
        });
        let h2 = sc.spawn(|| {
            let mut conn = st.db.connect().unwrap();
            let mut out = Vec::new();
            for i in 0..10 {
                barrier.wait();
                let ts = format!("2026-12-{:02}T10:00:00Z", i + 1);
                let r = mastery::submit_and_evaluate(
                    &mut conn,
                    "q2",
                    &format!("t2-a{i}"),
                    "17",
                    &ts,
                    &format!("t2-m{i}"),
                )?;
                out.push(r.evaluation.unwrap().report.status);
            }
            Ok(out)
        });
        vec![h1.join().unwrap(), h2.join().unwrap()]
    });
    for r in results {
        assert!(r.is_ok(), "concurrent submit_and_evaluate failed: {r:?}");
    }
    let mut c_check = st.db.connect().unwrap();
    assert_eq!(count(&mut c_check, "MATCH (a:Answer) RETURN count(a)"), 20);
    assert_eq!(
        mastery::evaluate_concept(&mut c_check, "k", "2026-12-11T00:00:00Z")
            .unwrap()
            .status,
        Status::Mastered
    );
}

#[test]
fn mastery_touch_timestamps_guards_and_selective_updates() {
    let mut st = store();
    let t0 = "2026-11-30T09:00:00Z";
    let t1 = "2026-12-01T09:00:00Z";
    let t2 = "2026-12-02T09:00:00Z";
    let t3 = "2026-12-03T09:00:00Z";

    // Null and non-boolean flags are refused by Cypher and write nothing.
    for bad in [Value::Null, Value::Int(1), s("true")] {
        for flag in ["set_last_correct", "set_mastered", "set_slipped"] {
            let mut p = params([
                ("concept_id", s("k")),
                ("at", s(t1)),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(false)),
                ("set_slipped", Value::Bool(false)),
            ]);
            p.insert(flag.into(), bad.clone());
            assert!(matches!(
                queries::MASTERY_TOUCH_TIMESTAMPS.run(&mut st.conn, p),
                Err(Error::NotApplied {
                    query: "mastery_touch_timestamps"
                })
            ));
        }
    }
    assert_eq!(concept_timestamps(&mut st.conn, "k"), (None, None, None));

    // Setting only last_correct keeps mastered_at and slipped_at null.
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("at", s(t1)),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(false)),
                ("set_slipped", Value::Bool(false)),
            ]),
        )
        .unwrap();
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some(t1.into()), None, None)
    );

    // Setting only mastered_at preserves last_correct_at.
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("at", s(t2)),
                ("set_last_correct", Value::Bool(false)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(false)),
            ]),
        )
        .unwrap();
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some(t1.into()), Some(t2.into()), None)
    );

    // Set slipped_at to t2, then verify none of the three timestamps ever moves backward to t0.
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("at", s(t2)),
                ("set_last_correct", Value::Bool(false)),
                ("set_mastered", Value::Bool(false)),
                ("set_slipped", Value::Bool(true)),
            ]),
        )
        .unwrap();
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("at", s(t0)),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(true)),
            ]),
        )
        .unwrap();
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some(t1.into()), Some(t2.into()), Some(t2.into()))
    );

    // Later timestamp t3 moves all three forward.
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("at", s(t3)),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(true)),
            ]),
        )
        .unwrap();
    assert_eq!(
        concept_timestamps(&mut st.conn, "k"),
        (Some(t3.into()), Some(t3.into()), Some(t3.into()))
    );
}

// 9. Error paths and out-of-order answered_at timestamps ----------------------------------------

#[test]
fn decide_rejects_invalid_inputs_and_malformed_timestamps() {
    let valid = vec![ev("a1", "q1", true, "2026-12-01T09:00:00Z", "2026-12-01")];

    assert!(matches!(
        mastery::decide(
            "k",
            Status::Seen,
            "a1",
            &valid,
            -1,
            None,
            None,
            None,
            3,
            None,
            None
        ),
        Err(Error::BadValue {
            field: "prior_slips",
            ..
        })
    ));
    assert!(matches!(
        mastery::decide(
            "k",
            Status::Seen,
            "a1",
            &valid,
            0,
            None,
            None,
            None,
            0,
            None,
            None
        ),
        Err(Error::BadValue {
            field: "review_interval_days",
            ..
        })
    ));
    assert!(matches!(
        mastery::decide(
            "k",
            Status::Seen,
            "missing",
            &valid,
            0,
            None,
            None,
            None,
            3,
            None,
            None
        ),
        Err(Error::BadValue {
            field: "answer_id",
            ..
        })
    ));

    for bad_ts in [
        "2026-12-01T09:00Z",
        "2026-12-01T09:00:00+00:00",
        "2016-12-31T23:59:60Z",
        "2026-12-01 09:00:00Z",
        "2026-12-01T09:00:00.1234567891Z",
        "garbage",
    ] {
        let bad_ev = vec![ev("a1", "q1", true, bad_ts, "2026-12-01")];
        assert!(
            matches!(
                mastery::decide(
                    "k",
                    Status::Seen,
                    "a1",
                    &bad_ev,
                    0,
                    None,
                    None,
                    None,
                    3,
                    None,
                    None
                ),
                Err(Error::BadTimestamp { .. })
            ),
            "answered_at {bad_ts}"
        );
        assert!(
            matches!(
                mastery::decide(
                    "k",
                    Status::Seen,
                    "a1",
                    &valid,
                    0,
                    Some(bad_ts),
                    None,
                    None,
                    3,
                    None,
                    None
                ),
                Err(Error::BadTimestamp { ref param, .. }) if param == "subject_start"
            ),
            "subject_start {bad_ts}"
        );
        assert!(
            matches!(
                mastery::decide(
                    "k",
                    Status::Seen,
                    "a1",
                    &valid,
                    0,
                    None,
                    Some(bad_ts),
                    None,
                    3,
                    None,
                    None
                ),
                Err(Error::BadTimestamp { ref param, .. }) if param == "cooldown_until"
            ),
            "cooldown_until {bad_ts}"
        );
        assert!(
            matches!(
                mastery::decide(
                    "k",
                    Status::Seen,
                    "a1",
                    &valid,
                    0,
                    None,
                    None,
                    Some(bad_ts),
                    3,
                    None,
                    None
                ),
                Err(Error::BadTimestamp { ref param, .. }) if param == "slipped_at"
            ),
            "slipped_at {bad_ts}"
        );
        assert!(
            matches!(
                mastery::decide(
                    "k",
                    Status::Seen,
                    "a1",
                    &valid,
                    0,
                    None,
                    None,
                    None,
                    3,
                    Some(bad_ts),
                    None
                ),
                Err(Error::BadTimestamp { ref param, .. }) if param == "last_correct_at"
            ),
            "last_correct_at {bad_ts}"
        );
        assert!(
            matches!(
                mastery::decide(
                    "k",
                    Status::Seen,
                    "a1",
                    &valid,
                    0,
                    None,
                    None,
                    None,
                    3,
                    None,
                    Some(bad_ts)
                ),
                Err(Error::BadTimestamp { ref param, .. }) if param == "mastered_at"
            ),
            "mastered_at {bad_ts}"
        );
    }
}

#[test]
fn out_of_order_answered_at_preserves_monotonicity_and_newest_wins() {
    let d1 = "2026-12-01T09:00:00Z";
    let d2 = "2026-12-02T09:00:00Z";
    let d3 = "2026-12-03T09:00:00Z";
    let d4 = "2026-12-04T09:00:00Z";
    let d5 = "2026-12-05T10:00:00Z";

    // Pure `decide` checks:
    // (1) Earlier wrong answer while Mastered/Due does NOT demote when a newer answer exists.
    let hist_with_old_wrong = vec![
        ev("a1", "q1", true, d1, "2026-12-01"),
        ev("a2", "q2", true, d2, "2026-12-02"),
        ev("a3", "q3", true, d3, "2026-12-03"),
        ev(
            "a_old_wrong",
            "q1",
            false,
            "2026-12-02T12:00:00Z",
            "2026-12-02",
        ),
    ];
    for status in [Status::Mastered, Status::Due] {
        let d = mastery::decide(
            "k",
            status,
            "a_old_wrong",
            &hist_with_old_wrong,
            0,
            Some(d1),
            None,
            None,
            INITIAL_REVIEW_INTERVAL_DAYS,
            Some(d3),
            Some(d3),
        )
        .unwrap();
        assert_eq!(d.next_status, status);
        assert!(d.transition.is_none());
        assert_eq!(d.report.slips, 0);
        assert!(!d.set_slipped);
        assert_eq!(d.next_review_interval_days, None);
    }

    // Equal-timestamp tie-breaking: order in `evidence` (seq) determines newest answer.
    let tie_wrong_first = vec![
        ev("a1", "q1", true, d1, "2026-12-01"),
        ev("a2", "q2", true, d2, "2026-12-02"),
        ev("a_w", "q1", false, d3, "2026-12-03"),
        ev("a_ok", "q3", true, d3, "2026-12-03"),
    ];
    let d_tie_no_slip = mastery::decide(
        "k",
        Status::Mastered,
        "a_w",
        &tie_wrong_first,
        0,
        Some(d1),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(d_tie_no_slip.next_status, Status::Mastered);
    assert!(d_tie_no_slip.transition.is_none());

    let tie_wrong_last = vec![
        ev("a1", "q1", true, d1, "2026-12-01"),
        ev("a2", "q2", true, d2, "2026-12-02"),
        ev("a_ok", "q3", true, d3, "2026-12-03"),
        ev("a_w", "q1", false, d3, "2026-12-03"),
    ];
    let d_tie_slip = mastery::decide(
        "k",
        Status::Mastered,
        "a_w",
        &tie_wrong_last,
        0,
        Some(d1),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(d_tie_slip.next_status, Status::Slipped);
    assert!(d_tie_slip.transition.is_some());

    // (2) Earlier wrong answer while Slipped does NOT shrink cooldown_until.
    let d_no_shrink = mastery::decide(
        "k",
        Status::Slipped,
        "a_old_wrong",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a_slip", "q1", false, d5, "2026-12-05"),
            ev("a_old_wrong", "q1", false, d2, "2026-12-02"),
        ],
        1,
        Some(d1),
        Some("2026-12-07T10:00:00Z"),
        Some(d5),
        INITIAL_REVIEW_INTERVAL_DAYS,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(d_no_shrink.next_status, Status::Slipped);
    assert_eq!(
        d_no_shrink.report.cooldown_until.as_deref(),
        Some("2026-12-07T10:00:00Z")
    );
    assert!(d_no_shrink.report.in_cooldown);

    // End-to-end store tests:
    // (A) Mastered -> backdated wrong answer -> stays Mastered; newest wrong answer -> Slipped;
    //     subsequent backdated wrong answer -> does NOT shrink slipped_at or cooldown_until.
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);
    submit_ok(&mut st.conn, "q1", "a1", d1, "m1");
    submit_ok(&mut st.conn, "q2", "a2", d2, "m2");
    let m3 = submit_ok(&mut st.conn, "q3", "a3", d3, "m3");
    assert_eq!(m3.evaluation.unwrap().report.status, Status::Mastered);

    let backdated_wrong = submit_wrong(
        &mut st.conn,
        "q1",
        "a_back_w",
        "2026-12-02T12:00:00Z",
        "m_bw",
    );
    let ev_bw = backdated_wrong.evaluation.unwrap();
    assert_eq!(ev_bw.report.status, Status::Mastered);
    assert_eq!(ev_bw.report.slips, 0);
    assert!(ev_bw.transition.is_none());
    assert_eq!(concept_timestamps(&mut st.conn, "k").2, None);

    // Earlier `at` passed to evaluate_concept filters future answers rather than yielding
    // concept_span_secs > subject_span_secs.
    let early_dec1 = mastery::evaluate_concept(&mut st.conn, "k", d1).unwrap();
    assert_eq!(early_dec1.distinct_questions, 1);
    assert_eq!(early_dec1.distinct_days, 1);
    assert_eq!(early_dec1.concept_span_secs, 0);
    assert_eq!(early_dec1.subject_span_secs, 0);
    assert!(!early_dec1.spread_met);

    let early_dec2 = mastery::evaluate_concept(&mut st.conn, "k", d2).unwrap();
    assert_eq!(early_dec2.distinct_questions, 2);
    assert_eq!(early_dec2.distinct_days, 2);
    assert_eq!(early_dec2.concept_span_secs, 86_400);
    assert_eq!(early_dec2.subject_span_secs, 86_400);
    assert!(early_dec2.concept_span_secs <= early_dec2.subject_span_secs);

    let before_all = mastery::evaluate_concept(&mut st.conn, "k", "2026-11-30T00:00:00Z").unwrap();
    assert_eq!(before_all.distinct_questions, 0);
    assert_eq!(before_all.distinct_days, 0);
    assert_eq!(before_all.concept_span_secs, 0);
    assert_eq!(before_all.subject_span_secs, 0);

    // Newest wrong answer at d5 slips to Slipped.
    let slip = submit_wrong(&mut st.conn, "q1", "a_slip", d5, "m_slip");
    let ev_slip = slip.evaluation.unwrap();
    assert_eq!(ev_slip.report.status, Status::Slipped);
    assert_eq!(
        ev_slip.report.cooldown_until.as_deref(),
        Some("2026-12-07T10:00:00Z")
    );

    // Backdated wrong answer at d4 while Slipped does NOT shrink slipped_at or cooldown_until.
    let old_wrong_slipped = submit_wrong(&mut st.conn, "q2", "a_old_slipped", d4, "m_old_slipped");
    let ev_old_sl = old_wrong_slipped.evaluation.unwrap();
    assert_eq!(ev_old_sl.report.status, Status::Slipped);
    assert!(ev_old_sl.transition.is_none());
    assert_eq!(
        ev_old_sl.report.cooldown_until.as_deref(),
        Some("2026-12-07T10:00:00Z")
    );
    assert_eq!(concept_timestamps(&mut st.conn, "k").2.as_deref(), Some(d5));
    // Correct answer at Dec 6 (before Dec 7 10:00Z, even though > Dec 4 + 48h) is still in cooldown!
    let blocked = submit_ok(
        &mut st.conn,
        "q2",
        "a_dec6",
        "2026-12-06T12:00:00Z",
        "m_dec6",
    );
    let ev_blocked = blocked.evaluation.unwrap();
    assert_eq!(ev_blocked.report.status, Status::Slipped);
    assert!(ev_blocked.report.in_cooldown);

    // (B) Backdated correct answer evaluated via submit_and_evaluate keeps spread_met window
    //     consistent (concept_span_secs <= subject_span_secs) and preserves later last_correct_at.
    let mut st2 = store();
    add_questions(&mut st2.conn, "k", &["q1", "q2", "q3"]);
    submit_ok(&mut st2.conn, "q1", "a1", "2026-12-10T09:00:00Z", "m1");
    let s2 = submit_ok(&mut st2.conn, "q2", "a2", "2026-12-12T09:00:00Z", "m2");
    assert_eq!(s2.evaluation.unwrap().report.status, Status::Practising);
    // Backdated Dec 1 correct answer makes 3 days, 3 questions, score 9, 11-day span.
    let back_ok = submit_ok(&mut st2.conn, "q3", "a0", "2026-12-01T09:00:00Z", "m3");
    let ev_back_ok = back_ok.evaluation.unwrap();
    assert_eq!(ev_back_ok.report.status, Status::Mastered);
    assert_eq!(ev_back_ok.report.concept_span_secs, 11 * 86_400);
    assert_eq!(ev_back_ok.report.subject_span_secs, 11 * 86_400);
    assert!(ev_back_ok.report.spread_met);
    assert_eq!(
        concept_timestamps(&mut st2.conn, "k").0.as_deref(),
        Some("2026-12-12T09:00:00Z")
    );
}

// 10. T2.3: Forgetting and review intervals ------------------------------------------------------

#[test]
fn pure_decide_review_interval_doubling_boundaries_and_reset() {
    let d1 = "2026-12-01T09:00:00Z";
    let d2 = "2026-12-02T09:00:00Z";
    let d3 = "2026-12-03T09:00:00Z";

    // Seen and Practising with non-null last_correct_at always have due_at == None.
    let seen_stay = mastery::decide(
        "k",
        Status::Seen,
        "a1",
        &[ev("a1", "q1", false, d2, "2026-12-02")],
        0,
        Some(d1),
        None,
        None,
        3,
        Some(d1),
        None,
    )
    .unwrap();
    assert_eq!(seen_stay.next_status, Status::Seen);
    assert_eq!(seen_stay.report.due_at, None);

    let pract_stay = mastery::decide(
        "k",
        Status::Practising,
        "a2",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q1", true, d2, "2026-12-02"),
        ],
        0,
        Some(d1),
        None,
        None,
        3,
        Some(d1),
        None,
    )
    .unwrap();
    assert_eq!(pract_stay.next_status, Status::Practising);
    assert_eq!(pract_stay.report.due_at, None);

    // Practising -> Mastered sets due_at = at + 3d, keeps interval 3.
    let promote = mastery::decide(
        "k",
        Status::Practising,
        "a3",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
        ],
        0,
        Some(d1),
        None,
        None,
        INITIAL_REVIEW_INTERVAL_DAYS,
        Some(d2),
        None,
    )
    .unwrap();
    assert_eq!(promote.next_status, Status::Mastered);
    assert_eq!(promote.next_review_interval_days, None);
    assert_eq!(promote.report.review_interval_days, 3);
    assert_eq!(
        promote.report.due_at.as_deref(),
        Some("2026-12-06T09:00:00Z")
    );

    // Mastered on-time (anchor < at < due_ts): doubles 3 -> 6 and updates due_at.
    let on_time_early = mastery::decide(
        "k",
        Status::Mastered,
        "a4",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a4", "q1", true, "2026-12-03T09:00:01Z", "2026-12-03"),
        ],
        0,
        Some(d1),
        None,
        None,
        3,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(on_time_early.next_review_interval_days, Some(6));
    assert_eq!(on_time_early.report.review_interval_days, 6);
    assert_eq!(
        on_time_early.report.due_at.as_deref(),
        Some("2026-12-09T09:00:01Z")
    );

    // Mastered on-time 1 second before due_ts: doubles 6 -> 12.
    let on_time_last_sec = mastery::decide(
        "k",
        Status::Mastered,
        "a5",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a5", "q1", true, "2026-12-09T08:59:59Z", "2026-12-09"),
        ],
        0,
        Some(d1),
        None,
        None,
        6,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(on_time_last_sec.next_review_interval_days, Some(12));
    assert_eq!(on_time_last_sec.report.review_interval_days, 12);
    assert_eq!(
        on_time_last_sec.report.due_at.as_deref(),
        Some("2026-12-21T08:59:59Z")
    );

    // Same-timestamp correct answer: at == anchor -> does NOT double.
    let same_ts = mastery::decide(
        "k",
        Status::Mastered,
        "a4",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a4", "q1", true, d3, "2026-12-03"),
        ],
        0,
        Some(d1),
        None,
        None,
        3,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(same_ts.next_review_interval_days, None);
    assert_eq!(same_ts.report.review_interval_days, 3);
    assert_eq!(
        same_ts.report.due_at.as_deref(),
        Some("2026-12-06T09:00:00Z")
    );

    // Backdated correct answer: at < anchor -> does NOT double, keeps later anchor.
    let backdated = mastery::decide(
        "k",
        Status::Mastered,
        "a_back",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a_back", "q1", true, "2026-12-02T12:00:00Z", "2026-12-02"),
        ],
        0,
        Some(d1),
        None,
        None,
        6,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(backdated.next_review_interval_days, None);
    assert_eq!(backdated.report.review_interval_days, 6);
    assert_eq!(
        backdated.report.due_at.as_deref(),
        Some("2026-12-09T09:00:00Z")
    );

    // At exact due_ts and after due_ts while still Mastered: late -> does NOT double.
    for at in ["2026-12-06T09:00:00Z", "2026-12-07T09:00:00Z"] {
        let overdue = mastery::decide(
            "k",
            Status::Mastered,
            "a4",
            &[
                ev("a1", "q1", true, d1, "2026-12-01"),
                ev("a2", "q2", true, d2, "2026-12-02"),
                ev("a3", "q3", true, d3, "2026-12-03"),
                ev("a4", "q1", true, at, &at[..10]),
            ],
            0,
            Some(d1),
            None,
            None,
            3,
            Some(d3),
            Some(d3),
        )
        .unwrap();
        assert_eq!(overdue.next_review_interval_days, None, "{at}");
        assert_eq!(overdue.report.review_interval_days, 3, "{at}");
    }

    // Fallback to mastered_at when last_correct_at is None.
    let fb = mastery::decide(
        "k",
        Status::Mastered,
        "a4",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a4", "q1", true, "2026-12-04T09:00:00Z", "2026-12-04"),
        ],
        0,
        Some(d1),
        None,
        None,
        3,
        None,
        Some(d3),
    )
    .unwrap();
    assert_eq!(fb.next_review_interval_days, Some(6));
    assert_eq!(fb.report.review_interval_days, 6);

    // Cap at MAX_REVIEW_INTERVAL_DAYS.
    let capped = mastery::decide(
        "k",
        Status::Mastered,
        "a4",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a4", "q1", true, "2026-12-04T09:00:00Z", "2026-12-04"),
        ],
        0,
        Some(d1),
        None,
        None,
        20_000,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(
        capped.next_review_interval_days,
        Some(MAX_REVIEW_INTERVAL_DAYS)
    );
    assert_eq!(capped.report.review_interval_days, MAX_REVIEW_INTERVAL_DAYS);

    // Due -> Mastered recovery does NOT double.
    let due_rec = mastery::decide(
        "k",
        Status::Due,
        "a4",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a4", "q1", true, "2026-12-07T09:00:00Z", "2026-12-07"),
        ],
        0,
        Some(d1),
        None,
        None,
        12,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(due_rec.next_status, Status::Mastered);
    assert_eq!(due_rec.next_review_interval_days, None);
    assert_eq!(due_rec.report.review_interval_days, 12);
    assert_eq!(
        due_rec.report.due_at.as_deref(),
        Some("2026-12-19T09:00:00Z")
    );

    // Mastered -> Slipped and Due -> Slipped reset review_interval_days to 3 and clear due_at.
    for st in [Status::Mastered, Status::Due] {
        let slip = mastery::decide(
            "k",
            st,
            "a4",
            &[
                ev("a1", "q1", true, d1, "2026-12-01"),
                ev("a2", "q2", true, d2, "2026-12-02"),
                ev("a3", "q3", true, d3, "2026-12-03"),
                ev("a4", "q1", false, "2026-12-04T09:00:00Z", "2026-12-04"),
            ],
            0,
            Some(d1),
            None,
            None,
            24,
            Some(d3),
            Some(d3),
        )
        .unwrap();
        assert_eq!(slip.next_status, Status::Slipped);
        assert_eq!(
            slip.next_review_interval_days,
            Some(INITIAL_REVIEW_INTERVAL_DAYS)
        );
        assert_eq!(slip.report.review_interval_days, 3);
        assert_eq!(slip.report.due_at, None);
    }
}

#[test]
fn exact_three_day_boundary_list_due_apply_due_and_idempotency() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);
    add_questions(&mut st.conn, "other", &["qo1"]);

    // `other` is Practising/Seen and must never show up in due_for_review.
    submit_ok(&mut st.conn, "qo1", "ao1", "2026-12-01T00:00:00Z", "mo1");

    // Promote `k` to Mastered with a sub-second timestamp.
    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00.500Z", "m1");
    submit_ok(&mut st.conn, "q2", "a2", "2026-12-02T09:00:00.500Z", "m2");
    let m3 = submit_ok(&mut st.conn, "q3", "a3", "2026-12-03T09:00:00.500Z", "m3");
    let rep3 = m3.evaluation.unwrap().report;
    assert_eq!(rep3.status, Status::Mastered);
    assert_eq!(rep3.review_interval_days, 3);
    assert_eq!(rep3.due_at.as_deref(), Some("2026-12-06T09:00:00.5Z"));

    // 3d - 1ms and 3d - 1s: not due!
    for before in [
        "2026-12-06T09:00:00.499Z",
        "2026-12-06T08:59:59.500Z",
        "2026-12-06T09:00:00Z",
    ] {
        assert!(
            mastery::list_due_for_review(&mut st.conn, before)
                .unwrap()
                .is_empty(),
            "{before}"
        );
        assert!(
            mastery::apply_due_reviews(&mut st.conn, before, |cid| format!("due-{cid}"))
                .unwrap()
                .is_empty(),
            "{before}"
        );
    }

    // Exact 3d boundary: due!
    let at_due = "2026-12-06T09:00:00.500Z";
    let due_list = mastery::list_due_for_review(&mut st.conn, at_due).unwrap();
    assert_eq!(
        due_list,
        vec![DueConcept {
            id: "k".into(),
            name: "k".into(),
            review_interval_days: 3,
            last_correct_at: Some("2026-12-03T09:00:00.5Z".into()),
            mastered_at: Some("2026-12-03T09:00:00.5Z".into()),
            due_at: "2026-12-06T09:00:00.5Z".into(),
            dependents: 0,
            subject_id: Some("first-subject".into()),
            subject_name: Some("First subject".into()),
        }]
    );

    let applied =
        mastery::apply_due_reviews(&mut st.conn, at_due, |cid| format!("due-{cid}")).unwrap();
    assert_eq!(applied.len(), 1);
    let tr: &Transition = &applied[0];
    assert_eq!(tr.id, "due-k");
    assert_eq!(tr.from, Status::Mastered);
    assert_eq!(tr.to, Status::Due);
    assert_eq!(tr.at, at_due);
    assert!(tr.reason.contains("3d"), "reason={}", tr.reason);
    assert_eq!(tr.score, 9);
    assert_eq!(tr.distinct_questions, 3);
    assert_eq!(tr.distinct_days, 3);
    assert!(tr.spread_met);
    assert_eq!(tr.cooldown_until, None);
    assert!(tr.evidence.is_empty());
    assert_eq!(tr.linked, 0);

    // evaluate_concept reflects Status::Due and keeps due_at.
    let rep_due = mastery::evaluate_concept(&mut st.conn, "k", at_due).unwrap();
    assert_eq!(rep_due.status, Status::Due);
    assert_eq!(rep_due.review_interval_days, 3);
    assert_eq!(rep_due.due_at.as_deref(), Some("2026-12-06T09:00:00.5Z"));

    // Idempotent: re-running at the same or later timestamp returns empty Vec and writes nothing.
    for later in [at_due, "2026-12-10T00:00:00Z"] {
        assert!(
            mastery::list_due_for_review(&mut st.conn, later)
                .unwrap()
                .is_empty()
        );
        assert!(
            mastery::apply_due_reviews(&mut st.conn, later, |cid| format!("dup-{cid}"))
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (m:MasteryChange)-[:OF]->(:Concept {id: 'k'}) RETURN count(m)"
        ),
        4
    );
}

#[test]
fn due_for_review_mastered_at_fallback_null_anchor_guard_and_ordering() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = schema::open(dir.path().join("due.rl"), &StoreConfig::default()).unwrap();
    let mut conn = db.connect().unwrap();
    let c = |id: &str, reqs: &[&str]| graph::NewConcept {
        id: id.into(),
        name: format!("Name {id}"),
        description: "d".into(),
        prerequisites: reqs.iter().map(|s| (*s).to_string()).collect(),
        ..Default::default()
    };
    graph::add_concepts(
        &mut conn,
        &[],
        &[
            c("a_fb", &[]),
            c("b_null", &[]),
            c("c_6d", &[]),
            c("d_tie", &[]),
            c("e_dep", &["a_fb"]),
            c("f_slipped", &[]),
        ],
        NOW,
    )
    .unwrap();

    // Helper to mark concepts mastered via raw queries so we can test null last_correct_at
    // fallback (mastered_at only) and both-null guard directly.
    for (cid, status, m_id) in [
        ("a_fb", "mastered", "m1"),
        ("b_null", "mastered", "m2"),
        ("c_6d", "mastered", "m3"),
        ("d_tie", "mastered", "m4"),
        ("f_slipped", "slipped", "m5"),
    ] {
        queries::RECORD_MASTERY_CHANGE
            .run_applied(
                &mut conn,
                params([
                    ("id", s(m_id)),
                    ("concept_id", s(cid)),
                    ("to", s(status)),
                    ("at", s("2026-12-01T00:00:00Z")),
                    ("reason", s("test")),
                    ("evidence", queries::str_list([])),
                    ("score", Value::Int(8)),
                    ("distinct_questions", Value::Int(2)),
                    ("distinct_days", Value::Int(3)),
                    ("spread_met", Value::Bool(true)),
                    ("cooldown_until", Value::Null),
                ]),
            )
            .unwrap();
    }

    // a_fb: last_correct_at = null, mastered_at = Dec 1, interval = 3d (due Dec 4, 6d overdue at Dec 10).
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run_applied(
            &mut conn,
            params([
                ("concept_id", s("a_fb")),
                ("at", s("2026-12-01T00:00:00Z")),
                ("set_last_correct", Value::Bool(false)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(false)),
            ]),
        )
        .unwrap();

    // c_6d: last_correct_at = Dec 1, interval = 6d (due Dec 7, 3d overdue at Dec 10).
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run_applied(
            &mut conn,
            params([
                ("concept_id", s("c_6d")),
                ("at", s("2026-12-01T00:00:00Z")),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(false)),
            ]),
        )
        .unwrap();
    queries::MASTERY_SET_REVIEW_INTERVAL
        .run_applied(
            &mut conn,
            params([
                ("concept_id", s("c_6d")),
                ("review_interval_days", Value::Int(6)),
            ]),
        )
        .unwrap();

    // d_tie: last_correct_at = Dec 1, interval = 3d (due Dec 4, ties a_fb on overdue = 6d).
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run_applied(
            &mut conn,
            params([
                ("concept_id", s("d_tie")),
                ("at", s("2026-12-01T00:00:00Z")),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(false)),
            ]),
        )
        .unwrap();

    // f_slipped: slipped with timestamps set, must never be returned.
    queries::MASTERY_TOUCH_TIMESTAMPS
        .run_applied(
            &mut conn,
            params([
                ("concept_id", s("f_slipped")),
                ("at", s("2026-12-01T00:00:00Z")),
                ("set_last_correct", Value::Bool(true)),
                ("set_mastered", Value::Bool(true)),
                ("set_slipped", Value::Bool(true)),
            ]),
        )
        .unwrap();

    // b_null has BOTH timestamps null, so it is safely excluded.
    let due = mastery::list_due_for_review(&mut conn, "2026-12-10T00:00:00Z").unwrap();
    let ids: Vec<_> = due.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, vec!["a_fb", "d_tie", "c_6d"]);
    assert_eq!(due[0].last_correct_at, None);
    assert_eq!(due[0].mastered_at.as_deref(), Some("2026-12-01T00:00:00Z"));
    assert_eq!(due[0].due_at, "2026-12-04T00:00:00Z");
    assert_eq!(due[0].dependents, 1);
    assert_eq!(due[2].due_at, "2026-12-07T00:00:00Z");
}

#[test]
fn on_time_review_doubles_interval_and_shifts_due_date_through_cap() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);

    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
    submit_ok(&mut st.conn, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
    let m3 = submit_ok(&mut st.conn, "q3", "a3", "2026-12-03T09:00:00Z", "m3");
    assert_eq!(
        m3.evaluation.as_ref().unwrap().report.review_interval_days,
        3
    );
    assert_eq!(
        m3.evaluation.as_ref().unwrap().report.due_at.as_deref(),
        Some("2026-12-06T09:00:00Z")
    );

    // 1. On-time review at Dec 5 (< Dec 6): 3 -> 6, due_at = Dec 11.
    let r1 = submit_ok(&mut st.conn, "q1", "a4", "2026-12-05T09:00:00Z", "m4");
    let e1 = r1.evaluation.unwrap();
    assert!(e1.transition.is_none());
    assert_eq!(e1.report.review_interval_days, 6);
    assert_eq!(e1.report.due_at.as_deref(), Some("2026-12-11T09:00:00Z"));
    // Not due at 3d (Dec 8) or 6d - 1s (Dec 11 08:59:59Z); due at 6d (Dec 11 09:00:00Z).
    assert!(
        mastery::list_due_for_review(&mut st.conn, "2026-12-08T09:00:00Z")
            .unwrap()
            .is_empty()
    );
    assert!(
        mastery::list_due_for_review(&mut st.conn, "2026-12-11T08:59:59Z")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        mastery::list_due_for_review(&mut st.conn, "2026-12-11T09:00:00Z")
            .unwrap()
            .len(),
        1
    );

    // 2. On-time review at Dec 10 (< Dec 11) via grade::submit_answer + evaluate_after_answer: 6 -> 12, due_at = Dec 22.
    let sub2 =
        grade::submit_answer(&mut st.conn, "q2", "a5", "17", "2026-12-10T09:00:00Z").unwrap();
    let e2 = mastery::evaluate_after_answer(&mut st.conn, "k", &sub2.id, "m5").unwrap();
    assert_eq!(e2.report.review_interval_days, 12);
    assert_eq!(e2.report.due_at.as_deref(), Some("2026-12-22T09:00:00Z"));

    // 3. On-time review at Dec 20 (< Dec 22): 12 -> 24, due_at = 2027-01-13.
    let r3 = submit_ok(&mut st.conn, "q3", "a6", "2026-12-20T09:00:00Z", "m6");
    let e3 = r3.evaluation.unwrap();
    assert_eq!(e3.report.review_interval_days, 24);
    assert_eq!(e3.report.due_at.as_deref(), Some("2027-01-13T09:00:00Z"));
    assert!(
        mastery::list_due_for_review(&mut st.conn, "2027-01-13T08:59:59Z")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        mastery::list_due_for_review(&mut st.conn, "2027-01-13T09:00:00Z")
            .unwrap()
            .len(),
        1
    );

    // 4. Cap at MAX_REVIEW_INTERVAL_DAYS (36_500): set to 20_000, on-time review caps at 36_500.
    queries::MASTERY_SET_REVIEW_INTERVAL
        .run_applied(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("review_interval_days", Value::Int(20_000)),
            ]),
        )
        .unwrap();
    let r4 = submit_ok(&mut st.conn, "q1", "a7", "2026-12-25T09:00:00Z", "m7");
    let e4 = r4.evaluation.unwrap();
    assert_eq!(e4.report.review_interval_days, MAX_REVIEW_INTERVAL_DAYS);
    let r5 = submit_ok(&mut st.conn, "q2", "a8", "2026-12-26T09:00:00Z", "m8");
    assert_eq!(
        r5.evaluation.unwrap().report.review_interval_days,
        MAX_REVIEW_INTERVAL_DAYS
    );
}

#[test]
fn late_review_and_same_timestamp_or_backdated_correct_do_not_double() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);

    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
    submit_ok(&mut st.conn, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
    submit_ok(&mut st.conn, "q3", "a3", "2026-12-03T09:00:00Z", "m3");

    // Same-timestamp correct answer while Mastered: stays 3.
    let same = submit_ok(&mut st.conn, "q1", "a4", "2026-12-03T09:00:00Z", "m4");
    assert_eq!(same.evaluation.unwrap().report.review_interval_days, 3);

    // Backdated correct answer while Mastered: stays 3, last_correct_at stays Dec 3.
    let back = submit_ok(&mut st.conn, "q2", "a5", "2026-12-02T12:00:00Z", "m5");
    assert_eq!(back.evaluation.unwrap().report.review_interval_days, 3);
    assert_eq!(
        concept_timestamps(&mut st.conn, "k").0.as_deref(),
        Some("2026-12-03T09:00:00Z")
    );

    // Exact due timestamp (at == due_ts) while still Mastered: late -> stays 3, due_at -> Dec 9.
    let at_due = submit_ok(&mut st.conn, "q1", "a6", "2026-12-06T09:00:00Z", "m6");
    let e_due = at_due.evaluation.unwrap();
    assert_eq!(e_due.report.review_interval_days, 3);
    assert_eq!(e_due.report.due_at.as_deref(), Some("2026-12-09T09:00:00Z"));

    // Overdue while still Mastered (at > due_ts, Dec 10 > Dec 9): late -> stays 3, due_at -> Dec 13.
    let past_due = submit_ok(&mut st.conn, "q2", "a7", "2026-12-10T09:00:00Z", "m7");
    let e_past = past_due.evaluation.unwrap();
    assert_eq!(e_past.report.review_interval_days, 3);
    assert_eq!(
        e_past.report.due_at.as_deref(),
        Some("2026-12-13T09:00:00Z")
    );

    // Transition to Due via apply_due_reviews at Dec 13, then recover at Dec 14: stays 3!
    let due_tr =
        mastery::apply_due_reviews(&mut st.conn, "2026-12-13T09:00:00Z", |_| "m-due".into())
            .unwrap();
    assert_eq!(due_tr.len(), 1);
    let rec = submit_ok(&mut st.conn, "q3", "a8", "2026-12-14T09:00:00Z", "m8");
    let e_rec = rec.evaluation.unwrap();
    assert_eq!(e_rec.report.status, Status::Mastered);
    assert_eq!(e_rec.report.review_interval_days, 3);
    assert_eq!(e_rec.report.due_at.as_deref(), Some("2026-12-17T09:00:00Z"));
    let tr_rec = e_rec.transition.unwrap();
    assert_eq!(tr_rec.from, Status::Due);
    assert_eq!(tr_rec.to, Status::Mastered);

    // Next on-time review after recovery (Dec 16 < Dec 17) DOES double 3 -> 6!
    let next_on_time = submit_ok(&mut st.conn, "q1", "a9", "2026-12-16T09:00:00Z", "m9");
    let e_next = next_on_time.evaluation.unwrap();
    assert_eq!(e_next.report.review_interval_days, 6);
    assert_eq!(
        e_next.report.due_at.as_deref(),
        Some("2026-12-22T09:00:00Z")
    );
}

#[test]
fn slip_from_mastered_and_due_resets_interval_to_initial() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);

    // Reach Mastered and build score buffer for 2 slips (need >= 8 after -6, so >= 14: 3 q*2 + 8+ days).
    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
    submit_ok(&mut st.conn, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
    submit_ok(&mut st.conn, "q3", "a3", "2026-12-03T09:00:00Z", "m3"); // Mastered (3d)
    submit_ok(&mut st.conn, "q1", "a4", "2026-12-04T09:00:00Z", "m4"); // 6d
    submit_ok(&mut st.conn, "q2", "a5", "2026-12-06T09:00:00Z", "m5"); // 12d
    submit_ok(&mut st.conn, "q3", "a6", "2026-12-08T09:00:00Z", "m6"); // 24d (score 12)

    // Backdated wrong answer does NOT slip or reset interval.
    let back_w = submit_wrong(&mut st.conn, "q1", "a_bw", "2026-12-05T09:00:00Z", "m_bw");
    assert_eq!(back_w.evaluation.unwrap().report.review_interval_days, 24);

    // Newest wrong answer slips Mastered -> Slipped and resets interval 24 -> 3.
    let slip1 = submit_wrong(&mut st.conn, "q1", "a7", "2026-12-10T09:00:00Z", "m7");
    let e_slip1 = slip1.evaluation.unwrap();
    assert_eq!(e_slip1.report.status, Status::Slipped);
    assert_eq!(e_slip1.report.review_interval_days, 3);
    assert_eq!(e_slip1.report.due_at, None);

    // Recover right after 48h cooldown expires (Dec 12 09:00Z): score is 7+6-3 = 10 >= 8 -> Mastered with 3d!
    let rec1 = submit_ok(&mut st.conn, "q1", "a8", "2026-12-12T10:00:00Z", "m8");
    let e_rec1 = rec1.evaluation.unwrap();
    assert_eq!(e_rec1.report.status, Status::Mastered);
    assert_eq!(e_rec1.report.review_interval_days, 3);
    assert_eq!(
        e_rec1.report.due_at.as_deref(),
        Some("2026-12-15T10:00:00Z")
    );

    // Double once (3 -> 6), then let it go Due at Dec 19 -> slip from Due resets 6 -> 3!
    let dbl = submit_ok(&mut st.conn, "q2", "a9", "2026-12-13T10:00:00Z", "m9");
    assert_eq!(dbl.evaluation.unwrap().report.review_interval_days, 6);
    mastery::apply_due_reviews(&mut st.conn, "2026-12-19T10:00:00Z", |_| "m-due".into()).unwrap();
    let slip2 = submit_wrong(&mut st.conn, "q1", "a10", "2026-12-19T11:00:00Z", "m10");
    let e_slip2 = slip2.evaluation.unwrap();
    assert_eq!(e_slip2.report.status, Status::Slipped);
    assert_eq!(e_slip2.report.review_interval_days, 3);
    assert_eq!(e_slip2.report.due_at, None);
    let r = queries::READ_CONCEPT
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    assert_eq!(col(&r, 0, "review_interval_days"), &Value::Int(3));
}

#[test]
fn review_intervals_and_due_state_persist_across_reopen_and_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reviews.rl");
    let config = StoreConfig::default();

    {
        let (db, _) = schema::open(&path, &config).unwrap();
        let mut conn = db.connect().unwrap();
        graph::add_concepts(
            &mut conn,
            &[],
            &[graph::NewConcept {
                id: "k".into(),
                name: "Kinetics".into(),
                description: "d".into(),
                ..Default::default()
            }],
            NOW,
        )
        .unwrap();
        add_questions(&mut conn, "k", &["q1", "q2", "q3"]);
        submit_ok(&mut conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
        submit_ok(&mut conn, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
        submit_ok(&mut conn, "q3", "a3", "2026-12-03T09:00:00Z", "m3");
        let dbl = submit_ok(&mut conn, "q1", "a4", "2026-12-05T09:00:00Z", "m4");
        assert_eq!(dbl.evaluation.unwrap().report.review_interval_days, 6);
    }

    // Read-only reopen sees doubled interval and computes due list accurately.
    {
        let (db, _) = schema::open_read_only(&path).unwrap();
        let mut conn = db.connect().unwrap();
        let rep = mastery::evaluate_concept(&mut conn, "k", "2026-12-08T09:00:00Z").unwrap();
        assert_eq!(rep.status, Status::Mastered);
        assert_eq!(rep.review_interval_days, 6);
        assert_eq!(rep.due_at.as_deref(), Some("2026-12-11T09:00:00Z"));
        assert!(
            mastery::list_due_for_review(&mut conn, "2026-12-11T08:59:59Z")
                .unwrap()
                .is_empty()
        );
        let due = mastery::list_due_for_review(&mut conn, "2026-12-11T09:00:00Z").unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].review_interval_days, 6);
        assert_eq!(due[0].due_at, "2026-12-11T09:00:00Z");
    }

    // Reopen read-write: apply due transition, close, verify read-only sees Due.
    {
        let (db, _) = schema::open(&path, &config).unwrap();
        let mut conn = db.connect().unwrap();
        let trs = mastery::apply_due_reviews(&mut conn, "2026-12-11T09:00:00Z", |_| "m-due".into())
            .unwrap();
        assert_eq!(trs.len(), 1);
    }
    {
        let (db, _) = schema::open_read_only(&path).unwrap();
        let mut conn = db.connect().unwrap();
        let rep = mastery::evaluate_concept(&mut conn, "k", "2026-12-11T09:00:00Z").unwrap();
        assert_eq!(rep.status, Status::Due);
        assert_eq!(rep.review_interval_days, 6);
        assert_eq!(rep.due_at.as_deref(), Some("2026-12-11T09:00:00Z"));
        assert!(
            mastery::list_due_for_review(&mut conn, "2026-12-12T00:00:00Z")
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn apply_due_reviews_transaction_rollback_and_bad_timestamp_safety() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);
    add_questions(&mut st.conn, "other", &["qo1", "qo2", "qo3"]);

    for (_cid, qs, pfx) in [
        ("k", ["q1", "q2", "q3"], "k"),
        ("other", ["qo1", "qo2", "qo3"], "o"),
    ] {
        submit_ok(
            &mut st.conn,
            qs[0],
            &format!("{pfx}a1"),
            "2026-12-01T09:00:00Z",
            &format!("{pfx}m1"),
        );
        submit_ok(
            &mut st.conn,
            qs[1],
            &format!("{pfx}a2"),
            "2026-12-02T09:00:00Z",
            &format!("{pfx}m2"),
        );
        submit_ok(
            &mut st.conn,
            qs[2],
            &format!("{pfx}a3"),
            "2026-12-03T09:00:00Z",
            &format!("{pfx}m3"),
        );
    }

    let due_at = "2026-12-06T09:00:00Z";
    let seq_before = count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq");

    // 1. Invalid `now` rejected on both list_due_for_review and apply_due_reviews.
    for bad in ["2026-12-06T09:00Z", "2026-12-06T09:00:00+05:30", "garbage"] {
        assert!(matches!(
            mastery::list_due_for_review(&mut st.conn, bad),
            Err(Error::BadTimestamp { param, .. }) if param == "now"
        ));
        assert!(matches!(
            mastery::apply_due_reviews(&mut st.conn, bad, |_| "x".into()),
            Err(Error::BadTimestamp { param, .. }) if param == "now"
        ));
    }

    // 2. Invalid change_id on the 2nd concept in the batch rolls back the 1st transition.
    let err = mastery::apply_due_reviews(&mut st.conn, due_at, |cid| {
        if cid == "k" {
            "due-1".into()
        } else {
            "BAD_ID".into()
        }
    })
    .unwrap_err();
    assert!(matches!(
        err,
        Error::BadId {
            what: "mastery_change",
            ..
        }
    ));
    assert!(!st.conn.in_transaction());
    assert_eq!(
        count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq"),
        seq_before
    );
    assert_eq!(
        mastery::list_due_for_review(&mut st.conn, due_at)
            .unwrap()
            .len(),
        2
    );

    // 3. Duplicate change_id across the batch rolls back the 1st transition.
    let err =
        mastery::apply_due_reviews(&mut st.conn, due_at, |_| "same-due-id".into()).unwrap_err();
    assert!(matches!(err, Error::Relate(_)), "{err:?}");
    assert!(!st.conn.in_transaction());
    assert_eq!(
        count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq"),
        seq_before
    );
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", due_at)
            .unwrap()
            .status,
        Status::Mastered
    );

    // 4. Joined transaction error rolls back the caller's entire transaction with Error::RolledBack.
    st.conn.begin().unwrap();
    queries::CREATE_MATERIAL
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("joined-mat")),
                ("title", s("Joined")),
                ("source", s("s")),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    let err = mastery::apply_due_reviews(&mut st.conn, due_at, |_| "km1".into()).unwrap_err();
    match &err {
        Error::RolledBack { cause } => assert!(matches!(&**cause, Error::Relate(_)), "{cause:?}"),
        other => panic!("expected RolledBack, got {other:?}"),
    }
    assert!(!st.conn.in_transaction());
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (m:Material {id: 'joined-mat'}) RETURN count(m)"
        ),
        0
    );
    assert_eq!(
        count(&mut st.conn, "MATCH (m:Meta) RETURN m.seq"),
        seq_before
    );
    assert_eq!(
        mastery::list_due_for_review(&mut st.conn, due_at)
            .unwrap()
            .len(),
        2
    );

    // 5. Also verify slip interval reset rolls back on duplicate change_id.
    submit_ok(&mut st.conn, "q1", "a-dbl", "2026-12-05T09:00:00Z", "m-dbl");
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-05T09:00:00Z")
            .unwrap()
            .review_interval_days,
        6
    );
    let err = mastery::submit_and_evaluate(
        &mut st.conn,
        "q1",
        "a-slip-fail",
        "99",
        "2026-12-05T10:00:00Z",
        "km1", // duplicate change_id!
    )
    .unwrap_err();
    assert!(matches!(err, Error::Relate(_)));
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-05T10:00:00Z")
            .unwrap()
            .review_interval_days,
        6
    );

    // 6. Joined transaction commit persists both caller writes and apply_due_reviews.
    st.conn.begin().unwrap();
    queries::CREATE_MATERIAL
        .run_applied(
            &mut st.conn,
            params([
                ("id", s("joined-ok")),
                ("title", s("Ok")),
                ("source", s("s")),
                ("now", s(NOW)),
            ]),
        )
        .unwrap();
    let trs = mastery::apply_due_reviews(&mut st.conn, "2026-12-12T09:00:00Z", |cid| {
        format!("due-{cid}")
    })
    .unwrap();
    assert_eq!(trs.len(), 2);
    assert!(st.conn.in_transaction());
    st.conn.commit().unwrap();
    assert_eq!(
        count(
            &mut st.conn,
            "MATCH (m:Material {id: 'joined-ok'}) RETURN count(m)"
        ),
        1
    );
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-12T09:00:00Z")
            .unwrap()
            .status,
        Status::Due
    );
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "other", "2026-12-12T09:00:00Z")
            .unwrap()
            .status,
        Status::Due
    );
}

#[test]
fn review_interval_days_one_day_boundary_works_across_decide_evaluate_due_and_set_interval() {
    let d1 = "2026-12-01T09:00:00Z";
    let d2 = "2026-12-02T09:00:00Z";
    let d3 = "2026-12-03T09:00:00Z";

    // 1. Pure decide at review_interval_days == 1:
    //    - Practising -> Mastered keeps interval 1 and computes due_at = at + 1d.
    let prom_1d = mastery::decide(
        "k",
        Status::Practising,
        "a3",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
        ],
        0,
        Some(d1),
        None,
        None,
        1,
        Some(d2),
        None,
    )
    .unwrap();
    assert_eq!(prom_1d.next_status, Status::Mastered);
    assert_eq!(prom_1d.report.review_interval_days, 1);
    assert_eq!(
        prom_1d.report.due_at.as_deref(),
        Some("2026-12-04T09:00:00Z")
    );

    //    - On-time Mastered review 1s before 1d doubles 1 -> 2.
    let on_time_1d = mastery::decide(
        "k",
        Status::Mastered,
        "a4",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a4", "q1", true, "2026-12-04T08:59:59Z", "2026-12-04"),
        ],
        0,
        Some(d1),
        None,
        None,
        1,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(on_time_1d.next_review_interval_days, Some(2));
    assert_eq!(on_time_1d.report.review_interval_days, 2);
    assert_eq!(
        on_time_1d.report.due_at.as_deref(),
        Some("2026-12-06T08:59:59Z")
    );

    //    - Exact 1d Mastered review is late: stays 1, shifts due_at by 1d.
    let at_1d = mastery::decide(
        "k",
        Status::Mastered,
        "a4",
        &[
            ev("a1", "q1", true, d1, "2026-12-01"),
            ev("a2", "q2", true, d2, "2026-12-02"),
            ev("a3", "q3", true, d3, "2026-12-03"),
            ev("a4", "q1", true, "2026-12-04T09:00:00Z", "2026-12-04"),
        ],
        0,
        Some(d1),
        None,
        None,
        1,
        Some(d3),
        Some(d3),
    )
    .unwrap();
    assert_eq!(at_1d.next_review_interval_days, None);
    assert_eq!(at_1d.report.review_interval_days, 1);
    assert_eq!(at_1d.report.due_at.as_deref(), Some("2026-12-05T09:00:00Z"));

    // 2. Store E2E at review_interval_days == 1:
    //    mastery_set_review_interval, evaluate_concept, list_due_for_review, due_for_review.cypher,
    //    on-time doubling 1 -> 2, and apply_due_reviews.
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);
    submit_ok(&mut st.conn, "q1", "a1", d1, "m1");
    submit_ok(&mut st.conn, "q2", "a2", d2, "m2");
    submit_ok(&mut st.conn, "q3", "a3", d3, "m3");

    let set_r = queries::MASTERY_SET_REVIEW_INTERVAL
        .run_applied(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("review_interval_days", Value::Int(1)),
            ]),
        )
        .unwrap();
    assert_eq!(col(&set_r, 0, "review_interval_days"), &Value::Int(1));

    let rep = mastery::evaluate_concept(&mut st.conn, "k", d3).unwrap();
    assert_eq!(rep.status, Status::Mastered);
    assert_eq!(rep.review_interval_days, 1);
    assert_eq!(rep.due_at.as_deref(), Some("2026-12-04T09:00:00Z"));

    let before_1d = "2026-12-04T08:59:59Z";
    assert!(
        mastery::list_due_for_review(&mut st.conn, before_1d)
            .unwrap()
            .is_empty()
    );
    assert!(
        queries::DUE_FOR_REVIEW
            .run(
                &mut st.conn,
                params([("now", s(before_1d)), ("subject_id", Value::Null)])
            )
            .unwrap()
            .rows
            .is_empty()
    );

    let exact_1d = "2026-12-04T09:00:00Z";
    let due_rust = mastery::list_due_for_review(&mut st.conn, exact_1d).unwrap();
    assert_eq!(due_rust.len(), 1);
    assert_eq!(due_rust[0].id, "k");
    assert_eq!(due_rust[0].review_interval_days, 1);
    assert_eq!(due_rust[0].due_at, exact_1d);

    let due_cypher = queries::DUE_FOR_REVIEW
        .run(
            &mut st.conn,
            params([("now", s(exact_1d)), ("subject_id", Value::Null)]),
        )
        .unwrap();
    assert_eq!(due_cypher.rows.len(), 1);
    assert_eq!(col(&due_cypher, 0, "id"), &s("k"));
    assert_eq!(col(&due_cypher, 0, "review_interval_days"), &Value::Int(1));

    // On-time answer while review_interval_days == 1 doubles 1 -> 2.
    let dbl = submit_ok(&mut st.conn, "q1", "a4", "2026-12-04T08:00:00Z", "m4");
    let e_dbl = dbl.evaluation.unwrap();
    assert_eq!(e_dbl.report.review_interval_days, 2);
    assert_eq!(e_dbl.report.due_at.as_deref(), Some("2026-12-06T08:00:00Z"));

    // Reset back to 1 via query and apply_due_reviews at exact 1d after a4.
    queries::MASTERY_SET_REVIEW_INTERVAL
        .run_applied(
            &mut st.conn,
            params([
                ("concept_id", s("k")),
                ("review_interval_days", Value::Int(1)),
            ]),
        )
        .unwrap();
    let trs =
        mastery::apply_due_reviews(&mut st.conn, "2026-12-05T08:00:00Z", |_| "m-due-1d".into())
            .unwrap();
    assert_eq!(trs.len(), 1);
    assert_eq!(trs[0].from, Status::Mastered);
    assert_eq!(trs[0].to, Status::Due);
    assert!(trs[0].reason.contains("1d"), "reason={}", trs[0].reason);
}

#[test]
fn late_mastered_review_and_due_recovery_at_six_days_keep_six() {
    let mut st = store();
    add_questions(&mut st.conn, "k", &["q1", "q2", "q3"]);

    submit_ok(&mut st.conn, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
    submit_ok(&mut st.conn, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
    submit_ok(&mut st.conn, "q3", "a3", "2026-12-03T09:00:00Z", "m3");

    // One on-time review doubles interval 3 -> 6, setting due_at = Dec 11 09:00Z.
    let dbl = submit_ok(&mut st.conn, "q1", "a4", "2026-12-05T09:00:00Z", "m4");
    let e_dbl = dbl.evaluation.unwrap();
    assert_eq!(e_dbl.report.review_interval_days, 6);
    assert_eq!(e_dbl.report.due_at.as_deref(), Some("2026-12-11T09:00:00Z"));

    // Late Mastered review at exact due timestamp (Dec 11): keeps 6 (not reset to 3, not 12).
    let at_due = submit_ok(&mut st.conn, "q2", "a5", "2026-12-11T09:00:00Z", "m5");
    let e_at_due = at_due.evaluation.unwrap();
    assert_eq!(e_at_due.report.status, Status::Mastered);
    assert!(e_at_due.transition.is_none());
    assert_eq!(e_at_due.report.review_interval_days, 6);
    assert_eq!(
        e_at_due.report.due_at.as_deref(),
        Some("2026-12-17T09:00:00Z")
    );

    // Late Mastered review past due timestamp (Dec 18 > Dec 17) while still Mastered: keeps 6.
    let past_due = submit_ok(&mut st.conn, "q3", "a6", "2026-12-18T09:00:00Z", "m6");
    let e_past = past_due.evaluation.unwrap();
    assert_eq!(e_past.report.status, Status::Mastered);
    assert!(e_past.transition.is_none());
    assert_eq!(e_past.report.review_interval_days, 6);
    assert_eq!(
        e_past.report.due_at.as_deref(),
        Some("2026-12-24T09:00:00Z")
    );

    // Transition to Due via apply_due_reviews at Dec 24, then recover Due -> Mastered at Dec 25:
    // interval must stay 6 (neither reset to 3 nor doubled to 12).
    let due_trs =
        mastery::apply_due_reviews(&mut st.conn, "2026-12-24T09:00:00Z", |_| "m-due-6".into())
            .unwrap();
    assert_eq!(due_trs.len(), 1);
    assert!(
        due_trs[0].reason.contains("6d"),
        "reason={}",
        due_trs[0].reason
    );

    let rec = submit_ok(&mut st.conn, "q1", "a7", "2026-12-25T09:00:00Z", "m7");
    let e_rec = rec.evaluation.unwrap();
    assert_eq!(e_rec.report.status, Status::Mastered);
    assert_eq!(e_rec.report.review_interval_days, 6);
    assert_eq!(e_rec.report.due_at.as_deref(), Some("2026-12-31T09:00:00Z"));
    let tr_rec = e_rec.transition.unwrap();
    assert_eq!(tr_rec.from, Status::Due);
    assert_eq!(tr_rec.to, Status::Mastered);

    let stored = queries::READ_CONCEPT
        .run(&mut st.conn, params([("id", s("k"))]))
        .unwrap();
    assert_eq!(col(&stored, 0, "status"), &s("mastered"));
    assert_eq!(col(&stored, 0, "review_interval_days"), &Value::Int(6));
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "k", "2026-12-25T09:00:00Z")
            .unwrap()
            .review_interval_days,
        6
    );

    // Subsequent on-time review after recovery (Dec 28 < Dec 31) doubles 6 -> 12.
    let next = submit_ok(&mut st.conn, "q2", "a8", "2026-12-28T09:00:00Z", "m8");
    let e_next = next.evaluation.unwrap();
    assert_eq!(e_next.report.review_interval_days, 12);
    assert_eq!(
        e_next.report.due_at.as_deref(),
        Some("2027-01-09T09:00:00Z")
    );
}

#[test]
fn concurrent_apply_due_reviews_retries_conflicts() {
    // 1. Deterministic conflict retry: apply_due_reviews interleaves on attempt 1 with a
    //    concurrent submit_and_evaluate on another concept (which bumps Meta.seq), forcing a
    //    conflict and retry on attempt 2, and succeeds cleanly.
    {
        let st = store();
        let mut c1 = st.db.connect().unwrap();
        let mut c2 = st.db.connect().unwrap();
        add_questions(&mut c1, "k", &["q1", "q2", "q3"]);
        add_questions(&mut c1, "other", &["qo1"]);
        submit_ok(&mut c1, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
        submit_ok(&mut c1, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
        submit_ok(&mut c1, "q3", "a3", "2026-12-03T09:00:00Z", "m3");

        let mut attempts = 0usize;
        let mut other_res = None;
        let trs = mastery::apply_due_reviews(&mut c1, "2026-12-06T09:00:00Z", |cid| {
            attempts += 1;
            if attempts == 1 {
                other_res = Some(mastery::submit_and_evaluate(
                    &mut c2,
                    "qo1",
                    "ao-race",
                    "17",
                    "2026-12-06T08:00:00Z",
                    "mo-race",
                ));
            }
            format!("due-{cid}-{attempts}")
        })
        .unwrap();
        assert!(other_res.unwrap().is_ok());
        assert_eq!(attempts, 2, "expected conflict retry on attempt 2");
        assert_eq!(trs.len(), 1);
        assert_eq!(trs[0].id, "due-k-2");
        assert_eq!(trs[0].to, Status::Due);
        assert_eq!(
            mastery::evaluate_concept(&mut c1, "k", "2026-12-06T09:00:00Z")
                .unwrap()
                .status,
            Status::Due
        );
        assert_eq!(
            mastery::evaluate_concept(&mut c1, "other", "2026-12-06T08:00:00Z")
                .unwrap()
                .status,
            Status::Seen
        );
    }

    // 2. Deterministic conflict retry when two connections race apply_due_reviews for the same
    //    due concept: the loser conflicts, retries on the fresh snapshot, sees no due concepts,
    //    and returns Ok(vec![]) with no duplicate MasteryChange.
    {
        let st = store();
        let mut c1 = st.db.connect().unwrap();
        let mut c2 = st.db.connect().unwrap();
        add_questions(&mut c1, "k", &["q1", "q2", "q3"]);
        submit_ok(&mut c1, "q1", "a1", "2026-12-01T09:00:00Z", "m1");
        submit_ok(&mut c1, "q2", "a2", "2026-12-02T09:00:00Z", "m2");
        submit_ok(&mut c1, "q3", "a3", "2026-12-03T09:00:00Z", "m3");

        let mut c2_trs = None;
        let c1_trs = mastery::apply_due_reviews(&mut c1, "2026-12-06T09:00:00Z", |cid| {
            if c2_trs.is_none() {
                c2_trs = Some(
                    mastery::apply_due_reviews(&mut c2, "2026-12-06T09:00:00Z", |id| {
                        format!("c2-due-{id}")
                    })
                    .unwrap(),
                );
            }
            format!("c1-due-{cid}")
        })
        .unwrap();
        assert_eq!(c2_trs.unwrap().len(), 1);
        assert!(c1_trs.is_empty());
        assert_eq!(
            count(
                &mut c1,
                "MATCH (m:MasteryChange {to: 'due'})-[:OF]->(:Concept {id: 'k'}) RETURN count(m)"
            ),
            1
        );
    }

    // 3. Multi-threaded race: two threads racing apply_due_reviews alongside a third thread
    //    running submit_and_evaluate across 6 barrier-synchronized rounds.
    let st = store();
    let mut c_setup = st.db.connect().unwrap();
    let concepts: Vec<graph::NewConcept> = (0..6)
        .map(|i| graph::NewConcept {
            id: format!("r{i}"),
            name: format!("R{i}"),
            description: "d".into(),
            ..Default::default()
        })
        .collect();
    graph::add_concepts(&mut c_setup, &[], &concepts, NOW).unwrap();
    add_questions(&mut c_setup, "other", &["qo1", "qo2"]);
    for i in 0..6 {
        let cid = format!("r{i}");
        let qs = [format!("qr{i}-1"), format!("qr{i}-2"), format!("qr{i}-3")];
        let qrefs: Vec<&str> = qs.iter().map(String::as_str).collect();
        add_questions(&mut c_setup, &cid, &qrefs);
        submit_ok(
            &mut c_setup,
            &qs[0],
            &format!("ar{i}-1"),
            "2026-12-01T09:00:00Z",
            &format!("mr{i}-1"),
        );
        submit_ok(
            &mut c_setup,
            &qs[1],
            &format!("ar{i}-2"),
            "2026-12-02T09:00:00Z",
            &format!("mr{i}-2"),
        );
        submit_ok(
            &mut c_setup,
            &qs[2],
            &format!("ar{i}-3"),
            "2026-12-03T09:00:00Z",
            &format!("mr{i}-3"),
        );
        queries::MASTERY_SET_REVIEW_INTERVAL
            .run_applied(
                &mut c_setup,
                params([
                    ("concept_id", s(&cid)),
                    ("review_interval_days", Value::Int((i + 1) as i64)),
                ]),
            )
            .unwrap();
    }
    drop(c_setup);

    let barrier = std::sync::Barrier::new(3);
    let (r1, r2, r3) = std::thread::scope(|sc| {
        let h1 = sc.spawn(|| -> keystone::Result<Vec<Transition>> {
            let mut conn = st.db.connect().unwrap();
            let mut out = Vec::new();
            for i in 0..6 {
                barrier.wait();
                let ts = format!("2026-12-{:02}T09:00:00Z", i + 4);
                out.extend(mastery::apply_due_reviews(&mut conn, &ts, |cid| {
                    format!("t1-due-{cid}-{i}")
                })?);
            }
            Ok(out)
        });
        let h2 = sc.spawn(|| -> keystone::Result<Vec<Transition>> {
            let mut conn = st.db.connect().unwrap();
            let mut out = Vec::new();
            for i in 0..6 {
                barrier.wait();
                let ts = format!("2026-12-{:02}T09:00:00Z", i + 4);
                out.extend(mastery::apply_due_reviews(&mut conn, &ts, |cid| {
                    format!("t2-due-{cid}-{i}")
                })?);
            }
            Ok(out)
        });
        let h3 = sc.spawn(|| -> keystone::Result<Vec<Status>> {
            let mut conn = st.db.connect().unwrap();
            let mut out = Vec::new();
            for i in 0..6 {
                barrier.wait();
                let qid = if i % 2 == 0 { "qo1" } else { "qo2" };
                let ts = format!("2026-12-{:02}T08:00:00Z", i + 4);
                let sub = mastery::submit_and_evaluate(
                    &mut conn,
                    qid,
                    &format!("ao-{i}"),
                    "17",
                    &ts,
                    &format!("mo-{i}"),
                )?;
                out.push(sub.evaluation.unwrap().report.status);
            }
            Ok(out)
        });
        (h1.join().unwrap(), h2.join().unwrap(), h3.join().unwrap())
    });
    let t1 = r1.unwrap();
    let t2 = r2.unwrap();
    assert!(r3.is_ok(), "concurrent submit_and_evaluate failed: {r3:?}");
    assert_eq!(t1.len() + t2.len(), 6);

    let mut c_check = st.db.connect().unwrap();
    for i in 0..6 {
        let cid = format!("r{i}");
        assert_eq!(
            mastery::evaluate_concept(&mut c_check, &cid, "2026-12-09T09:00:00Z")
                .unwrap()
                .status,
            Status::Due
        );
        assert_eq!(
            count(
                &mut c_check,
                &format!(
                    "MATCH (m:MasteryChange {{to: 'due'}})-[:OF]->(:Concept {{id: '{cid}'}}) RETURN count(m)"
                )
            ),
            1
        );
    }
    assert_eq!(
        mastery::evaluate_concept(&mut c_check, "other", "2026-12-09T09:00:00Z")
            .unwrap()
            .status,
        Status::Mastered
    );
    assert!(
        mastery::apply_due_reviews(&mut c_check, "2026-12-09T09:00:00Z", |cid| {
            format!("idem-{cid}")
        })
        .unwrap()
        .is_empty()
    );
}

#[test]
fn subject_start_anchors_on_live_concepts_only() {
    let mut st = store();
    add_questions(&mut st.conn, "other", &["q-other"]);
    add_questions(&mut st.conn, "k", &["q-k"]);
    // The store's earliest answer is on `other`; k's own first answer is two days later.
    submit_ok(
        &mut st.conn,
        "q-other",
        "a-other",
        "2026-12-01T08:00:00Z",
        "m-other",
    );
    submit_ok(&mut st.conn, "q-k", "a-k", "2026-12-03T10:00:00Z", "m-k");
    let at = "2026-12-11T10:00:00Z";
    let span = |st: &mut Store| {
        mastery::evaluate_concept(&mut st.conn, "k", at)
            .unwrap()
            .subject_span_secs
    };
    // Dec 1 08:00 -> Dec 11 10:00.
    assert_eq!(span(&mut st), 10 * 86_400 + 7_200);

    // Retiring `other` re-anchors the subject start at k's own earliest (live) answer.
    graph::retire_concept(&mut st.conn, "other", at).unwrap();
    assert_eq!(span(&mut st), 8 * 86_400, "Dec 3 10:00 -> Dec 11 10:00");

    // With no live answers at all the subject start is None, as when the store has no
    // answers: the span is 0 (evaluate_concept is read-only and still works retired).
    graph::retire_concept(&mut st.conn, "k", at).unwrap();
    assert_eq!(span(&mut st), 0);

    // Restoring brings the original anchor back.
    graph::restore_concept(&mut st.conn, "other").unwrap();
    graph::restore_concept(&mut st.conn, "k").unwrap();
    assert_eq!(span(&mut st), 10 * 86_400 + 7_200);
}
