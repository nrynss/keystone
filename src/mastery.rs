//! Mastery ladder and spaced-repetition review intervals earned from Keystone-graded evidence.
//!
//! A concept's status moves one rung per Keystone-graded answer along:
//! `not_started` -> `seen` -> `practising` -> `mastered`, with demotion to `slipped` on a
//! wrong answer from `mastered` or `due`, and transition `mastered` -> `due` via
//! [`apply_due_reviews`] once its review interval elapses. Model-graded (`free_text`) answers
//! never count as evidence and never trigger a mastery change or slip.
//!
//! # Scoring and gates
//!
//! Evidence metrics are computed strictly from stored **correct** Keystone-graded answers
//! (`questions_evidence.cypher`, `grader = 'keystone'`), using each answer's stored local
//! `Answer.day` (never recomputed in Rust):
//!
//! ```text
//! score = distinct_days * 1 + distinct_questions * 2 - slips * 3
//! ```
//!
//! Advancing to [`Status::Mastered`] requires all of:
//! - `score >= MASTERED_SCORE` (8)
//! - `distinct_questions >= MIN_DISTINCT_QUESTIONS` (2)
//! - `distinct_days >= MIN_DISTINCT_DAYS` (3)
//! - `spread_met`: correct answers for this concept (at or before the evaluation timestamp) span
//!   `> 0` seconds and either at least `SPREAD_CAP_DAYS` (14 days = 1,209,600 s) or at least 30%
//!   of the student's elapsed time on the concept's subject (`eval_ts` minus the earliest answer
//!   on a live (non-retired) concept **of that subject**, `mastery_subject_start` with the
//!   concept's subject id; a concept with no subject yet keeps the pre-#59 store-wide start),
//!   checked with exact `i128` rational math. A later subject is therefore never penalised
//!   for an earlier subject's age.
//! - `!in_cooldown`: `eval_ts >= cooldown_until` (where effective `cooldown_until` is the max over
//!   stored `MasteryChange.cooldown_until` values and `Concept.slipped_at + 48h`)

use std::collections::{BTreeSet, HashMap};

use jiff::{SignedDuration, Timestamp};
use relate::{Connection, QueryResult, Value};

use crate::grade::{self, Grader, Submitted};
use crate::queries::{self, params, s, str_list};
use crate::{Error, Result, time};

/// Minimum evidence score required to advance from [`Status::Seen`] to [`Status::Practising`].
pub const PRACTISING_SCORE: i64 = 3;
/// Minimum evidence score required to advance to [`Status::Mastered`].
pub const MASTERED_SCORE: i64 = 8;
/// Minimum distinct questions with a correct Keystone-graded answer required for [`Status::Mastered`].
pub const MIN_DISTINCT_QUESTIONS: i64 = 2;
/// Minimum distinct stored local days with a correct Keystone-graded answer required for [`Status::Mastered`].
pub const MIN_DISTINCT_DAYS: i64 = 3;
/// Cap on the required spread window, in days.
pub const SPREAD_CAP_DAYS: i64 = 14;
/// Post-slip cooldown duration, in hours (2 UTC days).
pub const COOLDOWN_HOURS: i64 = 48;
/// Initial review interval (in days) for new concepts and after a slip.
pub const INITIAL_REVIEW_INTERVAL_DAYS: i64 = 3;
/// Safe upper bound on `review_interval_days` (100 years) so `interval * 86_400` never overflows.
pub const MAX_REVIEW_INTERVAL_DAYS: i64 = 36_500;

const CAP_SECS: i128 = (SPREAD_CAP_DAYS as i128) * 86_400;

/// A concept's position on the mastery ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    NotStarted,
    Seen,
    Practising,
    Mastered,
    Slipped,
    Due,
}

impl Status {
    /// The stored status name in the graph (`not_started`, `seen`, `practising`, `mastered`,
    /// `slipped`, `due`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Status::NotStarted => "not_started",
            Status::Seen => "seen",
            Status::Practising => "practising",
            Status::Mastered => "mastered",
            Status::Slipped => "slipped",
            Status::Due => "due",
        }
    }

    /// Parses a stored status name. [`Error::BadValue`] for anything else.
    pub fn parse(s: &str) -> Result<Status> {
        Ok(match s {
            "not_started" => Status::NotStarted,
            "seen" => Status::Seen,
            "practising" => Status::Practising,
            "mastered" => Status::Mastered,
            "slipped" => Status::Slipped,
            "due" => Status::Due,
            other => {
                return Err(Error::BadValue {
                    field: "status",
                    value: other.to_string(),
                });
            }
        })
    }
}

/// Gate and score evaluation of a concept at a given timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LadderReport {
    pub concept_id: String,
    pub status: Status,
    pub score: i64,
    pub distinct_questions: i64,
    pub distinct_days: i64,
    pub slips: i64,
    pub concept_span_secs: i64,
    pub subject_span_secs: i64,
    pub required_span_secs: i64,
    pub spread_met: bool,
    pub gates_met: bool,
    pub cooldown_until: Option<String>,
    pub in_cooldown: bool,
    pub review_interval_days: i64,
    pub due_at: Option<String>,
}

/// A `mastered` concept whose review interval has elapsed as of the query timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueConcept {
    pub id: String,
    pub name: String,
    pub review_interval_days: i64,
    pub last_correct_at: Option<String>,
    pub mastered_at: Option<String>,
    pub due_at: String,
    pub dependents: i64,
    /// The concept's subject (#59); `None` on a pre-subject store opened read-only.
    pub subject_id: Option<String>,
    pub subject_name: Option<String>,
}

