//! Read-only study order (`next_to_study`), mastery/blocker inspection (`why`), and at-risk /
//! load-bearing warnings (`at_risk`, `load_bearing_warnings`).
//!
//! All entry points are strictly read-only (safe on [`crate::schema::open_read_only`]) and
//! never mutate the store or award mastery. Transitive graph walks use [`crate::graph_walk`]
//! one layer at a time so diamond-heavy or deep prerequisite chains run in polynomial time with
//! no depth cap.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use relate::{Connection, QueryResult, Value};

use crate::graph_walk::{self, Reached};
use crate::mastery::{self, Status};
use crate::queries::{self, params, s, str_list};
use crate::{Error, Result, time};

/// A frontier concept recommended to study next, with its path explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudyItem {
    pub id: String,
    pub name: String,
    pub status: Status,
    pub dependents: i64,
    pub last_practiced_at: Option<String>,
    pub days_since_last_practice: Option<i64>,
    pub evidence_count: i64,
    /// Representative path from a top-level dependent down to this concept's name
    /// (e.g. `["Speed", "Rates", "Fractions"]`), or empty when nothing depends on it.
    pub rests_on_path: Vec<String>,
    pub explanation: String,
    /// The concept's subject (#59); `None` on a pre-subject store opened read-only.
    pub subject_id: Option<String>,
    pub subject_name: Option<String>,
}

/// Progress toward a count-based mastery gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateCheck {
    pub current: i64,
    pub required: i64,
    pub met: bool,
}

/// Progress toward the temporal spread mastery gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpreadCheck {
    pub current_secs: i64,
    pub required_secs: i64,
    pub subject_secs: i64,
    pub cap_days: i64,
    pub met: bool,
}

/// Progress toward the score thresholds for `practising` and `mastered`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreCheck {
    pub current: i64,
    pub required_practising: i64,
    pub required_mastered: i64,
    pub slips: i64,
    pub practising_met: bool,
    pub mastered_met: bool,
}

/// Post-slip cooldown state at the evaluation timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CooldownCheck {
    pub in_cooldown: bool,
    pub cooldown_until: Option<String>,
    pub last_slipped_at: Option<String>,
    pub required_hours: i64,
}

/// Structured checklist of every mastery gate with current and required values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateChecklist {
    pub distinct_days: GateCheck,
    pub distinct_questions: GateCheck,
    pub spread: SpreadCheck,
    pub score: ScoreCheck,
    pub cooldown: CooldownCheck,
}

/// A transitive prerequisite reached from the inspected concept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrerequisiteNode {
    pub id: String,
    pub name: String,
    pub status: Status,
    pub depth: i64,
    pub via: String,
}

/// Full read-only explanation of why a concept has its current status and what blocks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhyReport {
    pub id: String,
    pub name: String,
    pub description: String,
    pub status: Status,
    pub dependents: i64,
    pub review_interval_days: i64,
    pub last_correct_at: Option<String>,
    pub mastered_at: Option<String>,
    pub slipped_at: Option<String>,
    /// Whether the concept is retired (`retired_at` set). A retired concept holds back nothing
    /// and is held back by nothing: its prerequisites, blocking lists and chains are empty,
    /// whatever its stored status and historical gates say.
    pub retired: bool,
    pub retired_at: Option<String>,
    /// The concept's subject (#59); `None` on a pre-subject store opened read-only.
    pub subject_id: Option<String>,
    pub subject_name: Option<String>,
    pub due_at: Option<String>,
    pub last_practiced_at: Option<String>,
    pub evidence_count: i64,
    pub direct_prerequisites: Vec<String>,
    pub required_by: Vec<String>,
    pub gates: GateChecklist,
    pub prerequisites: Vec<PrerequisiteNode>,
    pub blocking: Vec<PrerequisiteNode>,
    /// Shortest chains `[concept_id, ..., root_id]` to each unmastered frontier prerequisite.
    pub blocking_chains: Vec<Vec<String>>,
}

