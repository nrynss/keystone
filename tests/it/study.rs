//! T2.4 & T2.5 acceptance: read-only study order (`next_to_study`), mastery/blocker inspection
//! (`why`), and at-risk / load-bearing warnings (`at_risk`, `load_bearing_warnings`), including
//! `queries/next_to_study.cypher`, `queries/why.cypher`, `queries/at_risk.cypher`, and
//! `queries/load_bearing.cypher`.

use std::time::{Duration, Instant};

use super::common::store;
use keystone::Error;
use keystone::grade::{self, Key, NewQuestion};
use keystone::graph::{self, NewConcept};
use keystone::mastery::{
    self, COOLDOWN_HOURS, MASTERED_SCORE, MIN_DISTINCT_DAYS, MIN_DISTINCT_QUESTIONS,
    PRACTISING_SCORE, SPREAD_CAP_DAYS, Status,
};
use keystone::queries::{self, Params, params, s};
use keystone::relate::{Connection, Value};
use keystone::schema::{self, StoreConfig};
use keystone::study;

const T0: &str = "2026-11-01T09:00:00Z";

fn concept(id: &str, name: &str, prerequisites: &[&str]) -> NewConcept {
    NewConcept {
        id: id.into(),
        name: name.into(),
        description: format!("About {name}"),
        prerequisites: prerequisites.iter().map(|p| p.to_string()).collect(),
        materials: Vec::new(),
    }
}

fn add_num_question(conn: &mut Connection, qid: &str, concept_id: &str) {
    let q = NewQuestion {
        id: qid.into(),
        concept_id: concept_id.into(),
        prompt: format!("Prompt for {qid}"),
        choices: vec![],
        key: Key::Numeric {
            value: 42.0,
            tolerance: 0.0,
        },
    };
    grade::create_question(conn, &q, T0).unwrap();
}

fn add_free_text(conn: &mut Connection, qid: &str, concept_id: &str) {
    let q = NewQuestion {
        id: qid.into(),
        concept_id: concept_id.into(),
        prompt: format!("Explain {qid}"),
        choices: vec![],
        key: Key::FreeText {
            rubric: "Correct intuition".into(),
        },
    };
    grade::create_question(conn, &q, T0).unwrap();
}

fn ok_answer(conn: &mut Connection, qid: &str, aid: &str, at: &str, cid: &str) {
    mastery::submit_and_evaluate(conn, qid, aid, "42", at, cid).unwrap();
}

fn wrong_answer(conn: &mut Connection, qid: &str, aid: &str, at: &str, cid: &str) {
    mastery::submit_and_evaluate(conn, qid, aid, "99", at, cid).unwrap();
}

/// Earns `mastered` for `concept_id` using two numeric questions across 3 days and 15 days spread
/// (above the 14-day spread cap so it passes regardless of subject length).
fn earn_mastery(conn: &mut Connection, concept_id: &str, start_day: u32, tag: &str) {
    let q1 = format!("q-{concept_id}-{tag}-1");
    let q2 = format!("q-{concept_id}-{tag}-2");
    add_num_question(conn, &q1, concept_id);
    add_num_question(conn, &q2, concept_id);
    let ts = |day_offset: u32| -> String {
        let total = start_day + day_offset;
        let month = 1 + (total - 1) / 28;
        let day = 1 + (total - 1) % 28;
        format!("2026-{month:02}-{day:02}T10:00:00Z")
    };
    // Distinct days = 3, distinct questions = 2 -> score = 3 + 4 = 7 (< 8)...
    // Add 4th distinct day so score = 4 + 4 = 8 >= MASTERED_SCORE!
    ok_answer(
        conn,
        &q1,
        &format!("a-{tag}-1"),
        &ts(0),
        &format!("m-{tag}-1"),
    );
    ok_answer(
        conn,
        &q2,
        &format!("a-{tag}-2"),
        &ts(1),
        &format!("m-{tag}-2"),
    );
    ok_answer(
        conn,
        &q1,
        &format!("a-{tag}-3"),
        &ts(2),
        &format!("m-{tag}-3"),
    );
    let res = mastery::submit_and_evaluate(
        conn,
        &q2,
        &format!("a-{tag}-4"),
        "42",
        &ts(15),
        &format!("m-{tag}-4"),
    )
    .unwrap();
    assert_eq!(
        res.evaluation.unwrap().report.status,
        Status::Mastered,
        "{concept_id} did not reach mastered"
    );
}

fn count(conn: &mut Connection, cypher: &str) -> i64 {
    match conn.query(cypher).unwrap().rows[0][0] {
        Value::Int(n) => n,
        ref v => panic!("{v:?}"),
    }
}

// 1. Frontier, ranking order, and unlocking ------------------------------------------------------

#[test]
fn next_to_study_ranking_order_and_frontier_unlock() {
    let mut st = store();

    // Graph topology:
    // - slip_low: slipped, 0 dependents, practiced recently (2026-12-04)
    // - due_high: due, 4 dependents (dep_d1, dep_d2, dep_d3, blocked), practiced older (2026-01-16)
    // - due_low: due, 0 dependents, practiced recently (2026-12-04, newer than seen_new)
    // - other_high: not_started, 3 dependents (dep_o1, dep_o2, blocked), never practiced
    // - prac_old: practising, 1 dependent (dep_p1), practiced at 2026-12-01
    // - seen_new: seen, 1 dependent (dep_s1), practiced at 2026-12-03
    // - never_a / never_b: not_started, 1 dependent each, never practiced (tie -> id ASC)
    // - tie_a / tie_b: seen, 1 dependent each, practiced at same timestamp (tie -> id ASC)
    // - blocked: requires both `due_high` and `other_high`, excluded until both are mastered
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("slip_low", "Slip Low", &[]),
            concept("due_high", "Due High", &[]),
            concept("due_low", "Due Low", &[]),
            concept("dep_d1", "Dep D1", &["due_high"]),
            concept("dep_d2", "Dep D2", &["due_high"]),
            concept("dep_d3", "Dep D3", &["dep_d2"]), // transitive dep on due_high (deps=4 with blocked)
            concept("other_high", "Other High", &[]),
            concept("dep_o1", "Dep O1", &["other_high"]),
            concept("dep_o2", "Dep O2", &["other_high"]),
            concept("prac_old", "Practising Old", &[]),
            concept("dep_p1", "Dep P1", &["prac_old"]),
            concept("seen_new", "Seen New", &[]),
            concept("dep_s1", "Dep S1", &["seen_new"]),
            concept("never_b", "Never B", &[]),
            concept("dep_nb", "Dep NB", &["never_b"]),
            concept("never_a", "Never A", &[]),
            concept("dep_na", "Dep NA", &["never_a"]),
            concept("tie_b", "Tie B", &[]),
            concept("dep_tb", "Dep TB", &["tie_b"]),
            concept("tie_a", "Tie A", &[]),
            concept("dep_ta", "Dep TA", &["tie_a"]),
            concept("blocked", "Blocked", &["due_high", "other_high"]),
        ],
        T0,
    )
    .unwrap();

    // Master `slip_low` early then slip it on 2026-12-04.
    earn_mastery(&mut st.conn, "slip_low", 1, "sl");
    wrong_answer(
        &mut st.conn,
        "q-slip_low-sl-1",
        "a-sl-wrong",
        "2026-12-04T10:00:00Z",
        "m-sl-wrong",
    );

    // Master `due_high` early (last correct 2026-01-16) and `due_low` recently (last correct
    // 2026-12-04, newer than `seen_new`), then mark both due on 2026-12-07 (3 days after due_low).
    earn_mastery(&mut st.conn, "due_high", 1, "dh");
    earn_mastery(&mut st.conn, "due_low", 297, "dl");
    let due_tr = mastery::apply_due_reviews(&mut st.conn, "2026-12-07T10:00:00Z", |id| {
        format!("m-due-{id}")
    })
    .unwrap();
    assert_eq!(due_tr.len(), 2);
    assert!(due_tr.iter().all(|tr| tr.to == Status::Due));

    // `prac_old`: practising, last practiced 2026-12-01
    add_num_question(&mut st.conn, "q-po-1", "prac_old");
    add_num_question(&mut st.conn, "q-po-2", "prac_old");
    ok_answer(
        &mut st.conn,
        "q-po-1",
        "a-po-1",
        "2026-11-30T10:00:00Z",
        "m-po-1",
    );
    ok_answer(
        &mut st.conn,
        "q-po-2",
        "a-po-2",
        "2026-12-01T10:00:00Z",
        "m-po-2",
    );

    // `seen_new`: seen, last practiced 2026-12-03
    add_num_question(&mut st.conn, "q-sn-1", "seen_new");
    ok_answer(
        &mut st.conn,
        "q-sn-1",
        "a-sn-1",
        "2026-12-03T10:00:00Z",
        "m-sn-1",
    );

    // `tie_a` and `tie_b`: seen, same dependents=1, same last_practiced_at 2026-12-02
    add_num_question(&mut st.conn, "q-ta-1", "tie_a");
    ok_answer(
        &mut st.conn,
        "q-ta-1",
        "a-ta-1",
        "2026-12-02T10:00:00Z",
        "m-ta-1",
    );
    add_num_question(&mut st.conn, "q-tb-1", "tie_b");
    ok_answer(
        &mut st.conn,
        "q-tb-1",
        "a-tb-1",
        "2026-12-02T10:00:00Z",
        "m-tb-1",
    );

    // Add a model-graded free_text answer on `other_high` — must NOT count as Keystone practice!
    add_free_text(&mut st.conn, "q-oh-ft", "other_high");
    let ft = grade::submit_answer(
        &mut st.conn,
        "q-oh-ft",
        "a-oh-ft",
        "explanation",
        "2026-12-01T00:00:00Z",
    )
    .unwrap();
    grade::grade_free_text(&mut st.conn, &ft.id, true, "2026-12-01T01:00:00Z").unwrap();

    let now = "2026-12-07T10:00:00Z";
    let items = study::next_to_study(&mut st.conn, now, 50).unwrap();
    let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    // Note: `dep_o1`, `dep_o2`, `dep_p1`, `dep_s1`, `dep_na`, `dep_nb`, `dep_ta`, `dep_tb`,
    // `dep_d1`, `dep_d2`, `dep_d3`, `blocked` all have unmastered prerequisites, so excluded!
    assert_eq!(
        ids,
        [
            "slip_low",   // status = slipped (tier 0), dependents = 0, practiced 2026-12-04
            "due_high",   // status = due (tier 1), dependents = 4, practiced 2026-01-16
            "due_low", // status = due (tier 1), dependents = 0, practiced 2026-12-04 (beats other_high!)
            "other_high", // tier 2, dependents = 3 (dep_o1, dep_o2, blocked), never practiced
            "prac_old", // tier 2, dependents = 1, practiced 2026-12-01
            "tie_a",   // tier 2, dependents = 1, practiced 2026-12-02, id "tie_a" < "tie_b"
            "tie_b",   // tier 2, dependents = 1, practiced 2026-12-02
            "seen_new", // tier 2, dependents = 1, practiced 2026-12-03
            "never_a", // tier 2, dependents = 1, never practiced, id "never_a" < "never_b"
            "never_b", // tier 2, dependents = 1, never practiced
        ]
    );

    // Verify `Slipped` and `Due` StudyItem explanation formatting.
    assert_eq!(
        items[0].explanation,
        "Slip Low, slipped, practised 5 times, 3 days ago"
    );
    assert_eq!(
        items[1].explanation,
        "Dep D3 → rests on → Dep D2 → rests on → Due High, due for review, practised 4 times, 325 days ago"
    );
    assert_eq!(
        items[2].explanation,
        "Due Low, due for review, practised 4 times, 3 days ago"
    );

    // Check free-text isolation on `other_high`: still never practiced by Keystone.
    let oh = &items[3];
    assert_eq!(oh.evidence_count, 0);
    assert_eq!(oh.last_practiced_at, None);
    assert_eq!(oh.days_since_last_practice, None);

    // Raw Cypher (with $subject_id null: every subject, #59) matches the exact same order.
    let raw = queries::NEXT_TO_STUDY
        .run(&mut st.conn, params([("subject_id", Value::Null)]))
        .unwrap();
    let raw_ids: Vec<String> = raw
        .rows
        .iter()
        .map(|r| match &r[0] {
            Value::String(s) => s.to_string(),
            v => panic!("{v:?}"),
        })
        .collect();
    assert_eq!(raw_ids, ids);

    // Limit truncation and limit=0.
    assert!(
        study::next_to_study(&mut st.conn, now, 0)
            .unwrap()
            .is_empty()
    );
    let top3 = study::next_to_study(&mut st.conn, now, 3).unwrap();
    assert_eq!(
        top3.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["slip_low", "due_high", "due_low"]
    );

    // Mastering `other_high` removes it from the frontier and immediately unlocks `dep_o1` and
    // `dep_o2`, while `blocked` (which also requires `due_high`) stays excluded when only 1 of 2
    // prerequisites is mastered!
    earn_mastery(&mut st.conn, "other_high", 10, "oh");
    let after = study::next_to_study(&mut st.conn, "2026-12-10T10:00:00Z", 50).unwrap();
    let after_ids: Vec<&str> = after.iter().map(|i| i.id.as_str()).collect();
    assert!(!after_ids.contains(&"other_high"));
    assert!(after_ids.contains(&"dep_o1"));
    assert!(after_ids.contains(&"dep_o2"));
    assert!(!after_ids.contains(&"blocked"));

    // Recovering `due_high` back to `mastered` removes it and unlocks `dep_d1`, `dep_d2`, AND
    // `blocked` (now that both prerequisites are mastered), while `dep_d3` (which depends on
    // `dep_d2`) remains blocked!
    ok_answer(
        &mut st.conn,
        "q-due_high-dh-1",
        "a-dh-recover",
        "2026-12-10T10:00:00Z",
        "m-dh-recover",
    );
    let after2 = study::next_to_study(&mut st.conn, "2026-12-10T10:00:00Z", 50).unwrap();
    let after2_ids: Vec<&str> = after2.iter().map(|i| i.id.as_str()).collect();
    assert!(!after2_ids.contains(&"due_high"));
    assert!(after2_ids.contains(&"dep_d1"));
    assert!(after2_ids.contains(&"dep_d2"));
    assert!(after2_ids.contains(&"blocked"));
    assert!(!after2_ids.contains(&"dep_d3"));
}