/// A persisted `MasteryChange` written when a graded answer moved the concept to another rung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub id: String,
    pub from: Status,
    pub to: Status,
    pub at: String,
    pub reason: String,
    pub score: i64,
    pub distinct_questions: i64,
    pub distinct_days: i64,
    pub spread_met: bool,
    pub cooldown_until: Option<String>,
    pub evidence: Vec<String>,
    pub linked: i64,
}

/// Result of evaluating the ladder after an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    pub report: LadderReport,
    pub transition: Option<Transition>,
}

/// Result of atomically submitting an answer and evaluating the mastery ladder.
#[derive(Debug, Clone, PartialEq)]
pub struct SubmittedWithMastery {
    pub submitted: Submitted,
    /// `None` for model-graded (`free_text`) answers; `Some` for Keystone-graded answers.
    pub evaluation: Option<Evaluation>,
}

/// One Keystone-graded answer input for [`decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceAnswer {
    pub id: String,
    pub question_id: String,
    pub correct: bool,
    pub answered_at: String,
    pub day: String,
}

/// Planned `MasteryChange` emitted by [`decide`] when a graded answer changes rungs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionPlan {
    pub from: Status,
    pub to: Status,
    pub at: String,
    pub reason: String,
    pub evidence: Vec<String>,
    pub cooldown_until: Option<String>,
}

/// Pure ladder decision produced by [`decide`] for one newly graded Keystone answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub report: LadderReport,
    pub next_status: Status,
    pub transition: Option<TransitionPlan>,
    pub set_last_correct: bool,
    pub set_mastered: bool,
    pub set_slipped: bool,
    pub next_review_interval_days: Option<i64>,
}