/// A slipped transitive prerequisite putting a mastered concept at risk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlippedCause {
    pub id: String,
    pub name: String,
    pub slipped_at: Option<String>,
    pub depth: i64,
    /// Shortest chain of concept ids `[mastered_id, ..., slipped_id]` from the mastered concept
    /// down to this slipped prerequisite (matching [`WhyReport::blocking_chains`]).
    pub path: Vec<String>,
}

/// A mastered concept that transitively depends on one or more slipped prerequisites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtRiskConcept {
    pub id: String,
    pub name: String,
    pub dependents: i64,
    pub slipped_prerequisites: Vec<SlippedCause>,
}

/// A warning for a load-bearing concept (`dependents > 0`) that is currently `slipped` or `due`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadBearingWarning {
    pub id: String,
    pub name: String,
    pub status: Status,
    pub dependents: i64,
    pub message: String,
}

/// Returns up to `limit` frontier concepts (not mastered, all direct prerequisites mastered),
/// ordered by urgency (`slipped`, then `due`, then others), transitive `dependents` descending,
/// oldest Keystone practice first (never-practiced last), and `id` ascending.
///
/// Strictly read-only (works on [`crate::schema::open_read_only`]). Validates `now` via
/// [`time::check_utc`].
pub fn next_to_study(conn: &mut Connection, now: &str, limit: usize) -> Result<Vec<StudyItem>> {
    next_to_study_subject(conn, now, limit, None)
}

/// [`next_to_study`] restricted to one subject (`None`: every subject, #59).
pub fn next_to_study_subject(
    conn: &mut Connection,
    now: &str,
    limit: usize,
    subject_id: Option<&str>,
) -> Result<Vec<StudyItem>> {
    let now_ts = parse_utc_now(now)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let subject_param = match subject_id {
        Some(id) => s(id),
        None => Value::Null,
    };
    let res = queries::NEXT_TO_STUDY.run(conn, params([("subject_id", subject_param)]))?;
    study_items(conn, now_ts, limit, res)
}

/// The same frontier after projecting elapsed reviews to due without writing them.
pub fn next_to_study_projected(
    conn: &mut Connection,
    now: &str,
    limit: usize,
    due: &[String],
) -> Result<Vec<StudyItem>> {
    next_to_study_projected_subject(conn, now, limit, due, None)
}

/// [`next_to_study_projected`] restricted to one subject (`None`: every subject, #59).
pub fn next_to_study_projected_subject(
    conn: &mut Connection,
    now: &str,
    limit: usize,
    due: &[String],
    subject_id: Option<&str>,
) -> Result<Vec<StudyItem>> {
    if due.is_empty() {
        return next_to_study_subject(conn, now, limit, subject_id);
    }
    let now_ts = parse_utc_now(now)?;
    let subject_param = match subject_id {
        Some(id) => s(id),
        None => Value::Null,
    };
    let res = queries::NEXT_TO_STUDY_PROJECTED.run(
        conn,
        params([
            ("due", str_list(due.iter().map(String::as_str))),
            ("subject_id", subject_param),
        ]),
    )?;
    study_items(conn, now_ts, limit, res)
}