// 2. Non-mutation and read-only safety -----------------------------------------------------------

#[test]
fn next_to_study_and_why_never_mutate_and_work_read_only() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("base", "Base", &[]),
            concept("next", "Next", &["base"]),
        ],
        T0,
    )
    .unwrap();
    // Earn mastery on `base`, then check at a timestamp 30 days later (past the 3-day review
    // interval!) without calling apply_due_reviews: `base` must remain `mastered`.
    earn_mastery(&mut st.conn, "base", 1, "b");
    add_num_question(&mut st.conn, "q-next", "next");
    ok_answer(
        &mut st.conn,
        "q-next",
        "a-next-1",
        "2026-01-20T10:00:00Z",
        "m-next-1",
    );

    let changes_before = count(&mut st.conn, "MATCH (m:MasteryChange) RETURN count(m)");
    let future = "2026-03-01T10:00:00Z";
    let list_rw = study::next_to_study(&mut st.conn, future, 10).unwrap();
    let why_rw = study::why(&mut st.conn, "base", future).unwrap();
    let why_next_rw = study::why(&mut st.conn, "next", future).unwrap();

    assert_eq!(list_rw.len(), 1);
    assert_eq!(list_rw[0].id, "next");
    assert_eq!(why_rw.status, Status::Mastered);
    assert_eq!(
        count(&mut st.conn, "MATCH (m:MasteryChange) RETURN count(m)"),
        changes_before
    );
    drop(st.conn);
    drop(st._db);

    // Reopen strictly read-only and verify identical results.
    let (ro_db, _) = schema::open_read_only(st.dir.path().join("t.rl")).unwrap();
    let mut ro = ro_db.connect().unwrap();
    assert_eq!(study::next_to_study(&mut ro, future, 10).unwrap(), list_rw);
    assert_eq!(study::why(&mut ro, "base", future).unwrap(), why_rw);
    assert_eq!(study::why(&mut ro, "next", future).unwrap(), why_next_rw);
}

// 3. Multi-hop path explanations and recency formatting ------------------------------------------

#[test]
fn path_explanations_and_leaf_formatting() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("fractions", "Fractions", &[]),
            concept("ratios", "Ratios", &["fractions"]),
            concept("rates", "Rates", &["fractions"]),
            concept("speed", "Speed", &["rates"]),
            concept("leaf", "Leaf Topic", &[]),
        ],
        T0,
    )
    .unwrap();

    // `fractions` starts with depth-2 chain Speed -> Rates -> Fractions and depth-1 Ratios -> Fractions.
    add_num_question(&mut st.conn, "q-frac", "fractions");
    ok_answer(
        &mut st.conn,
        "q-frac",
        "a-frac-1",
        "2026-12-01T10:00:00Z",
        "m-frac-1",
    );

    let items = study::next_to_study(&mut st.conn, "2026-12-07T10:00:00Z", 10).unwrap();
    assert_eq!(items.len(), 2);
    let frac = &items[0];
    assert_eq!(frac.id, "fractions");
    assert_eq!(frac.rests_on_path, vec!["Speed", "Rates", "Fractions"]);
    assert_eq!(frac.days_since_last_practice, Some(6));
    assert_eq!(
        frac.explanation,
        "Speed → rests on → Rates → rests on → Fractions, shown once, 6 days ago"
    );

    let leaf = &items[1];
    assert_eq!(leaf.id, "leaf");
    assert!(leaf.rests_on_path.is_empty());
    assert_eq!(leaf.days_since_last_practice, None);
    assert_eq!(leaf.explanation, "Leaf Topic, not started, no answers yet");

    // Remove `speed` -> `rates` and add a diamond shortcut `percent -> ratios -> fractions` plus
    // `percent -> fractions`, so `ratios` and `rates` tie at depth=1, and `ratios` (dependents=1)
    // beats `rates` (dependents=0) and `percent` (dependents=0) to produce the canonical
    // `"Ratios → rests on → Fractions"`.
    graph::remove_requires(&mut st.conn, "speed", "rates").unwrap();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("percent", "Percentages", &["ratios", "fractions"])],
        T0,
    )
    .unwrap();
    let items2 = study::next_to_study(&mut st.conn, "2026-12-07T10:00:00Z", 10).unwrap();
    let frac2 = items2.iter().find(|i| i.id == "fractions").unwrap();
    assert_eq!(frac2.rests_on_path, vec!["Ratios", "Fractions"]);
    assert_eq!(
        frac2.explanation,
        "Ratios → rests on → Fractions, shown once, 6 days ago"
    );

    // Check 0d ("today"), 1d ("1 day ago"), and practiced multiple times + now < last_practiced_at clamp.
    let same_day = study::next_to_study(&mut st.conn, "2026-12-01T20:00:00Z", 10).unwrap();
    let f0 = same_day.iter().find(|i| i.id == "fractions").unwrap();
    assert_eq!(f0.days_since_last_practice, Some(0));
    assert!(f0.explanation.ends_with(", shown once, today"));

    let earlier_now = study::next_to_study(&mut st.conn, "2026-11-30T10:00:00Z", 10).unwrap();
    let f_neg = earlier_now.iter().find(|i| i.id == "fractions").unwrap();
    assert_eq!(f_neg.days_since_last_practice, Some(0));

    let one_day = study::next_to_study(&mut st.conn, "2026-12-02T10:00:00Z", 10).unwrap();
    let f1 = one_day.iter().find(|i| i.id == "fractions").unwrap();
    assert_eq!(f1.days_since_last_practice, Some(1));
    assert!(f1.explanation.ends_with(", shown once, 1 day ago"));

    // Practise twice more (now `practising`, evidence_count = 3).
    add_num_question(&mut st.conn, "q-frac-2", "fractions");
    ok_answer(
        &mut st.conn,
        "q-frac-2",
        "a-frac-2",
        "2026-12-02T10:00:00Z",
        "m-frac-2",
    );
    ok_answer(
        &mut st.conn,
        "q-frac-2",
        "a-frac-3",
        "2026-12-03T10:00:00Z",
        "m-frac-3",
    );
    let prac = study::next_to_study(&mut st.conn, "2026-12-05T10:00:00Z", 10).unwrap();
    let fp = prac.iter().find(|i| i.id == "fractions").unwrap();
    assert_eq!(fp.status, Status::Practising);
    assert_eq!(fp.evidence_count, 3);
    assert_eq!(
        fp.explanation,
        "Ratios → rests on → Fractions, practising, practised 3 times, 2 days ago"
    );
}