/// Pure state-machine and gate decision for one newly graded Keystone answer (`answer_id` in
/// `evidence`). Used by [`evaluate_after_answer`] and directly testable with table-driven inputs.
#[allow(clippy::too_many_arguments)]
pub fn decide(
    concept_id: &str,
    current_status: Status,
    answer_id: &str,
    evidence: &[EvidenceAnswer],
    prior_slips: i64,
    subject_start: Option<&str>,
    history_cooldown_until: Option<&str>,
    slipped_at: Option<&str>,
    review_interval_days: i64,
    last_correct_at: Option<&str>,
    mastered_at: Option<&str>,
) -> Result<Decision> {
    if prior_slips < 0 {
        return Err(Error::BadValue {
            field: "prior_slips",
            value: prior_slips.to_string(),
        });
    }
    if review_interval_days < 1 {
        return Err(Error::BadValue {
            field: "review_interval_days",
            value: review_interval_days.to_string(),
        });
    }
    let parsed = parse_evidence_answers(evidence)?;
    let (trigger_idx, trigger) = parsed
        .iter()
        .enumerate()
        .find(|(_, e)| e.id == answer_id)
        .ok_or_else(|| Error::BadValue {
            field: "answer_id",
            value: answer_id.to_string(),
        })?;
    let at_ts = trigger.answered_at;
    let at_str = at_ts.to_string();
    // Evaluate all stored evidence over a consistent window up to the newest answer timestamp so
    // an out-of-order backdated answer never yields concept_span_secs > subject_span_secs.
    let eval_ts = parsed.iter().map(|e| e.answered_at).max().unwrap_or(at_ts);
    // Newest-answer-wins: a backdated wrong answer never demotes Mastered/Due when a newer
    // Keystone answer exists (breaking timestamp ties by order in `evidence`, i.e., `seq`).
    let is_newest = !parsed.iter().enumerate().any(|(idx, e)| {
        idx != trigger_idx
            && (e.answered_at > at_ts || (e.answered_at == at_ts && idx > trigger_idx))
    });
    let subject_start_ts = subject_start
        .map(|s| parse_utc_str("subject_start", s))
        .transpose()?;
    let history_cooldown_ts = history_cooldown_until
        .map(|s| parse_utc_str("cooldown_until", s))
        .transpose()?;
    let slipped_ts = slipped_at
        .map(|s| parse_utc_str("slipped_at", s))
        .transpose()?;
    let prior_last_correct_ts = last_correct_at
        .map(|s| parse_utc_str("last_correct_at", s))
        .transpose()?;
    let prior_mastered_ts = mastered_at
        .map(|s| parse_utc_str("mastered_at", s))
        .transpose()?;

    let base = compute_report(
        concept_id,
        current_status,
        eval_ts,
        &parsed,
        prior_slips,
        subject_start_ts,
        history_cooldown_ts,
        slipped_ts,
        review_interval_days,
        prior_last_correct_ts,
        prior_mastered_ts,
    )?;
    let mastered_eligible = base.score >= MASTERED_SCORE && base.gates_met && !base.in_cooldown;
    let next_status = match (current_status, trigger.correct) {
        (Status::NotStarted, true) => Status::Seen,
        (Status::NotStarted, false) => Status::NotStarted,
        (Status::Seen, true) if base.score >= PRACTISING_SCORE => Status::Practising,
        (Status::Seen, _) => Status::Seen,
        (Status::Practising, true) if mastered_eligible => Status::Mastered,
        (Status::Practising, _) => Status::Practising,
        (Status::Mastered, true) => Status::Mastered,
        (Status::Mastered, false) if is_newest => Status::Slipped,
        (Status::Mastered, false) => Status::Mastered,
        (Status::Due, true) if mastered_eligible => Status::Mastered,
        (Status::Due, true) => Status::Due,
        (Status::Due, false) if is_newest => Status::Slipped,
        (Status::Due, false) => Status::Due,
        (Status::Slipped, true) if mastered_eligible => Status::Mastered,
        (Status::Slipped, _) => Status::Slipped,
    };

    let transitioned = next_status != current_status;
    let set_last_correct = trigger.correct;
    let set_mastered = transitioned && next_status == Status::Mastered;
    let slipped_now = transitioned && next_status == Status::Slipped;
    let set_slipped = slipped_now || (current_status == Status::Slipped && !trigger.correct);

    let effective_last_correct_ts = if set_last_correct {
        max_opt(prior_last_correct_ts, Some(at_ts))
    } else {
        prior_last_correct_ts
    };
    let effective_mastered_ts = if set_mastered {
        max_opt(prior_mastered_ts, Some(at_ts))
    } else {
        prior_mastered_ts
    };

    let next_review_interval_days = if slipped_now {
        Some(INITIAL_REVIEW_INTERVAL_DAYS)
    } else if current_status == Status::Mastered && trigger.correct && is_newest {
        match prior_last_correct_ts.or(prior_mastered_ts) {
            Some(anchor) => {
                let due_ts = add_interval_days(anchor, review_interval_days)?;
                if at_ts > anchor && at_ts < due_ts {
                    Some(
                        review_interval_days
                            .saturating_mul(2)
                            .min(MAX_REVIEW_INTERVAL_DAYS),
                    )
                } else {
                    None
                }
            }
            None => None,
        }
    } else {
        None
    };
    let effective_interval = next_review_interval_days.unwrap_or(review_interval_days);

    if slipped_now {
        let slips = prior_slips + 1;
        let effective_slipped_ts = max_opt(slipped_ts, Some(at_ts));
        let report = compute_report(
            concept_id,
            Status::Slipped,
            eval_ts,
            &parsed,
            slips,
            subject_start_ts,
            history_cooldown_ts,
            effective_slipped_ts,
            effective_interval,
            effective_last_correct_ts,
            effective_mastered_ts,
        )?;
        let cooldown = add_cooldown(at_ts)?.to_string();
        let reason = format!(
            "wrong Keystone answer `{answer_id}` from {}; {COOLDOWN_HOURS}h cooldown",
            current_status.as_str()
        );
        return Ok(Decision {
            report,
            next_status,
            transition: Some(TransitionPlan {
                from: current_status,
                to: next_status,
                at: at_str,
                reason,
                evidence: vec![answer_id.to_string()],
                cooldown_until: Some(cooldown),
            }),
            set_last_correct,
            set_mastered,
            set_slipped,
            next_review_interval_days,
        });
    }

    if current_status == Status::Slipped && !trigger.correct {
        // Repeated wrong answers while slipped extend the effective 48h cooldown monotonically
        // without writing a duplicate MasteryChange or shrinking an existing later cooldown.
        let effective_slipped_ts = max_opt(slipped_ts, Some(at_ts));
        let report = compute_report(
            concept_id,
            Status::Slipped,
            eval_ts,
            &parsed,
            prior_slips,
            subject_start_ts,
            history_cooldown_ts,
            effective_slipped_ts,
            effective_interval,
            effective_last_correct_ts,
            effective_mastered_ts,
        )?;
        return Ok(Decision {
            report,
            next_status,
            transition: None,
            set_last_correct,
            set_mastered,
            set_slipped,
            next_review_interval_days,
        });
    }

    if transitioned {
        let correct_ids = parsed
            .iter()
            .filter(|e| e.correct)
            .map(|e| e.id.clone())
            .collect();
        let reason = match next_status {
            Status::Seen => format!(
                "correct Keystone answer `{answer_id}`; score {}",
                base.score
            ),
            Status::Practising => format!(
                "correct Keystone answer `{answer_id}`; score {} >= {PRACTISING_SCORE}",
                base.score
            ),
            Status::Mastered => format!(
                "score {} >= {MASTERED_SCORE}, {} questions across {} days, spread met",
                base.score, base.distinct_questions, base.distinct_days
            ),
            _ => unreachable!("only promotions enter this branch"),
        };
        let mut report = base;
        report.status = next_status;
        report.review_interval_days = effective_interval;
        report.due_at = compute_due_at(
            next_status,
            effective_interval,
            effective_last_correct_ts,
            effective_mastered_ts,
        )?;
        return Ok(Decision {
            report,
            next_status,
            transition: Some(TransitionPlan {
                from: current_status,
                to: next_status,
                at: at_str,
                reason,
                evidence: correct_ids,
                cooldown_until: None,
            }),
            set_last_correct,
            set_mastered,
            set_slipped,
            next_review_interval_days,
        });
    }

    let mut report = base;
    report.review_interval_days = effective_interval;
    report.due_at = compute_due_at(
        next_status,
        effective_interval,
        effective_last_correct_ts,
        effective_mastered_ts,
    )?;

    Ok(Decision {
        report,
        next_status,
        transition: None,
        set_last_correct,
        set_mastered,
        set_slipped,
        next_review_interval_days,
    })
}

/// Read-only gate and score report for `concept_id` evaluated at UTC timestamp `at`.
///
/// Only Keystone-graded evidence with `answered_at <= at` is included. Validates `at` with
/// [`time::check_utc`] and fails with [`Error::UnknownConcept`] if the concept does not exist.
pub fn evaluate_concept(conn: &mut Connection, concept_id: &str, at: &str) -> Result<LadderReport> {
    let at_ts = parse_utc_str("at", at)?;
    let subject_start = read_subject_start_for(conn, concept_id)?;
    evaluate_concept_at(conn, concept_id, at_ts, subject_start)
}