fn study_items(
    conn: &mut Connection,
    now_ts: Timestamp,
    limit: usize,
    res: QueryResult,
) -> Result<Vec<StudyItem>> {
    let take = res.rows.len().min(limit);
    if take == 0 {
        return Ok(Vec::new());
    }

    let dep_counts = read_dependent_counts(conn)?;
    let mut items = Vec::with_capacity(take);
    for row in 0..take {
        let id = string_at(&res, row, "id")?;
        let name = string_at(&res, row, "name")?;
        let status = Status::parse(&string_at(&res, row, "status")?)?;
        let dependents = int_at(&res, row, "dependents")?;
        let last_practiced_ts = opt_ts_at(&res, row, "last_practiced_at")?;
        let evidence_count = int_at(&res, row, "evidence_count")?;

        let last_practiced_at = last_practiced_ts.map(|ts| ts.to_string());
        let days_since_last_practice =
            last_practiced_ts.map(|ts| (now_ts - ts).as_secs().max(0).div_euclid(86_400));

        let deps = graph_walk::concept_dependents(conn, &id)?;
        let rests_on_path = build_rests_on_path(&id, &name, &deps, &dep_counts)?;
        let explanation = format_explanation(
            &name,
            status,
            evidence_count,
            days_since_last_practice,
            &rests_on_path,
        );

        items.push(StudyItem {
            id,
            name,
            status,
            dependents,
            last_practiced_at,
            days_since_last_practice,
            evidence_count,
            rests_on_path,
            explanation,
            subject_id: opt_string_at(&res, row, "subject_id")?,
            subject_name: opt_string_at(&res, row, "subject_name")?,
        });
    }
    Ok(items)
}

/// Inspects one concept's mastery gates, timestamps, and transitive prerequisite blockers at
/// UTC timestamp `now`.
///
/// Strictly read-only (works on [`crate::schema::open_read_only`]). Validates `now` via
/// [`time::check_utc`] and returns [`Error::UnknownConcept`] if `concept_id` does not exist.
pub fn why(conn: &mut Connection, concept_id: &str, now: &str) -> Result<WhyReport> {
    parse_utc_now(now)?;
    let r = queries::WHY.run(conn, params([("id", s(concept_id))]))?;
    if r.rows.is_empty() {
        return Err(Error::UnknownConcept(concept_id.to_string()));
    }

    let id = string_at(&r, 0, "id")?;
    let name = string_at(&r, 0, "name")?;
    let description = string_at(&r, 0, "description")?;
    let status = Status::parse(&string_at(&r, 0, "status")?)?;
    let dependents = int_at(&r, 0, "dependents")?;
    let review_interval_days = int_at(&r, 0, "review_interval_days")?;
    let last_correct_at = opt_ts_at(&r, 0, "last_correct_at")?.map(|ts| ts.to_string());
    let mastered_at = opt_ts_at(&r, 0, "mastered_at")?.map(|ts| ts.to_string());
    let slipped_at = opt_ts_at(&r, 0, "slipped_at")?.map(|ts| ts.to_string());
    let retired_at = opt_ts_at(&r, 0, "retired_at")?.map(|ts| ts.to_string());
    let subject_id = opt_string_at(&r, 0, "subject_id")?;
    let subject_name = opt_string_at(&r, 0, "subject_name")?;
    let last_practiced_at = opt_ts_at(&r, 0, "last_practiced_at")?.map(|ts| ts.to_string());
    let evidence_count = int_at(&r, 0, "evidence_count")?;
    let mut direct_prerequisites = str_list_at(&r, 0, "prerequisites")?;
    direct_prerequisites.sort();
    let mut required_by = str_list_at(&r, 0, "required_by")?;
    required_by.sort();

    let report = mastery::evaluate_concept(conn, concept_id, now)?;
    let gates = GateChecklist {
        distinct_days: GateCheck {
            current: report.distinct_days,
            required: mastery::MIN_DISTINCT_DAYS,
            met: report.distinct_days >= mastery::MIN_DISTINCT_DAYS,
        },
        distinct_questions: GateCheck {
            current: report.distinct_questions,
            required: mastery::MIN_DISTINCT_QUESTIONS,
            met: report.distinct_questions >= mastery::MIN_DISTINCT_QUESTIONS,
        },
        spread: SpreadCheck {
            current_secs: report.concept_span_secs,
            required_secs: report.required_span_secs,
            subject_secs: report.subject_span_secs,
            cap_days: mastery::SPREAD_CAP_DAYS,
            met: report.spread_met,
        },
        score: ScoreCheck {
            current: report.score,
            required_practising: mastery::PRACTISING_SCORE,
            required_mastered: mastery::MASTERED_SCORE,
            slips: report.slips,
            practising_met: report.score >= mastery::PRACTISING_SCORE,
            mastered_met: report.score >= mastery::MASTERED_SCORE,
        },
        cooldown: CooldownCheck {
            in_cooldown: report.in_cooldown,
            cooldown_until: report.cooldown_until,
            last_slipped_at: slipped_at.clone(),
            required_hours: mastery::COOLDOWN_HOURS,
        },
    };

    let reached = graph_walk::concept_prerequisites(conn, concept_id)?;
    let mut prerequisites = Vec::with_capacity(reached.len());
    for node in reached {
        let status_str = node.status.ok_or_else(|| Error::BadValue {
            field: "status",
            value: "null".into(),
        })?;
        prerequisites.push(PrerequisiteNode {
            name: node.name.unwrap_or_else(|| node.id.clone()),
            id: node.id,
            status: Status::parse(&status_str)?,
            depth: node.depth,
            via: node.via,
        });
    }
    let blocking: Vec<PrerequisiteNode> = prerequisites
        .iter()
        .filter(|p| p.status != Status::Mastered)
        .cloned()
        .collect();
    let blocking_chains = build_blocking_chains(conn, concept_id, &prerequisites, &blocking)?;

    Ok(WhyReport {
        id,
        name,
        description,
        status,
        dependents,
        review_interval_days,
        last_correct_at,
        mastered_at,
        slipped_at,
        retired: retired_at.is_some(),
        retired_at,
        subject_id,
        subject_name,
        due_at: report.due_at,
        last_practiced_at,
        evidence_count,
        direct_prerequisites,
        required_by,
        gates,
        prerequisites,
        blocking,
        blocking_chains,
    })
}