#[test]
fn seen_multi_evidence_explanation_and_rests_on_id_tie_breaker() {
    let mut st = store();
    // Insert `dep_z` ("Alpha") before `dep_a` ("Zeta") so name order and insertion order both
    // favour `dep_z`, isolating `Reverse(r.id)` when `(depth, dependents)` ties.
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("root", "Root", &[]),
            concept("dep_z", "Alpha", &["root"]),
            concept("dep_a", "Zeta", &["root"]),
        ],
        T0,
    )
    .unwrap();

    // 1 correct + 1 wrong Keystone answer keeps status at `Seen` with `evidence_count == 2`.
    add_num_question(&mut st.conn, "q-root", "root");
    ok_answer(
        &mut st.conn,
        "q-root",
        "a-r-1",
        "2026-12-01T10:00:00Z",
        "m-r-1",
    );
    wrong_answer(
        &mut st.conn,
        "q-root",
        "a-r-2",
        "2026-12-02T10:00:00Z",
        "m-r-2",
    );

    let items1 = study::next_to_study(&mut st.conn, "2026-12-05T10:00:00Z", 10).unwrap();
    assert_eq!(items1.len(), 1);
    let r1 = &items1[0];
    assert_eq!(r1.status, Status::Seen);
    assert_eq!(r1.evidence_count, 2);
    assert_eq!(r1.rests_on_path, vec!["Zeta", "Root"]);
    assert_eq!(
        r1.explanation,
        "Zeta → rests on → Root, seen, practised 2 times, 3 days ago"
    );

    // Also verify depth-2 `(depth=2, dependents=0)` tie breaks by `Reverse(r.id)`.
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("top_b", "Top B", &["dep_z"]),
            concept("top_a", "Top A", &["dep_a"]),
        ],
        T0,
    )
    .unwrap();
    let items2 = study::next_to_study(&mut st.conn, "2026-12-05T10:00:00Z", 10).unwrap();
    let r2 = items2.iter().find(|i| i.id == "root").unwrap();
    assert_eq!(r2.rests_on_path, vec!["Top A", "Zeta", "Root"]);
    assert_eq!(
        r2.explanation,
        "Top A → rests on → Zeta → rests on → Root, seen, practised 2 times, 3 days ago"
    );
}

// 4. `why` gates across every status, cooldown, and Cartesian isolation ----------------------------

#[test]
fn why_reports_all_gates_across_statuses_and_cooldown() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("p1", "Prereq 1", &[]),
            concept("p2", "Prereq 2", &[]),
            concept("k", "Target Concept", &["p1", "p2"]),
            concept("d1", "Dependent 1", &["k"]),
            concept("d2", "Dependent 2", &["k"]),
        ],
        T0,
    )
    .unwrap();
    add_num_question(&mut st.conn, "q1", "k");
    add_num_question(&mut st.conn, "q2", "k");
    add_free_text(&mut st.conn, "qft", "k");

    // 1) not_started (with one free-text answer that must not count as Keystone evidence)
    let ft =
        grade::submit_answer(&mut st.conn, "qft", "a-ft", "text", "2026-12-01T09:00:00Z").unwrap();
    grade::grade_free_text(&mut st.conn, &ft.id, true, "2026-12-01T09:05:00Z").unwrap();
    let w0 = study::why(&mut st.conn, "k", "2026-12-01T10:00:00Z").unwrap();
    assert_eq!(w0.status, Status::NotStarted);
    assert_eq!(w0.evidence_count, 0);
    assert_eq!(w0.last_practiced_at, None);
    assert_eq!(w0.direct_prerequisites, vec!["p1", "p2"]);
    assert_eq!(w0.required_by, vec!["d1", "d2"]);
    assert_eq!(w0.dependents, 2);
    assert_eq!(w0.gates.distinct_days.current, 0);
    assert_eq!(w0.gates.distinct_days.required, MIN_DISTINCT_DAYS);
    assert!(!w0.gates.distinct_days.met);
    assert_eq!(w0.gates.distinct_questions.current, 0);
    assert_eq!(w0.gates.distinct_questions.required, MIN_DISTINCT_QUESTIONS);
    assert!(!w0.gates.distinct_questions.met);
    assert_eq!(w0.gates.spread.cap_days, SPREAD_CAP_DAYS);
    assert!(!w0.gates.spread.met);
    assert_eq!(w0.gates.score.current, 0);
    assert_eq!(w0.gates.score.required_practising, PRACTISING_SCORE);
    assert_eq!(w0.gates.score.required_mastered, MASTERED_SCORE);
    assert!(!w0.gates.score.practising_met);
    assert!(!w0.gates.score.mastered_met);
    assert!(!w0.gates.cooldown.in_cooldown);
    assert_eq!(w0.gates.cooldown.required_hours, COOLDOWN_HOURS);
    assert_eq!(w0.due_at, None);

    // 2) seen (1st Keystone answer)
    ok_answer(&mut st.conn, "q1", "a1", "2026-12-01T10:00:00Z", "m1");
    let w1 = study::why(&mut st.conn, "k", "2026-12-01T10:00:00Z").unwrap();
    assert_eq!(w1.status, Status::Seen);
    assert_eq!(w1.evidence_count, 1);
    assert_eq!(w1.gates.distinct_days.current, 1);
    assert_eq!(w1.gates.distinct_questions.current, 1);
    assert_eq!(w1.gates.score.current, 3);
    assert!(w1.gates.score.practising_met);
    assert!(!w1.gates.score.mastered_met);
    assert!(!w1.gates.spread.met);

    // 3) practising (2nd Keystone answer, different question and day)
    ok_answer(&mut st.conn, "q2", "a2", "2026-12-02T10:00:00Z", "m2");
    let w2 = study::why(&mut st.conn, "k", "2026-12-02T10:00:00Z").unwrap();
    assert_eq!(w2.status, Status::Practising);
    assert_eq!(w2.evidence_count, 2);
    assert_eq!(w2.gates.distinct_days.current, 2);
    assert!(!w2.gates.distinct_days.met);
    assert_eq!(w2.gates.distinct_questions.current, 2);
    assert!(w2.gates.distinct_questions.met);
    assert_eq!(w2.gates.score.current, 6);
    assert!(!w2.gates.score.mastered_met);
    assert_eq!(w2.gates.spread.current_secs, 86_400);
    // subject_start is 2026-12-01T09:00:00Z -> 25h = 90_000s; 30% = 27_000s.
    assert_eq!(w2.gates.spread.subject_secs, 90_000);
    assert_eq!(w2.gates.spread.required_secs, 27_000);
    assert!(w2.gates.spread.met);

    // 4) mastered (4th day, score = 4 + 4 = 8)
    ok_answer(&mut st.conn, "q1", "a3", "2026-12-03T10:00:00Z", "m3");
    ok_answer(&mut st.conn, "q2", "a4", "2026-12-20T10:00:00Z", "m4");
    let wm = study::why(&mut st.conn, "k", "2026-12-21T10:00:00Z").unwrap();
    assert_eq!(wm.status, Status::Mastered);
    // Verify no Cartesian inflation from 2 prereqs * 2 dependents * 4 answers!
    assert_eq!(wm.evidence_count, 4);
    assert_eq!(wm.gates.distinct_days.current, 4);
    assert!(wm.gates.distinct_days.met);
    assert_eq!(wm.gates.distinct_questions.current, 2);
    assert!(wm.gates.distinct_questions.met);
    assert_eq!(wm.gates.spread.current_secs, 19 * 86_400);
    assert_eq!(wm.gates.spread.subject_secs, 20 * 86_400 + 3600);
    assert_eq!(wm.gates.spread.required_secs, 519_480);
    assert!(wm.gates.spread.met);
    assert_eq!(wm.gates.score.current, 8);
    assert!(wm.gates.score.mastered_met);
    assert_eq!(wm.review_interval_days, 3);
    assert_eq!(wm.due_at.as_deref(), Some("2026-12-23T10:00:00Z"));

    // Far past 47 days of subject history, required_secs caps at SPREAD_CAP_DAYS * 86_400.
    let wm_cap = study::why(&mut st.conn, "k", "2027-02-01T09:00:00Z").unwrap();
    assert_eq!(wm_cap.gates.spread.required_secs, SPREAD_CAP_DAYS * 86_400);
    assert!(wm_cap.gates.spread.met);

    // Concept `s` with enough days, questions, and score, but insufficient spread against an
    // older subject start: `why` exposes `spread.met == false` while other gates are met.
    graph::add_concepts(&mut st.conn, &[], &[concept("s", "Spread Test", &[])], T0).unwrap();
    add_num_question(&mut st.conn, "qs1", "s");
    add_num_question(&mut st.conn, "qs2", "s");
    ok_answer(&mut st.conn, "qs1", "as1", "2026-12-21T09:00:00Z", "ms1");
    ok_answer(&mut st.conn, "qs2", "as2", "2026-12-22T09:00:00Z", "ms2");
    ok_answer(&mut st.conn, "qs1", "as3", "2026-12-23T09:00:00Z", "ms3");
    ok_answer(&mut st.conn, "qs2", "as4", "2026-12-24T09:00:00Z", "ms4");
    let ws_spread = study::why(&mut st.conn, "s", "2026-12-24T09:00:00Z").unwrap();
    assert_eq!(ws_spread.status, Status::Practising);
    assert!(ws_spread.gates.distinct_days.met);
    assert!(ws_spread.gates.distinct_questions.met);
    assert!(ws_spread.gates.score.mastered_met);
    assert_eq!(ws_spread.gates.spread.current_secs, 3 * 86_400);
    assert_eq!(ws_spread.gates.spread.required_secs, 23 * 86_400 * 3 / 10);
    assert!(!ws_spread.gates.spread.met);

    // On-time review while mastered doubles review_interval_days to 6 and shifts due_at.
    ok_answer(&mut st.conn, "q1", "a4b", "2026-12-21T12:00:00Z", "m4b");
    let wm_doubled = study::why(&mut st.conn, "k", "2026-12-21T12:00:00Z").unwrap();
    assert_eq!(wm_doubled.status, Status::Mastered);
    assert_eq!(wm_doubled.review_interval_days, 6);
    assert_eq!(wm_doubled.due_at.as_deref(), Some("2026-12-27T12:00:00Z"));

    // 5) due (after 6-day review interval elapses and apply_due_reviews runs)
    mastery::apply_due_reviews(&mut st.conn, "2026-12-28T00:00:00Z", |id| {
        format!("m-due-{id}")
    })
    .unwrap();
    let wd = study::why(&mut st.conn, "k", "2026-12-28T00:00:00Z").unwrap();
    assert_eq!(wd.status, Status::Due);
    assert_eq!(wd.due_at.as_deref(), Some("2026-12-27T12:00:00Z"));

    // 6) slipped (wrong answer from due -> inside cooldown and after cooldown, interval resets to 3)
    wrong_answer(&mut st.conn, "q1", "a5", "2026-12-28T10:00:00Z", "m5");
    let ws_in = study::why(&mut st.conn, "k", "2026-12-29T10:00:00Z").unwrap();
    assert_eq!(ws_in.status, Status::Slipped);
    assert_eq!(ws_in.review_interval_days, 3);
    assert_eq!(ws_in.due_at, None);
    assert_eq!(ws_in.evidence_count, 6);
    assert_eq!(ws_in.slipped_at.as_deref(), Some("2026-12-28T10:00:00Z"));
    assert!(ws_in.gates.cooldown.in_cooldown);
    assert_eq!(
        ws_in.gates.cooldown.cooldown_until.as_deref(),
        Some("2026-12-30T10:00:00Z")
    );
    assert_eq!(
        ws_in.gates.cooldown.last_slipped_at.as_deref(),
        Some("2026-12-28T10:00:00Z")
    );
    assert_eq!(ws_in.gates.score.slips, 1);
    assert_eq!(ws_in.gates.score.current, 6); // 5 days + 2*2 questions - 3*1 slip
    assert!(!ws_in.gates.score.mastered_met);

    // Exactly at cooldown_until: cooldown expired!
    let ws_after = study::why(&mut st.conn, "k", "2026-12-30T10:00:00Z").unwrap();
    assert_eq!(ws_after.status, Status::Slipped);
    assert!(!ws_after.gates.cooldown.in_cooldown);

    // 7) Slipped -> Mastered recovery: slipped_at, last_slipped_at, and slips == 1 are preserved,
    // cooldown is expired, and due_at reflects the reset 3-day review interval.
    ok_answer(&mut st.conn, "q1", "a6", "2026-12-30T10:00:00Z", "m6");
    let ws_still = study::why(&mut st.conn, "k", "2026-12-30T10:00:00Z").unwrap();
    assert_eq!(ws_still.status, Status::Slipped);
    assert_eq!(ws_still.gates.score.current, 7); // 6 days + 2*2 questions - 3*1 slip

    ok_answer(&mut st.conn, "q2", "a7", "2026-12-31T10:00:00Z", "m7");
    let w_rec = study::why(&mut st.conn, "k", "2026-12-31T10:00:00Z").unwrap();
    assert_eq!(w_rec.status, Status::Mastered);
    assert_eq!(w_rec.slipped_at.as_deref(), Some("2026-12-28T10:00:00Z"));
    assert_eq!(
        w_rec.gates.cooldown.last_slipped_at.as_deref(),
        Some("2026-12-28T10:00:00Z")
    );
    assert_eq!(w_rec.gates.score.slips, 1);
    assert_eq!(w_rec.gates.score.current, 8); // 7 days + 2*2 questions - 3*1 slip
    assert!(!w_rec.gates.cooldown.in_cooldown);
    assert_eq!(w_rec.review_interval_days, 3);
    assert_eq!(w_rec.mastered_at.as_deref(), Some("2026-12-31T10:00:00Z"));
    assert_eq!(
        w_rec.last_correct_at.as_deref(),
        Some("2026-12-31T10:00:00Z")
    );
    assert_eq!(w_rec.due_at.as_deref(), Some("2027-01-03T10:00:00Z"));
}