/// [`evaluate_concept`] with its subject start already read: the shared body, so a caller
/// evaluating many concepts against one snapshot ([`SubjectStarts`]) pays the subject-start
/// scan once per subject instead of once per concept.
fn evaluate_concept_at(
    conn: &mut Connection,
    concept_id: &str,
    at_ts: Timestamp,
    subject_start: Option<Timestamp>,
) -> Result<LadderReport> {
    let concept = read_concept(conn, concept_id)?;
    let evidence = read_evidence(conn, concept_id)?;
    let history = read_history(conn, concept_id)?;
    compute_report(
        concept_id,
        concept.status,
        at_ts,
        &evidence,
        history.slips,
        subject_start,
        history.cooldown_until,
        concept.slipped_at,
        concept.review_interval_days,
        concept.last_correct_at,
        concept.mastered_at,
    )
}

/// Subject starts for evaluating many concepts against one snapshot (#87).
///
/// The spread gate needs each concept's subject start: the earliest answer on a live concept
/// of the same subject. That is one scan of the subject's answers, so reading it inside
/// [`evaluate_concept`] makes a per-concept loop (the dashboard's panels checklists) cost
/// O(concepts × answers) — measured at ~90% of a panels request on a 133-concept store.
/// This cache reads each subject's start at most once and hands it to
/// [`evaluate_concept_at`]; the reports are identical because a subject start depends only
/// on stored answers and live concepts, neither of which changes while one snapshot is
/// being read (and a caller writing inside a transaction writes no answers). A fresh cache
/// per snapshot: never reuse one across requests or across a commit that stores answers.
#[derive(Debug, Default)]
pub struct SubjectStarts {
    starts: HashMap<Option<String>, Option<Timestamp>>,
}

impl SubjectStarts {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// [`evaluate_concept`] with this cache's subject start for `concept_id`'s subject
    /// (read once per subject, then reused).
    pub fn evaluate(
        &mut self,
        conn: &mut Connection,
        concept_id: &str,
        at: &str,
    ) -> Result<LadderReport> {
        let at_ts = parse_utc_str("at", at)?;
        let subject_id = crate::graph::concept_subject(conn, concept_id)?.map(|s| s.id);
        let subject_start = match self.starts.get(&subject_id) {
            Some(start) => *start,
            None => {
                let start = read_subject_start_for_subject(conn, subject_id.as_deref())?;
                self.starts.insert(subject_id, start);
                start
            }
        };
        evaluate_concept_at(conn, concept_id, at_ts, subject_start)
    }
}

/// Lists all `mastered` concepts whose review interval has elapsed as of `now` (UTC RFC 3339
/// with a `Z`), ordered by overdue elapsed time descending (then concept id ascending).
///
/// Read-only; works on connections opened with [`crate::schema::open_read_only`].
pub fn list_due_for_review(conn: &mut Connection, now: &str) -> Result<Vec<DueConcept>> {
    list_due_for_review_subject(conn, now, None)
}

/// [`list_due_for_review`] restricted to one subject (`None`: every subject, #59).
pub fn list_due_for_review_subject(
    conn: &mut Connection,
    now: &str,
    subject_id: Option<&str>,
) -> Result<Vec<DueConcept>> {
    time::check_utc("now", Some(&s(now)))?;
    let subject_param = match subject_id {
        Some(id) => s(id),
        None => Value::Null,
    };
    let r = queries::DUE_FOR_REVIEW.run(
        conn,
        params([("now", s(now)), ("subject_id", subject_param)]),
    )?;
    let mut out = Vec::with_capacity(r.rows.len());
    for row in 0..r.rows.len() {
        let id = string_at(&r, row, "id")?;
        let name = string_at(&r, row, "name")?;
        let status = Status::parse(&string_at(&r, row, "status")?)?;
        if status != Status::Mastered {
            return Err(Error::BadValue {
                field: "status",
                value: status.as_str().to_string(),
            });
        }
        let review_interval_days = int_at(&r, row, "review_interval_days")?;
        if review_interval_days < 1 {
            return Err(Error::BadValue {
                field: "review_interval_days",
                value: review_interval_days.to_string(),
            });
        }
        let last_correct_ts = opt_ts_at(&r, row, "last_correct_at")?;
        let mastered_ts = opt_ts_at(&r, row, "mastered_at")?;
        let anchor = last_correct_ts
            .or(mastered_ts)
            .ok_or_else(|| Error::BadValue {
                field: "last_correct_at",
                value: "missing anchor".into(),
            })?;
        let due_at = add_interval_days(anchor, review_interval_days)?.to_string();
        let dependents = int_at(&r, row, "dependents")?;
        out.push(DueConcept {
            id,
            name,
            review_interval_days,
            last_correct_at: last_correct_ts.map(|ts| ts.to_string()),
            mastered_at: mastered_ts.map(|ts| ts.to_string()),
            due_at,
            dependents,
            subject_id: opt_string_at(&r, row, "subject_id")?,
            subject_name: opt_string_at(&r, row, "subject_name")?,
        });
    }
    Ok(out)
}

