//! Read-only study order (`next_to_study`) and mastery/blocker inspection (`why`).
//!
//! Both entry points are strictly read-only (safe on [`crate::schema::open_read_only`]) and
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

/// Returns up to `limit` frontier concepts (not mastered, all direct prerequisites mastered),
/// ordered by urgency (`slipped`, then `due`, then others), transitive `dependents` descending,
/// oldest Keystone practice first (never-practiced last), and `id` ascending.
///
/// Strictly read-only (works on [`crate::schema::open_read_only`]). Validates `now` via
/// [`time::check_utc`].
pub fn next_to_study(conn: &mut Connection, now: &str, limit: usize) -> Result<Vec<StudyItem>> {
    let now_ts = parse_utc_now(now)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let res = queries::NEXT_TO_STUDY.run(conn, Default::default())?;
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

// Internal helpers -------------------------------------------------------------------------------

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
    let mut path = Vec::new();
    let mut cur = Some(rep);
    let mut guard = deps.len() + 1;
    while let Some(node) = cur {
        if guard == 0 {
            return Err(Error::BadValue {
                field: "via",
                value: format!("cycle in dependent path from `{}`", node.id),
            });
        }
        guard -= 1;
        path.push(node.name.clone().unwrap_or_else(|| node.id.clone()));
        if node.via == item_id {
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
    path.push(item_name.to_string());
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