// 5. Blocking chains, deep chains (> 12), and diamond shortcuts ---------------------------------

#[test]
fn why_blocking_chains_deep_and_diamond_graphs() {
    let mut st = store();
    // Multi-branch graph matching the spec example plus a mastered branch and a diamond shortcut:
    // interest -> percent -> ratios -> fractions (not_started)
    //                             \--> division  (mastered)
    // interest -> algebra -> geometry (not_started)
    // interest -> geometry (diamond shortcut)
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("fractions", "Fractions", &[]),
            concept("division", "Division", &[]),
            concept("ratios", "Ratios", &["fractions", "division"]),
            concept("percent", "Percentages", &["ratios"]),
            concept("geometry", "Geometry", &[]),
            concept("algebra", "Algebra", &["geometry"]),
            concept("interest", "Interest", &["percent", "algebra", "geometry"]),
        ],
        T0,
    )
    .unwrap();
    earn_mastery(&mut st.conn, "division", 1, "div");

    let w = study::why(&mut st.conn, "interest", "2026-12-05T10:00:00Z").unwrap();
    let pre_ids: Vec<&str> = w.prerequisites.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(
        pre_ids,
        [
            "algebra",
            "geometry",
            "percent",
            "ratios",
            "division",
            "fractions"
        ]
    );
    let blk_ids: Vec<&str> = w.blocking.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(
        blk_ids,
        ["algebra", "geometry", "percent", "ratios", "fractions"]
    );
    // Notice `algebra` has direct unmastered prerequisite `geometry` even though both are at depth 1
    // from `interest`! Only `geometry` and `fractions` are frontier unmastered roots.
    assert_eq!(
        w.blocking_chains,
        vec![
            vec!["interest", "geometry"],
            vec!["interest", "percent", "ratios", "fractions"],
        ]
    );

    // Master `fractions` and `geometry`: now `ratios` (whose prereqs `fractions` and `division`
    // are both mastered) and `algebra` (whose prereq `geometry` is mastered) become the new
    // frontier unmastered blockers!
    earn_mastery(&mut st.conn, "fractions", 1, "frac");
    earn_mastery(&mut st.conn, "geometry", 1, "geom");
    let w_mid = study::why(&mut st.conn, "interest", "2026-12-05T10:00:00Z").unwrap();
    assert_eq!(
        w_mid.blocking_chains,
        vec![
            vec!["interest", "algebra"],
            vec!["interest", "percent", "ratios"],
        ]
    );

    // Deep chain (15 nodes: c0 -> c1 -> ... -> c14, depth 14 > 12!).
    let mut chain = Vec::new();
    for i in (0..15).rev() {
        let id = format!("c{i}");
        let name = format!("Concept {i}");
        let prereq = if i < 14 {
            vec![format!("c{}", i + 1)]
        } else {
            vec![]
        };
        chain.push(NewConcept {
            id,
            name,
            description: "chain".into(),
            prerequisites: prereq,
            materials: vec![],
        });
    }
    graph::add_concepts(&mut st.conn, &[], &chain, T0).unwrap();

    let wd = study::why(&mut st.conn, "c0", "2026-12-05T10:00:00Z").unwrap();
    assert_eq!(wd.prerequisites.len(), 14);
    assert_eq!(wd.blocking.len(), 14);
    let expected_chain: Vec<String> = (0..15).map(|i| format!("c{i}")).collect();
    assert_eq!(wd.blocking_chains, vec![expected_chain]);

    // Dense 4 x 9 diamond DAG stays polynomial and fast.
    let mut diamond = Vec::new();
    for l in (0..9).rev() {
        for i in 0..4 {
            let prereqs = if l + 1 < 9 {
                (0..4).map(|j| format!("L{}_{j}", l + 1)).collect()
            } else {
                vec![]
            };
            diamond.push(NewConcept {
                id: format!("L{l}_{i}"),
                name: format!("Layer {l} {i}"),
                description: "diamond".into(),
                prerequisites: prereqs,
                materials: vec![],
            });
        }
    }
    graph::add_concepts(&mut st.conn, &[], &diamond, T0).unwrap();
    let t = Instant::now();
    let w_dia = study::why(&mut st.conn, "L0_0", "2026-12-05T10:00:00Z").unwrap();
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(w_dia.prerequisites.len(), 32);
    assert_eq!(w_dia.blocking_chains.len(), 4);
    for (i, chain) in w_dia.blocking_chains.iter().enumerate() {
        assert_eq!(chain.first().map(String::as_str), Some("L0_0"));
        assert_eq!(
            chain.last().map(String::as_str),
            Some(format!("L8_{i}").as_str())
        );
        assert_eq!(chain.len(), 9);
    }
}

#[test]
fn why_blocking_chains_traverse_mastered_intermediates() {
    let mut st = store();
    // target -> mastered_mid -> due_leaf
    // `mastered_mid` is Mastered while `due_leaf` is Due, so `blocking` contains only `due_leaf`
    // and `build_blocking_chains` must traverse `prerequisites` (`by_id`) across the Mastered
    // intermediate node `mastered_mid` to produce `["target", "mastered_mid", "due_leaf"]`.
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("due_leaf", "Due Leaf", &[]),
            concept("mastered_mid", "Mastered Mid", &["due_leaf"]),
            concept("target", "Target", &["mastered_mid"]),
        ],
        T0,
    )
    .unwrap();

    earn_mastery(&mut st.conn, "due_leaf", 1, "dl");
    earn_mastery(&mut st.conn, "mastered_mid", 10, "mm");
    // At 2026-01-26: `due_leaf` (last_correct 2026-01-16, 3d interval) is due, while
    // `mastered_mid` (last_correct 2026-01-25, 3d interval) stays mastered.
    let due_tr = mastery::apply_due_reviews(&mut st.conn, "2026-01-26T00:00:00Z", |id| {
        format!("m-due-{id}")
    })
    .unwrap();
    assert_eq!(due_tr.len(), 1);
    assert_eq!(due_tr[0].id, "m-due-due_leaf");
    assert_eq!(due_tr[0].to, Status::Due);

    let w = study::why(&mut st.conn, "target", "2026-01-26T00:00:00Z").unwrap();
    assert_eq!(w.direct_prerequisites, vec!["mastered_mid"]);
    assert_eq!(w.prerequisites.len(), 2);
    assert_eq!(w.prerequisites[0].id, "mastered_mid");
    assert_eq!(w.prerequisites[0].status, Status::Mastered);
    assert_eq!(w.prerequisites[1].id, "due_leaf");
    assert_eq!(w.prerequisites[1].status, Status::Due);
    assert_eq!(w.blocking.len(), 1);
    assert_eq!(w.blocking[0].id, "due_leaf");
    assert_eq!(
        w.blocking_chains,
        vec![vec!["target", "mastered_mid", "due_leaf"]]
    );
}

// 6. Error handling ------------------------------------------------------------------------------

#[test]
fn why_and_next_to_study_validate_inputs() {
    let mut st = store();
    graph::add_concepts(&mut st.conn, &[], &[concept("k", "K", &[])], T0).unwrap();

    assert!(matches!(
        study::why(&mut st.conn, "missing", "2026-12-01T09:00:00Z"),
        Err(Error::UnknownConcept(id)) if id == "missing"
    ));

    // Also test direct `queries::WHY` returns 0 rows on missing concept.
    let raw = queries::WHY
        .run(&mut st.conn, params([("id", s("missing"))]))
        .unwrap();
    assert!(raw.rows.is_empty());

    for bad_now in [
        "",
        "2026-12-01",
        "2026-12-01T09:00Z",
        "2026-12-01T09:00:00+05:30",
        "2016-12-31T23:59:60Z",
    ] {
        assert!(
            matches!(
                study::why(&mut st.conn, "k", bad_now),
                Err(Error::BadTimestamp { param, .. }) if param == "now"
            ),
            "why accepted bad timestamp {bad_now}"
        );
        assert!(
            matches!(
                study::next_to_study(&mut st.conn, bad_now, 0),
                Err(Error::BadTimestamp { param, .. }) if param == "now"
            ),
            "next_to_study accepted bad timestamp {bad_now}"
        );
    }
    let _ = Params::new();
}