/// Transitions every `mastered` concept whose review interval has elapsed as of `now` (UTC RFC
/// 3339 with a `Z`) to `due`, writing a `MasteryChange` with `evidence: []` for each.
///
/// Runs inside one transaction (retrying on `relate::Error::Conflict` up to
/// [`crate::graph::MAX_ATTEMPTS`] times when no transaction is open, or joining the caller's
/// transaction and rolling the whole transaction back with [`Error::RolledBack`] on failure).
/// `change_id_for` receives each due concept's id and may be called again on conflict retry; each
/// generated id is validated with [`grade::check_id`]. Idempotent: re-running at the same or
/// later `now` returns an empty `Vec`.
pub fn apply_due_reviews(
    conn: &mut Connection,
    now: &str,
    mut change_id_for: impl FnMut(&str) -> String,
) -> Result<Vec<Transition>> {
    time::check_utc("now", Some(&s(now)))?;
    in_tx(conn, |conn| {
        let due = list_due_for_review(conn, now)?;
        // One subject-start scan per subject for the whole transaction (#87): the loop
        // writes only MasteryChange rows, never answers, so a cached start stays exact.
        let mut subject_starts = SubjectStarts::new();
        let mut transitions = Vec::with_capacity(due.len());
        for item in due {
            let change_id = change_id_for(&item.id);
            grade::check_id("mastery_change", &change_id)?;
            let report = subject_starts.evaluate(conn, &item.id, now)?;
            let reason = format!("review interval {}d elapsed", item.review_interval_days);
            let r = queries::RECORD_MASTERY_CHANGE.run(
                conn,
                params([
                    ("id", s(&change_id)),
                    ("concept_id", s(&item.id)),
                    ("to", s(Status::Due.as_str())),
                    ("at", s(now)),
                    ("reason", s(&reason)),
                    ("evidence", str_list(std::iter::empty::<&str>())),
                    ("score", Value::Int(report.score)),
                    ("distinct_questions", Value::Int(report.distinct_questions)),
                    ("distinct_days", Value::Int(report.distinct_days)),
                    ("spread_met", Value::Bool(report.spread_met)),
                    ("cooldown_until", Value::Null),
                ]),
            )?;
            let linked = int_at(&r, 0, "linked")?;
            if linked != 0 {
                return Err(Error::BadValue {
                    field: "linked",
                    value: format!("{linked} != 0"),
                });
            }
            transitions.push(Transition {
                id: change_id,
                from: Status::Mastered,
                to: Status::Due,
                at: now.to_string(),
                reason,
                score: report.score,
                distinct_questions: report.distinct_questions,
                distinct_days: report.distinct_days,
                spread_met: report.spread_met,
                cooldown_until: None,
                evidence: Vec::new(),
                linked,
            });
        }
        Ok(transitions)
    })
}

/// Evaluates the mastery ladder for `concept_id` after `answer_id` was recorded, updating
/// concept timestamps monotonically, updating `review_interval_days` (doubling on an on-time
/// `mastered` review or resetting to [`INITIAL_REVIEW_INTERVAL_DAYS`] on a slip), and writing a
/// `MasteryChange` (with `change_id`) if the status changed.
///
/// Runs inside one transaction: when `conn` has no open transaction, retries on
/// `relate::Error::Conflict` up to [`crate::graph::MAX_ATTEMPTS`] times and rolls back on error;
/// when `conn` already has a caller transaction open, joins it and on error rolls back the
/// caller's whole transaction, returning [`Error::RolledBack`]. Validates `change_id` with
/// [`grade::check_id`]. If `answer_id` is not in Keystone-graded evidence (for instance, a
/// model-graded free-text answer or an answer to another concept), verifies the concept and answer
/// exist and returns a no-op with `transition: None` (or [`Error::BadValue`] if the answer id does
/// not exist).
pub fn evaluate_after_answer(
    conn: &mut Connection,
    concept_id: &str,
    answer_id: &str,
    change_id: &str,
) -> Result<Evaluation> {
    grade::check_id("mastery_change", change_id)?;
    in_tx(conn, |conn| {
        evaluate_after_answer_in_tx(conn, concept_id, answer_id, change_id)
    })
}