/// Returns every `mastered` concept that transitively depends on one or more `slipped`
/// prerequisites, ordered by stored `dependents` descending then `id` ascending.
///
/// Each [`AtRiskConcept`] groups its slipped prerequisites ordered by `(depth ASC, id ASC)`,
/// with `path` holding the shortest chain of concept ids `[mastered_id, ..., slipped_id]`.
///
/// Strictly read-only (works on [`crate::schema::open_read_only`]). Uses
/// [`graph_walk::concept_dependents`] one layer at a time so deep chains (`> 12`) and dense
/// diamond DAGs run in polynomial time with no depth cap.
pub fn at_risk(conn: &mut Connection) -> Result<Vec<AtRiskConcept>> {
    at_risk_subject(conn, None)
}

/// [`at_risk`] restricted to one subject (`None`: every subject, #59): both the mastered
/// concepts at risk and their slipped prerequisites are in that subject.
pub fn at_risk_subject(
    conn: &mut Connection,
    subject_id: Option<&str>,
) -> Result<Vec<AtRiskConcept>> {
    let r = queries::LIST_CONCEPTS.run(conn, Default::default())?;
    let mut concepts: HashMap<String, (String, i64, Option<String>)> =
        HashMap::with_capacity(r.rows.len());
    let mut slipped: Vec<(String, String, i64)> = Vec::new();
    for row in 0..r.rows.len() {
        let id = string_at(&r, row, "id")?;
        let name = string_at(&r, row, "name")?;
        let status = Status::parse(&string_at(&r, row, "status")?)?;
        let dependents = int_at(&r, row, "dependents")?;
        let subj = opt_string_at(&r, row, "subject_id")?;
        let in_subject = subject_id.is_none_or(|want| subj.as_deref() == Some(want));
        concepts.insert(id.clone(), (name.clone(), dependents, subj));
        if status == Status::Slipped && in_subject {
            slipped.push((id, name, dependents));
        }
    }
    if slipped.is_empty() {
        return Ok(Vec::new());
    }

    let mut slipped_at_by_id: HashMap<String, Option<String>> = HashMap::new();
    if slipped.iter().any(|(_, _, deps)| *deps > 0) {
        let lb = queries::LOAD_BEARING.run(conn, Default::default())?;
        for row in 0..lb.rows.len() {
            if Status::parse(&string_at(&lb, row, "status")?)? == Status::Slipped {
                let id = string_at(&lb, row, "id")?;
                let slipped_at = opt_ts_at(&lb, row, "slipped_at")?.map(|ts| ts.to_string());
                slipped_at_by_id.insert(id, slipped_at);
            }
        }
    }

    let mut causes_by_mastered: HashMap<String, Vec<SlippedCause>> = HashMap::new();
    for (slipped_id, slipped_name, _) in slipped {
        let deps = graph_walk::concept_dependents(conn, &slipped_id)?;
        let mut mastered_deps = Vec::new();
        for dep in &deps {
            let status_str = dep.status.as_deref().ok_or_else(|| Error::BadValue {
                field: "status",
                value: "null".into(),
            })?;
            if Status::parse(status_str)? == Status::Mastered
                && subject_id.is_none_or(|want| {
                    concepts
                        .get(&dep.id)
                        .is_some_and(|(_, _, subj)| subj.as_deref() == Some(want))
                })
            {
                mastered_deps.push(dep);
            }
        }
        if mastered_deps.is_empty() {
            continue;
        }
        let slipped_at = slipped_at_for(conn, &slipped_id, &slipped_at_by_id)?;
        let by_id: HashMap<&str, &Reached> = deps.iter().map(|d| (d.id.as_str(), d)).collect();
        for dep in mastered_deps {
            let path =
                walk_dependent_path(dep, &slipped_id, &slipped_id, &by_id, deps.len() + 1, false)?;
            causes_by_mastered
                .entry(dep.id.clone())
                .or_default()
                .push(SlippedCause {
                    id: slipped_id.clone(),
                    name: slipped_name.clone(),
                    slipped_at: slipped_at.clone(),
                    depth: dep.depth,
                    path,
                });
        }
    }

    let mut out: Vec<AtRiskConcept> = Vec::with_capacity(causes_by_mastered.len());
    for (id, mut slipped_prerequisites) in causes_by_mastered {
        slipped_prerequisites.sort_by(|a, b| (a.depth, &a.id).cmp(&(b.depth, &b.id)));
        let (name, dependents, _) = concepts.get(&id).cloned().ok_or_else(|| Error::BadValue {
            field: "id",
            value: format!("missing concept `{id}`"),
        })?;
        out.push(AtRiskConcept {
            id,
            name,
            dependents,
            slipped_prerequisites,
        });
    }
    out.sort_by(|a, b| (Reverse(a.dependents), &a.id).cmp(&(Reverse(b.dependents), &b.id)));
    Ok(out)
}