// 7. Re-blocking on slip/due, empty/all-mastered frontier, and wrong-answer practice ------------

#[test]
fn slipped_or_due_prerequisite_reblocks_dependents_and_read_only_why_shows_chains() {
    let mut st = store();

    // Empty store -> empty frontier.
    assert!(
        study::next_to_study(&mut st.conn, "2026-12-01T09:00:00Z", 10)
            .unwrap()
            .is_empty()
    );

    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("fractions", "Fractions", &[]),
            concept("ratios", "Ratios", &["fractions"]),
            concept("percent", "Percentages", &["ratios"]),
            concept("interest", "Interest", &["percent"]),
            concept("wrong_only", "Wrong Only", &[]),
        ],
        T0,
    )
    .unwrap();

    // Wrong Keystone answer on `not_started` updates `evidence_count` & `last_practiced_at` even
    // though `last_correct_at` stays null.
    add_num_question(&mut st.conn, "q-wo", "wrong_only");
    wrong_answer(
        &mut st.conn,
        "q-wo",
        "a-wo-1",
        "2026-12-02T10:00:00Z",
        "m-wo-1",
    );
    let wo_items = study::next_to_study(&mut st.conn, "2026-12-04T10:00:00Z", 10).unwrap();
    let wo = wo_items.iter().find(|i| i.id == "wrong_only").unwrap();
    assert_eq!(wo.status, Status::NotStarted);
    assert_eq!(wo.evidence_count, 1);
    assert_eq!(
        wo.last_practiced_at.as_deref(),
        Some("2026-12-02T10:00:00Z")
    );
    assert_eq!(wo.days_since_last_practice, Some(2));
    assert_eq!(
        wo.explanation,
        "Wrong Only, not started, shown once, 2 days ago"
    );

    // Master `fractions` and `ratios` so `percent` enters the frontier.
    earn_mastery(&mut st.conn, "fractions", 1, "fr");
    earn_mastery(&mut st.conn, "ratios", 1, "ra");
    let before_slip = study::next_to_study(&mut st.conn, "2026-02-01T10:00:00Z", 10).unwrap();
    assert!(before_slip.iter().any(|i| i.id == "percent"));

    // Now slip `ratios`: `ratios` returns to frontier at priority 0 (`slipped`), and `percent`
    // is removed from the frontier!
    wrong_answer(
        &mut st.conn,
        "q-ratios-ra-1",
        "a-ra-slip",
        "2026-02-02T10:00:00Z",
        "m-ra-slip",
    );
    let after_slip = study::next_to_study(&mut st.conn, "2026-02-03T10:00:00Z", 10).unwrap();
    assert_eq!(after_slip[0].id, "ratios");
    assert_eq!(after_slip[0].status, Status::Slipped);
    assert!(!after_slip.iter().any(|i| i.id == "percent"));

    // Now mark `fractions` as `due`: because `ratios` requires `fractions`, `ratios` also leaves
    // the frontier until `fractions` is re-mastered, and `fractions` (`due`) ranks ahead of
    // `wrong_only` (`not_started`).
    mastery::apply_due_reviews(&mut st.conn, "2026-02-03T10:00:00Z", |id| {
        format!("m-due-{id}")
    })
    .unwrap();
    let with_due = study::next_to_study(&mut st.conn, "2026-02-03T10:00:00Z", 10).unwrap();
    assert_eq!(with_due[0].id, "fractions");
    assert_eq!(with_due[0].status, Status::Due);
    assert!(!with_due.iter().any(|i| i.id == "ratios"));

    // On `interest`, `blocking` includes `percent`, `ratios`, and `fractions`, and
    // `blocking_chains` goes all the way to `fractions` (because `fractions` is `Due`, not
    // `Mastered`). Check on `open_read_only`.
    let w_rw = study::why(&mut st.conn, "interest", "2026-02-03T10:00:00Z").unwrap();
    assert_eq!(
        w_rw.blocking_chains,
        vec![vec!["interest", "percent", "ratios", "fractions"]]
    );
    drop(st.conn);
    drop(st._db);

    let (ro_db, _) = schema::open_read_only(st.dir.path().join("t.rl")).unwrap();
    let mut ro = ro_db.connect().unwrap();
    let w_ro = study::why(&mut ro, "interest", "2026-02-03T10:00:00Z").unwrap();
    assert_eq!(w_ro, w_rw);
    drop(ro);
    drop(ro_db);

    // Recover `fractions` (`due -> mastered`): `ratios` (`slipped`) immediately re-enters the
    // frontier at rank 0. Then recover `ratios` and master `percent`, `interest`, and `wrong_only`
    // -> frontier becomes empty!
    let (rw_db, _) = schema::open(st.dir.path().join("t.rl"), &StoreConfig::default()).unwrap();
    let mut rw = rw_db.connect().unwrap();
    ok_answer(
        &mut rw,
        "q-fractions-fr-1",
        "a-fr-rec",
        "2026-02-04T10:00:00Z",
        "m-fr-rec",
    );
    let after_fr_rec = study::next_to_study(&mut rw, "2026-02-04T11:00:00Z", 10).unwrap();
    assert_eq!(after_fr_rec[0].id, "ratios");
    assert_eq!(after_fr_rec[0].status, Status::Slipped);
    add_num_question(&mut rw, "q-ratios-extra", "ratios");
    ok_answer(
        &mut rw,
        "q-ratios-ra-1",
        "a-ra-rec",
        "2026-02-06T10:00:00Z",
        "m-ra-rec",
    );
    let rec = mastery::submit_and_evaluate(
        &mut rw,
        "q-ratios-extra",
        "a-ra-rec-2",
        "42",
        "2026-02-07T10:00:00Z",
        "m-ra-rec-2",
    )
    .unwrap();
    assert_eq!(rec.evaluation.unwrap().report.status, Status::Mastered);
    earn_mastery(&mut rw, "percent", 1, "pe");
    earn_mastery(&mut rw, "interest", 1, "in");
    earn_mastery(&mut rw, "wrong_only", 1, "wom");
    assert!(
        study::next_to_study(&mut rw, "2026-02-06T12:00:00Z", 10)
            .unwrap()
            .is_empty()
    );
}

// 8. At-risk concepts and load-bearing warnings (T2.5) ------------------------------------------