fn evaluate_after_answer_in_tx(
    conn: &mut Connection,
    concept_id: &str,
    answer_id: &str,
    change_id: &str,
) -> Result<Evaluation> {
    let concept = read_concept(conn, concept_id)?;
    if concept.retired_at.is_some() {
        // A retired concept earns no mastery and moves no rung; answers to it are refused in
        // `grade::submit_answer` before evaluation. (Read-only `evaluate_concept`, used by
        // `why`, still reports its historical gates.)
        return Err(Error::ConceptRetired(concept_id.to_string()));
    }
    let evidence = read_evidence(conn, concept_id)?;
    let Some(trigger) = evidence.iter().find(|e| e.id == answer_id) else {
        let history = read_history(conn, concept_id)?;
        let subject_start = read_subject_start_for(conn, concept_id)?;
        let answer_ts = find_answer_timestamp(conn, answer_id)?.ok_or_else(|| Error::BadValue {
            field: "answer_id",
            value: format!("unknown answer `{answer_id}`"),
        })?;
        let eval_ts = evidence
            .iter()
            .map(|e| e.answered_at)
            .max()
            .map_or(answer_ts, |m| m.max(answer_ts));
        let report = compute_report(
            concept_id,
            concept.status,
            eval_ts,
            &evidence,
            history.slips,
            subject_start,
            history.cooldown_until,
            concept.slipped_at,
            concept.review_interval_days,
            concept.last_correct_at,
            concept.mastered_at,
        )?;
        return Ok(Evaluation {
            report,
            transition: None,
        });
    };

    let at_str = trigger.answered_at.to_string();
    let history = read_history(conn, concept_id)?;
    let subject_start = read_subject_start_for(conn, concept_id)?;
    let evidence_inputs: Vec<EvidenceAnswer> = evidence
        .iter()
        .map(|e| EvidenceAnswer {
            id: e.id.clone(),
            question_id: e.question_id.clone(),
            correct: e.correct,
            answered_at: e.answered_at.to_string(),
            day: e.day.clone(),
        })
        .collect();
    let subject_start_str = subject_start.map(|ts| ts.to_string());
    let history_cooldown_str = history.cooldown_until.map(|ts| ts.to_string());
    let slipped_at_str = concept.slipped_at.map(|ts| ts.to_string());
    let last_correct_at_str = concept.last_correct_at.map(|ts| ts.to_string());
    let mastered_at_str = concept.mastered_at.map(|ts| ts.to_string());

    let decision = decide(
        concept_id,
        concept.status,
        answer_id,
        &evidence_inputs,
        history.slips,
        subject_start_str.as_deref(),
        history_cooldown_str.as_deref(),
        slipped_at_str.as_deref(),
        concept.review_interval_days,
        last_correct_at_str.as_deref(),
        mastered_at_str.as_deref(),
    )?;

    if decision.set_last_correct || decision.set_mastered || decision.set_slipped {
        queries::MASTERY_TOUCH_TIMESTAMPS.run(
            conn,
            params([
                ("concept_id", s(concept_id)),
                ("at", s(&at_str)),
                ("set_last_correct", Value::Bool(decision.set_last_correct)),
                ("set_mastered", Value::Bool(decision.set_mastered)),
                ("set_slipped", Value::Bool(decision.set_slipped)),
            ]),
        )?;
    }

    if let Some(days) = decision.next_review_interval_days {
        queries::MASTERY_SET_REVIEW_INTERVAL.run(
            conn,
            params([
                ("concept_id", s(concept_id)),
                ("review_interval_days", Value::Int(days)),
            ]),
        )?;
    }

    let transition = if let Some(plan) = decision.transition {
        let cooldown_param = match &plan.cooldown_until {
            Some(cu) => s(cu),
            None => Value::Null,
        };
        let ev_refs: Vec<&str> = plan.evidence.iter().map(String::as_str).collect();
        let r = queries::RECORD_MASTERY_CHANGE.run(
            conn,
            params([
                ("id", s(change_id)),
                ("concept_id", s(concept_id)),
                ("to", s(plan.to.as_str())),
                ("at", s(&plan.at)),
                ("reason", s(&plan.reason)),
                ("evidence", str_list(ev_refs)),
                ("score", Value::Int(decision.report.score)),
                (
                    "distinct_questions",
                    Value::Int(decision.report.distinct_questions),
                ),
                ("distinct_days", Value::Int(decision.report.distinct_days)),
                ("spread_met", Value::Bool(decision.report.spread_met)),
                ("cooldown_until", cooldown_param),
            ]),
        )?;
        let linked = int_at(&r, 0, "linked")?;
        let expected = i64::try_from(plan.evidence.len()).unwrap_or(i64::MAX);
        if linked != expected {
            return Err(Error::BadValue {
                field: "linked",
                value: format!("{linked} != {expected}"),
            });
        }
        Some(Transition {
            id: change_id.to_string(),
            from: plan.from,
            to: plan.to,
            at: plan.at,
            reason: plan.reason,
            score: decision.report.score,
            distinct_questions: decision.report.distinct_questions,
            distinct_days: decision.report.distinct_days,
            spread_met: decision.report.spread_met,
            cooldown_until: plan.cooldown_until,
            evidence: plan.evidence,
            linked,
        })
    } else {
        None
    };

    Ok(Evaluation {
        report: decision.report,
        transition,
    })
}

/// Atomically submits an answer ([`grade::submit_answer`]) and evaluates the mastery ladder
/// ([`evaluate_after_answer`]) in a single transaction.
///
/// With no transaction open on `conn`, begins one, retries on `relate::Error::Conflict` up to
/// [`crate::graph::MAX_ATTEMPTS`] times, and rolls back on any error (never returning a key on
/// rollback). Inside a caller's transaction, joins it (`Ok` returns the key before the caller
/// commits, so the caller must not show it until commit succeeds) and on error rolls back the
/// caller's whole transaction, returning [`Error::RolledBack`]. Validates `change_id` before
/// writing anything. Free-text (`Grader::Model`) answers are recorded with `evaluation: None`.
pub fn submit_and_evaluate(
    conn: &mut Connection,
    question_id: &str,
    answer_id: &str,
    verbatim: &str,
    answered_at: &str,
    change_id: &str,
) -> Result<SubmittedWithMastery> {
    grade::check_id("mastery_change", change_id)?;
    in_tx(conn, |conn| {
        let submitted = grade::submit_answer(conn, question_id, answer_id, verbatim, answered_at)?;
        let evaluation = match submitted.grader {
            Grader::Model => None,
            Grader::Keystone => {
                let q = grade::get_question(conn, question_id)?;
                Some(evaluate_after_answer_in_tx(
                    conn,
                    &q.concept_id,
                    &submitted.id,
                    change_id,
                )?)
            }
        };
        Ok(SubmittedWithMastery {
            submitted,
            evaluation,
        })
    })
}

// Internal helpers -------------------------------------------------------------------------------

struct ConceptState {
    status: Status,
    review_interval_days: i64,
    last_correct_at: Option<Timestamp>,
    mastered_at: Option<Timestamp>,
    slipped_at: Option<Timestamp>,
    retired_at: Option<Timestamp>,
}

struct StoredEvidence {
    id: String,
    question_id: String,
    correct: bool,
    answered_at: Timestamp,
    day: String,
}

struct HistorySummary {
    slips: i64,
    cooldown_until: Option<Timestamp>,
}