/// Returns warnings for load-bearing concepts (`dependents > 0`) that are currently `slipped`
/// or `due`, ordered by stored `dependents` descending then `id` ascending.
///
/// Strictly read-only (works on [`crate::schema::open_read_only`]).
pub fn load_bearing_warnings(conn: &mut Connection) -> Result<Vec<LoadBearingWarning>> {
    load_bearing_warnings_subject(conn, None)
}

/// [`load_bearing_warnings`] restricted to one subject (`None`: every subject, #59).
pub fn load_bearing_warnings_subject(
    conn: &mut Connection,
    subject_id: Option<&str>,
) -> Result<Vec<LoadBearingWarning>> {
    let r = queries::LOAD_BEARING.run(conn, Default::default())?;
    let mut warnings = Vec::with_capacity(r.rows.len());
    for row in 0..r.rows.len() {
        let id = string_at(&r, row, "id")?;
        let name = string_at(&r, row, "name")?;
        let status = Status::parse(&string_at(&r, row, "status")?)?;
        let dependents = int_at(&r, row, "dependents")?;
        if !subject_id.is_none_or(|want| {
            opt_string_at(&r, row, "subject_id").is_ok_and(|s| s.as_deref() == Some(want))
        }) {
            continue;
        }
        if dependents < 1 {
            return Err(Error::BadValue {
                field: "dependents",
                value: dependents.to_string(),
            });
        }
        let noun = if dependents == 1 {
            "concept"
        } else {
            "concepts"
        };
        let message = match status {
            Status::Slipped => format!("{name} holds up {dependents} {noun} and is slipping."),
            Status::Due => format!("{name} holds up {dependents} {noun} and is due for review."),
            other => {
                return Err(Error::BadValue {
                    field: "status",
                    value: other.as_str().to_string(),
                });
            }
        };
        warnings.push(LoadBearingWarning {
            id,
            name,
            status,
            dependents,
            message,
        });
    }
    Ok(warnings)
}