#[test]
fn at_risk_and_load_bearing_warnings_end_to_end_and_recovery() {
    let mut st = store();
    // `fractions` has 6 dependents: ratios, decimals, rates, percent, speed, algebra.
    // `rates` has a diamond shortcut directly to `fractions` (`rates -> fractions` and
    // `rates -> ratios -> fractions`), so its shortest path to `fractions` has depth 1.
    // `speed` stays `not_started` and `algebra` stays `practising` so both are excluded from
    // `at_risk`. `geometry` is an unrelated mastered concept. `mastered_hub` is a mastered
    // concept with 2 dependents (excluded from load-bearing warnings). `leaf_slip` has 0
    // dependents and slips (excluded from load-bearing warnings).
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("fractions", "Fractions", &[]),
            concept("ratios", "Ratios", &["fractions"]),
            concept("decimals", "Decimals", &["fractions"]),
            concept("percent", "Percentages", &["ratios"]),
            concept("rates", "Rates", &["ratios", "fractions"]),
            concept("speed", "Speed", &["rates"]),
            concept("algebra", "Algebra", &["decimals"]),
            concept("geometry", "Geometry", &[]),
            concept("mastered_hub", "Mastered Hub", &[]),
            concept("hub_a", "Hub A", &["mastered_hub"]),
            concept("hub_b", "Hub B", &["mastered_hub"]),
            concept("leaf_slip", "Leaf Slip", &[]),
        ],
        T0,
    )
    .unwrap();

    for (cid, tag) in [
        ("fractions", "fr"),
        ("ratios", "ra"),
        ("decimals", "de"),
        ("rates", "rt"),
        ("percent", "pe"),
        ("geometry", "ge"),
        ("mastered_hub", "mh"),
        ("leaf_slip", "ls"),
    ] {
        earn_mastery(&mut st.conn, cid, 1, tag);
    }

    // Move `algebra` to `practising` (not mastered).
    add_num_question(&mut st.conn, "q-alg-1", "algebra");
    ok_answer(
        &mut st.conn,
        "q-alg-1",
        "a-alg-1",
        "2026-01-17T10:00:00Z",
        "m-alg-1",
    );
    ok_answer(
        &mut st.conn,
        "q-alg-1",
        "a-alg-2",
        "2026-01-18T10:00:00Z",
        "m-alg-2",
    );
    assert_eq!(
        study::why(&mut st.conn, "algebra", "2026-01-18T10:00:00Z")
            .unwrap()
            .status,
        Status::Practising
    );

    assert!(study::at_risk(&mut st.conn).unwrap().is_empty());
    assert!(
        study::load_bearing_warnings(&mut st.conn)
            .unwrap()
            .is_empty()
    );
    assert!(
        queries::AT_RISK
            .run(&mut st.conn, Params::new())
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        queries::LOAD_BEARING
            .run(&mut st.conn, Params::new())
            .unwrap()
            .rows
            .is_empty()
    );

    // Slip `fractions` and `leaf_slip`.
    wrong_answer(
        &mut st.conn,
        "q-fractions-fr-1",
        "a-fr-slip",
        "2026-02-01T10:00:00Z",
        "m-fr-slip",
    );
    wrong_answer(
        &mut st.conn,
        "q-leaf_slip-ls-1",
        "a-ls-slip",
        "2026-02-01T11:00:00Z",
        "m-ls-slip",
    );

    let expected_risk = vec![
        study::AtRiskConcept {
            id: "ratios".into(),
            name: "Ratios".into(),
            dependents: 3, // percent, rates, speed
            slipped_prerequisites: vec![study::SlippedCause {
                id: "fractions".into(),
                name: "Fractions".into(),
                slipped_at: Some("2026-02-01T10:00:00Z".into()),
                depth: 1,
                path: vec!["ratios".into(), "fractions".into()],
            }],
        },
        study::AtRiskConcept {
            id: "decimals".into(),
            name: "Decimals".into(),
            dependents: 1, // algebra
            slipped_prerequisites: vec![study::SlippedCause {
                id: "fractions".into(),
                name: "Fractions".into(),
                slipped_at: Some("2026-02-01T10:00:00Z".into()),
                depth: 1,
                path: vec!["decimals".into(), "fractions".into()],
            }],
        },
        study::AtRiskConcept {
            id: "rates".into(),
            name: "Rates".into(),
            dependents: 1, // speed
            slipped_prerequisites: vec![study::SlippedCause {
                id: "fractions".into(),
                name: "Fractions".into(),
                slipped_at: Some("2026-02-01T10:00:00Z".into()),
                depth: 1,
                path: vec!["rates".into(), "fractions".into()],
            }],
        },
        study::AtRiskConcept {
            id: "percent".into(),
            name: "Percentages".into(),
            dependents: 0,
            slipped_prerequisites: vec![study::SlippedCause {
                id: "fractions".into(),
                name: "Fractions".into(),
                slipped_at: Some("2026-02-01T10:00:00Z".into()),
                depth: 2,
                path: vec!["percent".into(), "ratios".into(), "fractions".into()],
            }],
        },
    ];
    let risk_rw = study::at_risk(&mut st.conn).unwrap();
    assert_eq!(risk_rw, expected_risk);

    // Direct Cypher query `queries::AT_RISK` returns the exact same mastered dependents & order.
    let raw_risk = queries::AT_RISK.run(&mut st.conn, Params::new()).unwrap();
    let raw_pairs: Vec<(String, i64, String)> = raw_risk
        .rows
        .iter()
        .map(|row| match (&row[0], &row[2], &row[3]) {
            (Value::String(cid), Value::Int(deps), Value::String(sid)) => {
                (cid.to_string(), *deps, sid.to_string())
            }
            other => panic!("unexpected at_risk row: {other:?}"),
        })
        .collect();
    assert_eq!(
        raw_pairs,
        vec![
            ("ratios".into(), 3, "fractions".into()),
            ("decimals".into(), 1, "fractions".into()),
            ("rates".into(), 1, "fractions".into()),
            ("percent".into(), 0, "fractions".into()),
        ]
    );

    // `leaf_slip` (0 dependents) and `mastered_hub` (mastered) are excluded from load-bearing warnings.
    let expected_warnings = vec![study::LoadBearingWarning {
        id: "fractions".into(),
        name: "Fractions".into(),
        status: Status::Slipped,
        dependents: 6,
        message: "Fractions holds up 6 concepts and is slipping.".into(),
    }];
    let lb_rw = study::load_bearing_warnings(&mut st.conn).unwrap();
    assert_eq!(lb_rw, expected_warnings);

    // Verify read-only compatibility on `schema::open_read_only`.
    drop(st.conn);
    drop(st._db);
    let (ro_db, _) = schema::open_read_only(st.dir.path().join("t.rl")).unwrap();
    let mut ro = ro_db.connect().unwrap();
    assert_eq!(study::at_risk(&mut ro).unwrap(), risk_rw);
    assert_eq!(study::load_bearing_warnings(&mut ro).unwrap(), lb_rw);
    assert_eq!(
        queries::AT_RISK
            .run(&mut ro, Params::new())
            .unwrap()
            .rows
            .len(),
        4
    );
    assert_eq!(
        queries::LOAD_BEARING
            .run(&mut ro, Params::new())
            .unwrap()
            .rows
            .len(),
        1
    );
    drop(ro);
    drop(ro_db);

    // Reopen read-write and recover `fractions` after 48h cooldown (needs 3 more distinct days
    // to bring score from 4+4-3=5 back to 7+4-3=8).
    let (rw_db, _) = schema::open(st.dir.path().join("t.rl"), &StoreConfig::default()).unwrap();
    let mut rw = rw_db.connect().unwrap();
    ok_answer(
        &mut rw,
        "q-fractions-fr-1",
        "a-fr-rec-1",
        "2026-02-03T10:00:00Z",
        "m-fr-rec-1",
    );
    ok_answer(
        &mut rw,
        "q-fractions-fr-2",
        "a-fr-rec-2",
        "2026-02-04T10:00:00Z",
        "m-fr-rec-2",
    );
    // Still slipped before reaching score 8.
    assert_eq!(study::at_risk(&mut rw).unwrap().len(), 4);
    assert_eq!(study::load_bearing_warnings(&mut rw).unwrap().len(), 1);

    let rec = mastery::submit_and_evaluate(
        &mut rw,
        "q-fractions-fr-1",
        "a-fr-rec-3",
        "42",
        "2026-02-05T10:00:00Z",
        "m-fr-rec-3",
    )
    .unwrap();
    assert_eq!(rec.evaluation.unwrap().report.status, Status::Mastered);

    assert!(study::at_risk(&mut rw).unwrap().is_empty());
    assert!(study::load_bearing_warnings(&mut rw).unwrap().is_empty());
    assert!(
        queries::AT_RISK
            .run(&mut rw, Params::new())
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        queries::LOAD_BEARING
            .run(&mut rw, Params::new())
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn load_bearing_warnings_singular_due_and_ordering() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("plural_due", "Plural Due", &[]),
            concept("pd1", "PD1", &["plural_due"]),
            concept("pd2", "PD2", &["plural_due"]),
            concept("pd3", "PD3", &["plural_due"]),
            concept("singular_due", "Singular Due", &[]),
            concept("sd1", "SD1", &["singular_due"]),
            concept("singular_slip", "Singular Slip", &[]),
            concept("ss1", "SS1", &["singular_slip"]),
            concept("zero_due", "Zero Due", &[]),
            concept("mastered_hub", "Mastered Hub", &[]),
            concept("mh1", "MH1", &["mastered_hub"]),
            concept("mh2", "MH2", &["mastered_hub"]),
            concept("mh3", "MH3", &["mastered_hub"]),
            concept("mh4", "MH4", &["mastered_hub"]),
        ],
        T0,
    )
    .unwrap();

    // Early mastery (last_correct 2026-01-16 -> due on 2026-01-19).
    earn_mastery(&mut st.conn, "plural_due", 1, "pd");
    earn_mastery(&mut st.conn, "singular_due", 1, "sd");
    earn_mastery(&mut st.conn, "zero_due", 1, "zd");
    // Later mastery (last_correct 2026-01-25 -> still mastered on 2026-01-20).
    earn_mastery(&mut st.conn, "singular_slip", 10, "ss");
    earn_mastery(&mut st.conn, "mastered_hub", 10, "mh");

    let due_tr = mastery::apply_due_reviews(&mut st.conn, "2026-01-20T00:00:00Z", |id| {
        format!("m-due-{id}")
    })
    .unwrap();
    assert_eq!(due_tr.len(), 3);

    wrong_answer(
        &mut st.conn,
        "q-singular_slip-ss-1",
        "a-ss-slip",
        "2026-01-26T10:00:00Z",
        "m-ss-slip",
    );

    let warnings = study::load_bearing_warnings(&mut st.conn).unwrap();
    assert_eq!(
        warnings,
        vec![
            study::LoadBearingWarning {
                id: "plural_due".into(),
                name: "Plural Due".into(),
                status: Status::Due,
                dependents: 3,
                message: "Plural Due holds up 3 concepts and is due for review.".into(),
            },
            study::LoadBearingWarning {
                id: "singular_due".into(),
                name: "Singular Due".into(),
                status: Status::Due,
                dependents: 1,
                message: "Singular Due holds up 1 concept and is due for review.".into(),
            },
            study::LoadBearingWarning {
                id: "singular_slip".into(),
                name: "Singular Slip".into(),
                status: Status::Slipped,
                dependents: 1,
                message: "Singular Slip holds up 1 concept and is slipping.".into(),
            },
        ]
    );

    let raw_lb = queries::LOAD_BEARING
        .run(&mut st.conn, Params::new())
        .unwrap();
    assert_eq!(raw_lb.rows.len(), 3);
    assert_eq!(
        raw_lb
            .rows
            .iter()
            .map(|r| (&r[0], &r[1], &r[2], &r[3]))
            .collect::<Vec<_>>(),
        vec![
            (
                &Value::String("plural_due".into()),
                &Value::String("Plural Due".into()),
                &Value::String("due".into()),
                &Value::Int(3),
            ),
            (
                &Value::String("singular_due".into()),
                &Value::String("Singular Due".into()),
                &Value::String("due".into()),
                &Value::Int(1),
            ),
            (
                &Value::String("singular_slip".into()),
                &Value::String("Singular Slip".into()),
                &Value::String("slipped".into()),
                &Value::Int(1),
            ),
        ]
    );
    assert_eq!(raw_lb.rows[0][4], Value::Null);
    assert_eq!(raw_lb.rows[1][4], Value::Null);
    assert!(
        format!("{:?}", raw_lb.rows[2][4]).contains("2026-01-26T10:00:00"),
        "{:?}",
        raw_lb.rows[2][4]
    );
    assert_ne!(raw_lb.rows[0][5], Value::Null);
    assert_ne!(raw_lb.rows[1][5], Value::Null);
    assert_ne!(raw_lb.rows[2][5], Value::Null);

    drop(st.conn);
    drop(st._db);
    let (ro_db, _) = schema::open_read_only(st.dir.path().join("t.rl")).unwrap();
    let mut ro = ro_db.connect().unwrap();
    assert_eq!(study::load_bearing_warnings(&mut ro).unwrap(), warnings);
    assert_eq!(
        queries::LOAD_BEARING
            .run(&mut ro, Params::new())
            .unwrap()
            .rows,
        raw_lb.rows
    );
}