fn in_tx<T>(conn: &mut Connection, mut f: impl FnMut(&mut Connection) -> Result<T>) -> Result<T> {
    if conn.in_transaction() {
        return f(conn).map_err(|cause| {
            // The caller's transaction holds any partial writes: roll all of it back.
            if conn.in_transaction() {
                let _ = conn.rollback();
            }
            Error::RolledBack {
                cause: Box::new(cause),
            }
        });
    }
    let mut attempts = 0;
    loop {
        attempts += 1;
        conn.begin()?;
        let result = f(conn).and_then(|v| Ok(conn.commit().map(|_| v)?));
        match result {
            Ok(v) => return Ok(v),
            Err(e) => {
                if conn.in_transaction() {
                    let _ = conn.rollback();
                }
                if matches!(e, Error::Relate(relate::Error::Conflict))
                    && attempts < crate::graph::MAX_ATTEMPTS
                {
                    crate::graph::conflict_backoff(attempts);
                    continue;
                }
                return Err(e);
            }
        }
    }
}

fn parse_utc_str(field: &'static str, value: &str) -> Result<Timestamp> {
    time::check_utc(field, Some(&s(value)))?;
    value.parse::<Timestamp>().map_err(|_| Error::BadTimestamp {
        param: field.into(),
        value: format!("`{value}`"),
    })
}

fn parse_evidence_answers(evidence: &[EvidenceAnswer]) -> Result<Vec<StoredEvidence>> {
    evidence
        .iter()
        .map(|e| {
            Ok(StoredEvidence {
                id: e.id.clone(),
                question_id: e.question_id.clone(),
                correct: e.correct,
                answered_at: parse_utc_str("answered_at", &e.answered_at)?,
                day: e.day.clone(),
            })
        })
        .collect()
}

fn add_cooldown(ts: Timestamp) -> Result<Timestamp> {
    ts.checked_add(SignedDuration::from_hours(COOLDOWN_HOURS))
        .map_err(|_| Error::BadValue {
            field: "cooldown_until",
            value: ts.to_string(),
        })
}

fn add_interval_days(ts: Timestamp, days: i64) -> Result<Timestamp> {
    let secs = days.checked_mul(86_400).ok_or_else(|| Error::BadValue {
        field: "review_interval_days",
        value: days.to_string(),
    })?;
    ts.checked_add(SignedDuration::from_secs(secs))
        .map_err(|_| Error::BadValue {
            field: "due_at",
            value: ts.to_string(),
        })
}

fn compute_due_at(
    status: Status,
    review_interval_days: i64,
    last_correct_at: Option<Timestamp>,
    mastered_at: Option<Timestamp>,
) -> Result<Option<String>> {
    if !matches!(status, Status::Mastered | Status::Due) {
        return Ok(None);
    }
    let Some(anchor) = last_correct_at.or(mastered_at) else {
        return Ok(None);
    };
    Ok(Some(
        add_interval_days(anchor, review_interval_days)?.to_string(),
    ))
}