// Internal helpers -------------------------------------------------------------------------------

/// Resolves `slipped_at` from the cached `LOAD_BEARING` map, falling back to `READ_CONCEPT`
/// only when missing (e.g. if stored `dependents` is 0 or out of sync).
fn slipped_at_for(
    conn: &mut Connection,
    slipped_id: &str,
    slipped_at_by_id: &HashMap<String, Option<String>>,
) -> Result<Option<String>> {
    if let Some(slipped_at) = slipped_at_by_id.get(slipped_id) {
        return Ok(slipped_at.clone());
    }
    let row = queries::READ_CONCEPT.run(conn, params([("id", s(slipped_id))]))?;
    if row.rows.is_empty() {
        return Ok(None);
    }
    Ok(opt_ts_at(&row, 0, "slipped_at")?.map(|ts| ts.to_string()))
}

fn parse_utc_now(now: &str) -> Result<Timestamp> {
    time::check_utc("now", Some(&s(now)))?;
    now.parse::<Timestamp>().map_err(|_| Error::BadTimestamp {
        param: "now".into(),
        value: format!("`{now}`"),
    })
}

fn read_dependent_counts(conn: &mut Connection) -> Result<HashMap<String, i64>> {
    let r = queries::LIST_DEPENDENTS.run(conn, Default::default())?;
    let mut map = HashMap::with_capacity(r.rows.len());
    for row in 0..r.rows.len() {
        let id = string_at(&r, row, "id")?;
        let count = int_at(&r, row, "dependents")?;
        map.insert(id, count);
    }
    Ok(map)
}

fn build_rests_on_path(
    item_id: &str,
    item_name: &str,
    deps: &[Reached],
    dep_counts: &HashMap<String, i64>,
) -> Result<Vec<String>> {
    let Some(rep) = deps.iter().max_by_key(|r| {
        let count = dep_counts.get(&r.id).copied().unwrap_or(0);
        (r.depth, count, Reverse(r.id.as_str()))
    }) else {
        return Ok(Vec::new());
    };

    let by_id: HashMap<&str, &Reached> = deps.iter().map(|r| (r.id.as_str(), r)).collect();
    walk_dependent_path(rep, item_id, item_name, &by_id, deps.len() + 1, true)
}

fn walk_dependent_path(
    start: &Reached,
    root_id: &str,
    root_label: &str,
    by_id: &HashMap<&str, &Reached>,
    max_steps: usize,
    use_names: bool,
) -> Result<Vec<String>> {
    let mut path = Vec::new();
    let mut cur = Some(start);
    let mut guard = max_steps;
    while let Some(node) = cur {
        if guard == 0 {
            return Err(Error::BadValue {
                field: "via",
                value: format!("cycle in dependent path from `{}`", node.id),
            });
        }
        guard -= 1;
        let label = if use_names {
            node.name.clone().unwrap_or_else(|| node.id.clone())
        } else {
            node.id.clone()
        };
        path.push(label);
        if node.via == root_id {
            break;
        }
        cur = by_id.get(node.via.as_str()).copied();
        if cur.is_none() {
            return Err(Error::BadValue {
                field: "via",
                value: format!("missing intermediate dependent `{}`", node.via),
            });
        }
    }
    path.push(root_label.to_string());
    Ok(path)
}