#[test]
fn at_risk_excludes_due_prereqs_and_non_mastered_dependents() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("due_root", "Due Root", &[]),
            concept("due_child_mastered", "Due Child Mastered", &["due_root"]),
            concept("slip_root", "Slip Root", &[]),
            concept("dep_not_started", "Dep Not Started", &["slip_root"]),
            concept("dep_seen", "Dep Seen", &["slip_root"]),
            concept("dep_practising", "Dep Practising", &["slip_root"]),
            concept("dep_due", "Dep Due", &["slip_root"]),
            concept("dep_mastered", "Dep Mastered", &["slip_root"]),
        ],
        T0,
    )
    .unwrap();

    // Early mastery (last_correct 2026-01-16 -> due on 2026-01-20).
    earn_mastery(&mut st.conn, "due_root", 1, "dr");
    earn_mastery(&mut st.conn, "dep_due", 1, "dd");
    // Later mastery (last_correct 2026-01-25 -> stays mastered on 2026-01-20).
    earn_mastery(&mut st.conn, "due_child_mastered", 10, "dcm");
    earn_mastery(&mut st.conn, "dep_mastered", 10, "dm");
    earn_mastery(&mut st.conn, "slip_root", 10, "sr");

    let due_tr = mastery::apply_due_reviews(&mut st.conn, "2026-01-20T00:00:00Z", |id| {
        format!("m-due-{id}")
    })
    .unwrap();
    assert_eq!(due_tr.len(), 2);
    assert_eq!(
        study::why(&mut st.conn, "due_root", "2026-01-20T00:00:00Z")
            .unwrap()
            .status,
        Status::Due
    );
    assert_eq!(
        study::why(&mut st.conn, "dep_due", "2026-01-20T00:00:00Z")
            .unwrap()
            .status,
        Status::Due
    );

    // Move `dep_seen` to `Status::Seen` and `dep_practising` to `Status::Practising`.
    add_num_question(&mut st.conn, "q-dep-seen", "dep_seen");
    ok_answer(
        &mut st.conn,
        "q-dep-seen",
        "a-dep-seen-1",
        "2026-01-20T10:00:00Z",
        "m-dep-seen-1",
    );
    assert_eq!(
        study::why(&mut st.conn, "dep_seen", "2026-01-20T10:00:00Z")
            .unwrap()
            .status,
        Status::Seen
    );

    add_num_question(&mut st.conn, "q-dep-prac", "dep_practising");
    ok_answer(
        &mut st.conn,
        "q-dep-prac",
        "a-dep-prac-1",
        "2026-01-20T10:00:00Z",
        "m-dep-prac-1",
    );
    ok_answer(
        &mut st.conn,
        "q-dep-prac",
        "a-dep-prac-2",
        "2026-01-21T10:00:00Z",
        "m-dep-prac-2",
    );
    assert_eq!(
        study::why(&mut st.conn, "dep_practising", "2026-01-21T10:00:00Z")
            .unwrap()
            .status,
        Status::Practising
    );

    // `due_root` is `Status::Due` with a `Mastered` dependent (`due_child_mastered`), which must
    // trigger a load-bearing warning but MUST NOT trigger `study::at_risk` or `queries::AT_RISK`.
    let due_lb = study::load_bearing_warnings(&mut st.conn).unwrap();
    assert_eq!(due_lb.len(), 1);
    assert_eq!(due_lb[0].id, "due_root");
    assert_eq!(due_lb[0].status, Status::Due);
    assert!(study::at_risk(&mut st.conn).unwrap().is_empty());
    assert!(
        queries::AT_RISK
            .run(&mut st.conn, Params::new())
            .unwrap()
            .rows
            .is_empty()
    );

    // Now slip `slip_root`: only `dep_mastered` is returned; `NotStarted`, `Seen`, `Practising`,
    // and `Due` dependents (plus `due_child_mastered` under `due_root`) are all excluded by both
    // `study::at_risk` and `queries::AT_RISK`.
    wrong_answer(
        &mut st.conn,
        "q-slip_root-sr-1",
        "a-sr-slip",
        "2026-01-26T10:00:00Z",
        "m-sr-slip",
    );
    let expected = vec![study::AtRiskConcept {
        id: "dep_mastered".into(),
        name: "Dep Mastered".into(),
        dependents: 0,
        slipped_prerequisites: vec![study::SlippedCause {
            id: "slip_root".into(),
            name: "Slip Root".into(),
            slipped_at: Some("2026-01-26T10:00:00Z".into()),
            depth: 1,
            path: vec!["dep_mastered".into(), "slip_root".into()],
        }],
    }];
    assert_eq!(study::at_risk(&mut st.conn).unwrap(), expected);

    let raw_risk = queries::AT_RISK.run(&mut st.conn, Params::new()).unwrap();
    assert_eq!(raw_risk.rows.len(), 1);
    assert_eq!(raw_risk.rows[0][0], Value::String("dep_mastered".into()));
    assert_eq!(raw_risk.rows[0][2], Value::Int(0));
    assert_eq!(raw_risk.rows[0][3], Value::String("slip_root".into()));

    // Verify `study::at_risk` still resolves `slipped_at` via `READ_CONCEPT` fallback if a slipped
    // concept's stored `dependents` count were ever out of sync (e.g., 0, so omitted from
    // `LOAD_BEARING`).
    st.conn.begin().unwrap();
    st.conn
        .query("MATCH (c:Concept {id: 'slip_root'}) SET c.dependents = 0")
        .unwrap();
    assert_eq!(study::at_risk(&mut st.conn).unwrap(), expected);
    st.conn.rollback().unwrap();
}

#[test]
fn at_risk_deep_chain_dense_diamond_and_multiple_slipped_causes() {
    // 1) Deep 15-node chain (depth 14 > 12).
    let mut st_chain = store();
    let mut chain = Vec::new();
    for i in (0..15).rev() {
        let prereq = if i < 14 {
            vec![format!("c{}", i + 1)]
        } else {
            vec![]
        };
        chain.push(NewConcept {
            id: format!("c{i}"),
            name: format!("Concept {i}"),
            description: "chain".into(),
            prerequisites: prereq,
            materials: vec![],
        });
    }
    graph::add_concepts(&mut st_chain.conn, &[], &chain, T0).unwrap();
    earn_mastery(&mut st_chain.conn, "c14", 1, "c14");
    earn_mastery(&mut st_chain.conn, "c7", 1, "c7");
    earn_mastery(&mut st_chain.conn, "c0", 1, "c0");
    wrong_answer(
        &mut st_chain.conn,
        "q-c14-c14-1",
        "a-c14-slip",
        "2026-02-01T10:00:00Z",
        "m-c14-slip",
    );

    let chain_risk = study::at_risk(&mut st_chain.conn).unwrap();
    let expected_c0_path: Vec<String> = (0..15).map(|i| format!("c{i}")).collect();
    let expected_c7_path: Vec<String> = (7..15).map(|i| format!("c{i}")).collect();
    assert_eq!(
        chain_risk,
        vec![
            study::AtRiskConcept {
                id: "c7".into(),
                name: "Concept 7".into(),
                dependents: 7,
                slipped_prerequisites: vec![study::SlippedCause {
                    id: "c14".into(),
                    name: "Concept 14".into(),
                    slipped_at: Some("2026-02-01T10:00:00Z".into()),
                    depth: 7,
                    path: expected_c7_path,
                }],
            },
            study::AtRiskConcept {
                id: "c0".into(),
                name: "Concept 0".into(),
                dependents: 0,
                slipped_prerequisites: vec![study::SlippedCause {
                    id: "c14".into(),
                    name: "Concept 14".into(),
                    slipped_at: Some("2026-02-01T10:00:00Z".into()),
                    depth: 14,
                    path: expected_c0_path,
                }],
            },
        ]
    );
    // Bounded Cypher query caps at depth 12, so it sees `c7` (depth 7) but not `c0` (depth 14).
    let cypher_chain = queries::AT_RISK
        .run(&mut st_chain.conn, Params::new())
        .unwrap();
    assert_eq!(cypher_chain.rows.len(), 1);
    assert_eq!(cypher_chain.rows[0][0], Value::String("c7".into()));

    // 2) Dense 4 x 9 diamond DAG stays polynomial and fast.
    let mut st_dia = store();
    let mut diamond = Vec::new();
    for l in (0..9).rev() {
        for i in 0..4 {
            let prereqs = if l + 1 < 9 {
                (0..4).map(|j| format!("l{}_{j}", l + 1)).collect()
            } else {
                vec![]
            };
            diamond.push(NewConcept {
                id: format!("l{l}_{i}"),
                name: format!("Layer {l} {i}"),
                description: "diamond".into(),
                prerequisites: prereqs,
                materials: vec![],
            });
        }
    }
    graph::add_concepts(&mut st_dia.conn, &[], &diamond, T0).unwrap();
    earn_mastery(&mut st_dia.conn, "l8_0", 1, "l80");
    earn_mastery(&mut st_dia.conn, "l0_0", 1, "l00");
    wrong_answer(
        &mut st_dia.conn,
        "q-l8_0-l80-1",
        "a-l80-slip",
        "2026-02-01T10:00:00Z",
        "m-l80-slip",
    );

    let t = Instant::now();
    let dia_risk = study::at_risk(&mut st_dia.conn).unwrap();
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(dia_risk.len(), 1);
    assert_eq!(dia_risk[0].id, "l0_0");
    assert_eq!(dia_risk[0].slipped_prerequisites.len(), 1);
    let cause = &dia_risk[0].slipped_prerequisites[0];
    assert_eq!(cause.id, "l8_0");
    assert_eq!(cause.depth, 8);
    let expected_dia_path: Vec<String> = (0..9).map(|l| format!("l{l}_0")).collect();
    assert_eq!(cause.path, expected_dia_path);

    // Master all remaining 31 concepts in layers 0..8 so `l8_0` has all `4 * 8 = 32` mastered
    // dependents, and verify `queries::AT_RISK` directly runs fast (`FrontierNfa`, no exponential
    // blowup) and returns the exact 32 mastered dependents in order.
    for l in 0..8 {
        for i in 0..4 {
            if l == 0 && i == 0 {
                continue;
            }
            earn_mastery(
                &mut st_dia.conn,
                &format!("l{l}_{i}"),
                1,
                &format!("l{l}{i}"),
            );
        }
    }

    let t_cypher = Instant::now();
    let cypher_dia = queries::AT_RISK
        .run(&mut st_dia.conn, Params::new())
        .unwrap();
    assert!(
        t_cypher.elapsed() < Duration::from_secs(2),
        "queries::AT_RISK took {:?}",
        t_cypher.elapsed()
    );
    let expected_dia_rows: Vec<(String, i64, String)> = (0..8)
        .rev()
        .flat_map(|l| {
            let deps = (l as i64) * 4;
            (0..4).map(move |i| (format!("l{l}_{i}"), deps, "l8_0".to_string()))
        })
        .collect();
    assert_eq!(expected_dia_rows.len(), 32);
    let got_cypher_rows: Vec<(String, i64, String)> = cypher_dia
        .rows
        .iter()
        .map(|row| match (&row[0], &row[2], &row[3]) {
            (Value::String(cid), Value::Int(deps), Value::String(sid)) => {
                (cid.to_string(), *deps, sid.to_string())
            }
            other => panic!("unexpected at_risk row: {other:?}"),
        })
        .collect();
    assert_eq!(got_cypher_rows, expected_dia_rows);

    let t_rust = Instant::now();
    let dia_all_risk = study::at_risk(&mut st_dia.conn).unwrap();
    assert!(
        t_rust.elapsed() < Duration::from_secs(2),
        "study::at_risk took {:?}",
        t_rust.elapsed()
    );
    let got_rust_rows: Vec<(String, i64, String)> = dia_all_risk
        .iter()
        .map(|c| {
            assert_eq!(c.slipped_prerequisites.len(), 1);
            (
                c.id.clone(),
                c.dependents,
                c.slipped_prerequisites[0].id.clone(),
            )
        })
        .collect();
    assert_eq!(got_rust_rows, expected_dia_rows);

    // 3) Multiple slipped prerequisites affecting the same mastered concept, sorted by
    // (depth ASC, id ASC), plus tie-breaking on (dependents DESC, id ASC).
    let mut st_multi = store();
    graph::add_concepts(
        &mut st_multi.conn,
        &[],
        &[
            concept("s_far", "Far Slip", &[]),
            concept("mid", "Mid", &["s_far"]),
            concept("s_b", "Slip B", &[]),
            concept("s_a", "Slip A", &[]),
            concept("top_b", "Top B", &["mid", "s_b", "s_a"]),
            concept("top_a", "Top A", &["s_b"]),
        ],
        T0,
    )
    .unwrap();
    for (cid, tag) in [
        ("s_far", "sf"),
        ("s_b", "sb"),
        ("s_a", "sa"),
        ("top_b", "tb"),
        ("top_a", "ta"),
    ] {
        earn_mastery(&mut st_multi.conn, cid, 1, tag);
    }
    wrong_answer(
        &mut st_multi.conn,
        "q-s_far-sf-1",
        "a-sf-slip",
        "2026-02-01T10:00:00Z",
        "m-sf-slip",
    );
    wrong_answer(
        &mut st_multi.conn,
        "q-s_b-sb-1",
        "a-sb-slip",
        "2026-02-01T11:00:00Z",
        "m-sb-slip",
    );
    wrong_answer(
        &mut st_multi.conn,
        "q-s_a-sa-1",
        "a-sa-slip",
        "2026-02-01T12:00:00Z",
        "m-sa-slip",
    );

    let multi_risk = study::at_risk(&mut st_multi.conn).unwrap();
    assert_eq!(
        multi_risk,
        vec![
            study::AtRiskConcept {
                id: "top_a".into(),
                name: "Top A".into(),
                dependents: 0,
                slipped_prerequisites: vec![study::SlippedCause {
                    id: "s_b".into(),
                    name: "Slip B".into(),
                    slipped_at: Some("2026-02-01T11:00:00Z".into()),
                    depth: 1,
                    path: vec!["top_a".into(), "s_b".into()],
                }],
            },
            study::AtRiskConcept {
                id: "top_b".into(),
                name: "Top B".into(),
                dependents: 0,
                slipped_prerequisites: vec![
                    study::SlippedCause {
                        id: "s_a".into(),
                        name: "Slip A".into(),
                        slipped_at: Some("2026-02-01T12:00:00Z".into()),
                        depth: 1,
                        path: vec!["top_b".into(), "s_a".into()],
                    },
                    study::SlippedCause {
                        id: "s_b".into(),
                        name: "Slip B".into(),
                        slipped_at: Some("2026-02-01T11:00:00Z".into()),
                        depth: 1,
                        path: vec!["top_b".into(), "s_b".into()],
                    },
                    study::SlippedCause {
                        id: "s_far".into(),
                        name: "Far Slip".into(),
                        slipped_at: Some("2026-02-01T10:00:00Z".into()),
                        depth: 2,
                        path: vec!["top_b".into(), "mid".into(), "s_far".into()],
                    },
                ],
            },
        ]
    );

    // Master then slip `mid` as well: `top_b` gets both `mid` (depth 1) and `s_far` (depth 2).
    earn_mastery(&mut st_multi.conn, "mid", 1, "mid");
    wrong_answer(
        &mut st_multi.conn,
        "q-mid-mid-1",
        "a-mid-slip",
        "2026-02-01T13:00:00Z",
        "m-mid-slip",
    );
    let multi_risk_with_mid = study::at_risk(&mut st_multi.conn).unwrap();
    let multi_ids: Vec<&str> = multi_risk_with_mid.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(multi_ids, ["top_a", "top_b"]);
    let top_b_causes: Vec<(&str, i64)> = multi_risk_with_mid[1]
        .slipped_prerequisites
        .iter()
        .map(|c| (c.id.as_str(), c.depth))
        .collect();
    assert_eq!(
        top_b_causes,
        vec![("mid", 1), ("s_a", 1), ("s_b", 1), ("s_far", 2)]
    );

    let cypher_multi = queries::AT_RISK
        .run(&mut st_multi.conn, Params::new())
        .unwrap();
    let cypher_multi_pairs: Vec<(&str, &str)> = cypher_multi
        .rows
        .iter()
        .map(|row| match (&row[0], &row[3]) {
            (Value::String(cid), Value::String(sid)) => (cid.as_ref(), sid.as_ref()),
            other => panic!("unexpected at_risk row: {other:?}"),
        })
        .collect();
    assert_eq!(
        cypher_multi_pairs,
        vec![
            ("top_a", "s_b"),
            ("top_b", "mid"),
            ("top_b", "s_a"),
            ("top_b", "s_b"),
            ("top_b", "s_far"),
        ]
    );
}