fn max_opt(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_report(
    concept_id: &str,
    status: Status,
    at_ts: Timestamp,
    evidence: &[StoredEvidence],
    slips: i64,
    subject_start: Option<Timestamp>,
    history_cooldown: Option<Timestamp>,
    slipped_at: Option<Timestamp>,
    review_interval_days: i64,
    last_correct_at: Option<Timestamp>,
    mastered_at: Option<Timestamp>,
) -> Result<LadderReport> {
    if review_interval_days < 1 {
        return Err(Error::BadValue {
            field: "review_interval_days",
            value: review_interval_days.to_string(),
        });
    }
    let mut distinct_questions = BTreeSet::new();
    let mut distinct_days = BTreeSet::new();
    let mut min_correct_ts: Option<Timestamp> = None;
    let mut max_correct_ts: Option<Timestamp> = None;

    for e in evidence {
        if !e.correct || e.answered_at > at_ts {
            continue;
        }
        distinct_questions.insert(e.question_id.as_str());
        distinct_days.insert(e.day.as_str());
        min_correct_ts = Some(min_correct_ts.map_or(e.answered_at, |m| m.min(e.answered_at)));
        max_correct_ts = Some(max_correct_ts.map_or(e.answered_at, |m| m.max(e.answered_at)));
    }

    let dq = distinct_questions.len() as i64;
    let dd = distinct_days.len() as i64;
    let score = dd + dq * 2 - slips * 3;

    let concept_span_secs = match (min_correct_ts, max_correct_ts) {
        (Some(min_ts), Some(max_ts)) => (max_ts - min_ts).as_secs().max(0),
        _ => 0,
    };
    let subject_span_secs = match subject_start {
        Some(first) => (at_ts - first).as_secs().max(0),
        None => 0,
    };

    let c_span = i128::from(concept_span_secs);
    let s_span = i128::from(subject_span_secs);
    let spread_met = c_span > 0 && (c_span >= CAP_SECS || c_span * 10 >= s_span * 3);
    let required_span_secs = ((s_span * 3 + 9) / 10).min(CAP_SECS) as i64;

    let gates_met = dq >= MIN_DISTINCT_QUESTIONS && dd >= MIN_DISTINCT_DAYS && spread_met;

    let slip_cooldown = slipped_at.map(add_cooldown).transpose()?;
    let cooldown_ts = max_opt(history_cooldown, slip_cooldown);
    let in_cooldown = cooldown_ts.is_some_and(|cu| at_ts < cu);
    let due_at = compute_due_at(status, review_interval_days, last_correct_at, mastered_at)?;

    Ok(LadderReport {
        concept_id: concept_id.to_string(),
        status,
        score,
        distinct_questions: dq,
        distinct_days: dd,
        slips,
        concept_span_secs,
        subject_span_secs,
        required_span_secs,
        spread_met,
        gates_met,
        cooldown_until: cooldown_ts.map(|ts| ts.to_string()),
        in_cooldown,
        review_interval_days,
        due_at,
    })
}

fn read_concept(conn: &mut Connection, concept_id: &str) -> Result<ConceptState> {
    let r = queries::READ_CONCEPT.run(conn, params([("id", s(concept_id))]))?;
    if r.rows.is_empty() {
        return Err(Error::UnknownConcept(concept_id.to_string()));
    }
    Ok(ConceptState {
        status: Status::parse(&string_at(&r, 0, "status")?)?,
        review_interval_days: int_at(&r, 0, "review_interval_days")?,
        last_correct_at: opt_ts_at(&r, 0, "last_correct_at")?,
        mastered_at: opt_ts_at(&r, 0, "mastered_at")?,
        slipped_at: opt_ts_at(&r, 0, "slipped_at")?,
        retired_at: opt_ts_at(&r, 0, "retired_at")?,
    })
}

fn read_evidence(conn: &mut Connection, concept_id: &str) -> Result<Vec<StoredEvidence>> {
    let r = queries::QUESTIONS_EVIDENCE.run(conn, params([("concept_id", s(concept_id))]))?;
    (0..r.rows.len())
        .map(|row| {
            Ok(StoredEvidence {
                id: string_at(&r, row, "id")?,
                question_id: string_at(&r, row, "question_id")?,
                correct: bool_at(&r, row, "correct")?,
                answered_at: ts_at(&r, row, "answered_at")?,
                day: string_at(&r, row, "day")?,
            })
        })
        .collect()
}

fn read_history(conn: &mut Connection, concept_id: &str) -> Result<HistorySummary> {
    let r = queries::CONCEPT_HISTORY.run(conn, params([("id", s(concept_id))]))?;
    let mut slips = 0i64;
    let mut cooldown_until: Option<Timestamp> = None;
    for row in 0..r.rows.len() {
        if Status::parse(&string_at(&r, row, "to")?)? == Status::Slipped {
            slips += 1;
        }
        if let Some(cu) = opt_ts_at(&r, row, "cooldown_until")? {
            cooldown_until = Some(cooldown_until.map_or(cu, |prev| prev.max(cu)));
        }
    }
    Ok(HistorySummary {
        slips,
        cooldown_until,
    })
}

/// The start of `concept_id`'s subject for the spread gate (#59): the earliest answer on a
/// live concept of the concept's subject. A concept with no subject yet (a pre-subject store
/// opened read-only) keeps the store-wide start, as before subjects existed.
fn read_subject_start_for(conn: &mut Connection, concept_id: &str) -> Result<Option<Timestamp>> {
    let subject_id = crate::graph::concept_subject(conn, concept_id)?.map(|s| s.id);
    read_subject_start_for_subject(conn, subject_id.as_deref())
}

/// [`read_subject_start_for`] with the subject already resolved: the `mastery_subject_start`
/// scan for one subject (`None`: the store-wide start), for callers that resolve many
/// concepts' subjects themselves ([`SubjectStarts`]).
fn read_subject_start_for_subject(
    conn: &mut Connection,
    subject_id: Option<&str>,
) -> Result<Option<Timestamp>> {
    let subject_param = match subject_id {
        Some(id) => s(id),
        None => Value::Null,
    };
    let r = queries::MASTERY_SUBJECT_START.run(conn, params([("subject_id", subject_param)]))?;
    if r.rows.is_empty() {
        return Ok(None);
    }
    opt_ts_at(&r, 0, "first_answered_at")
}

fn find_answer_timestamp(conn: &mut Connection, answer_id: &str) -> Result<Option<Timestamp>> {
    let r = queries::MASTERY_ANSWER_TIMESTAMP.run(conn, params([("id", s(answer_id))]))?;
    if r.rows.is_empty() {
        return Ok(None);
    }
    ts_at(&r, 0, "answered_at").map(Some)
}

fn col<'a>(r: &'a QueryResult, row: usize, name: &'static str) -> Result<&'a Value> {
    r.header
        .columns
        .iter()
        .position(|c| c == name)
        .and_then(|i| r.rows.get(row).map(|r| &r[i]))
        .ok_or(Error::BadValue {
            field: name,
            value: "missing".into(),
        })
}

fn string_at(r: &QueryResult, row: usize, name: &'static str) -> Result<String> {
    match col(r, row, name)? {
        Value::String(v) => Ok(v.to_string()),
        v => Err(Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        }),
    }
}

fn opt_string_at(r: &QueryResult, row: usize, name: &'static str) -> Result<Option<String>> {
    match col(r, row, name)? {
        Value::Null => Ok(None),
        Value::String(v) => Ok(Some(v.to_string())),
        v => Err(Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        }),
    }
}

fn bool_at(r: &QueryResult, row: usize, name: &'static str) -> Result<bool> {
    match col(r, row, name)? {
        Value::Bool(b) => Ok(*b),
        v => Err(Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        }),
    }
}

fn int_at(r: &QueryResult, row: usize, name: &'static str) -> Result<i64> {
    match col(r, row, name)? {
        Value::Int(n) => Ok(*n),
        v => Err(Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        }),
    }
}

fn ts_at(r: &QueryResult, row: usize, name: &'static str) -> Result<Timestamp> {
    let v = col(r, row, name)?;
    v.to_display_string()
        .parse::<Timestamp>()
        .map_err(|_| Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        })
}

fn opt_ts_at(r: &QueryResult, row: usize, name: &'static str) -> Result<Option<Timestamp>> {
    match col(r, row, name)? {
        Value::Null => Ok(None),
        _ => ts_at(r, row, name).map(Some),
    }
}