fn format_explanation(
    name: &str,
    status: Status,
    evidence_count: i64,
    days_since_last_practice: Option<i64>,
    rests_on_path: &[String],
) -> String {
    let evidence_phrase = match evidence_count {
        0 => "no answers yet".to_string(),
        1 => "shown once".to_string(),
        n => format!("practised {n} times"),
    };
    let summary_head = if status == Status::Seen && evidence_count == 1 {
        evidence_phrase
    } else {
        let status_label = match status {
            Status::NotStarted => "not started",
            Status::Seen => "seen",
            Status::Practising => "practising",
            Status::Mastered => "mastered",
            Status::Slipped => "slipped",
            Status::Due => "due for review",
        };
        format!("{status_label}, {evidence_phrase}")
    };
    let summary = match days_since_last_practice {
        None => summary_head,
        Some(0) => format!("{summary_head}, today"),
        Some(1) => format!("{summary_head}, 1 day ago"),
        Some(d) => format!("{summary_head}, {d} days ago"),
    };
    if rests_on_path.is_empty() {
        format!("{name}, {summary}")
    } else {
        format!("{}, {summary}", rests_on_path.join(" → rests on → "))
    }
}

fn build_blocking_chains(
    conn: &mut Connection,
    concept_id: &str,
    prerequisites: &[PrerequisiteNode],
    blocking: &[PrerequisiteNode],
) -> Result<Vec<Vec<String>>> {
    if blocking.is_empty() {
        return Ok(Vec::new());
    }
    // Check direct prerequisites of all blocking nodes in one indexed layer query rather than
    // relying on Reached.via alone, because diamond shortcuts can give a non-frontier blocker the
    // same BFS depth as its own unmastered prerequisite.
    let layer = queries::PREREQUISITE_LAYER.run(
        conn,
        params([("frontier", str_list(blocking.iter().map(|b| b.id.as_str())))]),
    )?;
    let mut has_unmastered_prereq = HashSet::new();
    for row in 0..layer.rows.len() {
        let prereq_status = Status::parse(&string_at(&layer, row, "status")?)?;
        if prereq_status != Status::Mastered {
            has_unmastered_prereq.insert(string_at(&layer, row, "via")?);
        }
    }

    let by_id: HashMap<&str, &PrerequisiteNode> =
        prerequisites.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut chains = Vec::new();
    for root in blocking {
        if has_unmastered_prereq.contains(&root.id) {
            continue;
        }
        let mut rev_chain = Vec::new();
        let mut cur = Some(root);
        let mut guard = prerequisites.len() + 1;
        while let Some(node) = cur {
            if guard == 0 {
                return Err(Error::BadValue {
                    field: "via",
                    value: format!("cycle in prerequisite path from `{}`", node.id),
                });
            }
            guard -= 1;
            rev_chain.push(node.id.clone());
            if node.via == concept_id {
                break;
            }
            cur = by_id.get(node.via.as_str()).copied();
            if cur.is_none() {
                return Err(Error::BadValue {
                    field: "via",
                    value: format!("missing intermediate prerequisite `{}`", node.via),
                });
            }
        }
        rev_chain.push(concept_id.to_string());
        rev_chain.reverse();
        chains.push(rev_chain);
    }
    Ok(chains)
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

fn int_at(r: &QueryResult, row: usize, name: &'static str) -> Result<i64> {
    match col(r, row, name)? {
        Value::Int(n) => Ok(*n),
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

fn str_list_at(r: &QueryResult, row: usize, name: &'static str) -> Result<Vec<String>> {
    match col(r, row, name)? {
        Value::List(items) => items
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.to_string()),
                other => Err(Error::BadValue {
                    field: name,
                    value: format!("{other:?}"),
                }),
            })
            .collect(),
        other => Err(Error::BadValue {
            field: name,
            value: format!("{other:?}"),
        }),
    }
}