#[test]
fn projected_study_matches_applied_reviews_without_writes() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("base", "Base", &[]),
            concept("top", "Top", &["base"]),
        ],
        T0,
    )
    .unwrap();
    earn_mastery(&mut st.conn, "base", 1, "projection");
    let now = "2026-12-07T10:00:00Z";
    let due = mastery::list_due_for_review(&mut st.conn, now).unwrap();
    let ids: Vec<String> = due.iter().map(|d| d.id.clone()).collect();
    let before = count(&mut st.conn, "MATCH (m:MasteryChange) RETURN count(m)");
    let projected = study::next_to_study_projected(&mut st.conn, now, 5, &ids).unwrap();
    assert_eq!(
        count(&mut st.conn, "MATCH (m:MasteryChange) RETURN count(m)"),
        before
    );
    assert_eq!(
        projected.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
        vec!["base"]
    );
    mastery::apply_due_reviews(&mut st.conn, now, |id| format!("due-{id}")).unwrap();
    let applied = study::next_to_study(&mut st.conn, now, 5).unwrap();
    assert_eq!(projected, applied);
}

// Retired concepts --------------------------------------------------------------------------------

#[test]
fn retired_prerequisite_unblocks_frontier_why_and_warnings() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[
            concept("a", "A", &[]),
            concept("b", "B", &["a"]),
            concept("c", "C", &["b"]),
        ],
        T0,
    )
    .unwrap();
    earn_mastery(&mut st.conn, "a", 1, "a1");
    earn_mastery(&mut st.conn, "c", 5, "c1");
    // a slips on its newest answer; b needs it, c (mastered) rests on it through b.
    wrong_answer(
        &mut st.conn,
        "q-a-a1-1",
        "a-slip-a",
        "2026-01-20T10:00:00Z",
        "m-slip-a",
    );
    let before = study::why(&mut st.conn, "b", "2026-01-21T10:00:00Z").unwrap();
    assert_eq!(
        before
            .blocking
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["a"]
    );
    assert!(
        study::at_risk(&mut st.conn)
            .unwrap()
            .iter()
            .any(|r| r.id == "c" && r.slipped_prerequisites.iter().any(|s| s.id == "a"))
    );
    assert!(
        study::load_bearing_warnings(&mut st.conn)
            .unwrap()
            .iter()
            .any(|w| w.id == "a")
    );

    let now = "2026-01-21T10:00:00Z";
    graph::retire_concept(&mut st.conn, "a", now).unwrap();

    // b is ready now: nothing blocks it, and a no longer appears anywhere in the study reads.
    let after = study::why(&mut st.conn, "b", now).unwrap();
    assert!(after.blocking.is_empty());
    assert!(after.prerequisites.is_empty());
    assert!(after.direct_prerequisites.is_empty());
    assert!(!after.retired);
    let next = study::next_to_study(&mut st.conn, now, 10).unwrap();
    let ids: Vec<&str> = next.iter().map(|i| i.id.as_str()).collect();
    assert!(ids.contains(&"b"), "b on the frontier: {ids:?}");
    assert!(!ids.contains(&"a"));
    assert!(study::at_risk(&mut st.conn).unwrap().is_empty());
    assert!(
        !study::load_bearing_warnings(&mut st.conn)
            .unwrap()
            .iter()
            .any(|w| w.id == "a")
    );

    // why on the retired concept itself is a sensible retired report, not unknown.
    let retired = study::why(&mut st.conn, "a", now).unwrap();
    assert!(retired.retired);
    assert_eq!(retired.retired_at.as_deref(), Some(now));
    assert_eq!(retired.status, Status::Slipped, "stored status kept");
    assert!(retired.blocking.is_empty());
    assert!(retired.prerequisites.is_empty());
    assert!(retired.evidence_count > 0, "history is still reported");

    // The dashboard's grouping inputs (the shared list queries) exclude it and its edges.
    let concepts = queries::LIST_CONCEPTS
        .run(&mut st.conn, Default::default())
        .unwrap();
    let concept_ids: Vec<String> = (0..concepts.rows.len())
        .map(|i| match &concepts.rows[i][0] {
            Value::String(v) => v.to_string(),
            v => panic!("{v:?}"),
        })
        .collect();
    assert_eq!(concept_ids, ["b", "c"]);
    let edges = queries::LIST_REQUIRES
        .run(&mut st.conn, Default::default())
        .unwrap();
    assert_eq!(
        edges.rows.len(),
        1,
        "only c -> b survives in the effective graph"
    );
}

#[test]
fn retired_mastered_concept_is_never_due() {
    let mut st = store();
    graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("d", "D", &[]), concept("e", "E", &["d"])],
        T0,
    )
    .unwrap();
    earn_mastery(&mut st.conn, "d", 1, "d1");
    let now = "2026-01-25T10:00:00Z";
    assert!(
        mastery::list_due_for_review(&mut st.conn, now)
            .unwrap()
            .iter()
            .any(|d| d.id == "d")
    );
    graph::retire_concept(&mut st.conn, "d", now).unwrap();
    assert!(
        mastery::list_due_for_review(&mut st.conn, now)
            .unwrap()
            .is_empty()
    );
    let next = study::next_to_study(&mut st.conn, now, 10).unwrap();
    let ids: Vec<&str> = next.iter().map(|i| i.id.as_str()).collect();
    assert!(ids.contains(&"e") && !ids.contains(&"d"), "{ids:?}");
}
