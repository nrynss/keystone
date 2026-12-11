//! Concept-graph writes: concepts with their prerequisites and materials, `REQUIRES` edges added
//! and removed, and the stored `Concept.dependents` count kept up to date.
//!
//! This module is the only writer of `REQUIRES` edges (a test enforces that nothing else in
//! `src/` runs `create_requires` or `delete_requires`), so no edge change skips the recompute.
//!
//! # Transactions
//!
//! Every change runs in one Relate transaction with the dependents recompute ([`change`]), so a
//! refused edge, a failed statement or a failed recompute leaves the store exactly as it was:
//! never a half-added batch, never stale dependents.
//!
//! **Concurrent changes.** Relate's snapshot isolation only refuses two transactions that write
//! the same node or relationship. Two changes touching different concepts (A adds x->y while B
//! adds y->z, or A adds u->v while B adds v->u) would otherwise both commit, each recomputed or
//! cycle-checked on a snapshot without the other's edge: wrong counts, or a stored cycle. So every
//! change first bumps the store's one `(:GraphClock {key: 'keystone'})` node (`bump_graph_clock`),
//! which makes any two overlapping changes conflict. The `GraphClock` is not the Meta node: every
//! answer bumps `Meta.seq`, and answers must not conflict with graph changes.
//!
//! **Own transaction** (no transaction open on `conn`): the change begins one, commits it, and on
//! `relate::Error::Conflict` retries the whole change on a fresh snapshot, up to
//! [`MAX_ATTEMPTS`] times in all, then returns [`Error::GraphConflict`]. Any other error rolls
//! back and is returned as is.
//!
//! **Joined** (the caller already has a transaction open): the change runs inside it and the
//! caller commits; a conflict then surfaces at the caller's commit, for the caller to retry. If
//! the change itself fails, its earlier writes are already in the caller's transaction and cannot
//! be undone alone, so the caller's **whole transaction is rolled back** and the error comes back
//! as [`Error::RolledBack`] wrapping the cause. The connection is no longer in a transaction.
//!
//! # Dependents
//!
//! `dependents` is the number of distinct concepts that transitively require a concept. It is
//! recomputed for the whole store on every change ([`recompute_dependents`]): read every
//! concept's stored count and every `REQUIRES` edge, count in Rust with no path enumeration
//! ([`count_reachable`]) and write back only the counts that changed. Why the whole store and not
//! only the concepts an edge can affect, and why not the layer walk: see `docs/graph-model.md`,
//! "Dependents". `audit_dependents` checks the stored counts from scratch.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use relate::{Connection, QueryResult, Value};

use crate::queries::{self, params, s};
use crate::{Error, Result};

/// How many times a change that runs in its own transaction is tried before a write conflict is
/// returned as [`Error::GraphConflict`].
pub const MAX_ATTEMPTS: u32 = 5;

/// A concept to add, with the ids of the concepts it requires and the materials it came from.
/// Prerequisites and materials may be other entries of the same call or already in the store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewConcept {
    pub id: String,
    pub name: String,
    pub description: String,
    pub prerequisites: Vec<String>,
    pub materials: Vec<String>,
}

/// Sleeps before retry number `retry` (1-based) of a write that hit `relate::Error::Conflict`:
/// about 2 ms, doubling per retry (capped at 32 ms), plus random jitter of up to the same again,
/// so writers that collided do not collide again in lockstep. Runs on the caller's (blocking)
/// thread; every retrying write in Keystone is synchronous.
pub fn conflict_backoff(retry: u32) {
    use std::hash::{BuildHasher, RandomState};
    let base_us: u64 = 2_000 << retry.saturating_sub(1).min(4);
    // A fresh RandomState is randomly keyed per instance: enough jitter, no rand crate.
    let jitter = RandomState::new().hash_one(std::time::Instant::now()) % base_us;
    std::thread::sleep(std::time::Duration::from_micros(base_us + jitter));
}

/// A syllabus, chapter or notes that concepts are extracted from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewMaterial {
    pub id: String,
    pub title: String,
    pub source: String,
}

/// What [`add_concepts`] wrote, split into what is new and what was already stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Added {
    /// Concepts created by this call, in the order given.
    pub new_concepts: Vec<String>,
    /// Concepts that already existed; they keep their stored fields.
    pub existing_concepts: Vec<String>,
    /// Retired concepts this call restored (their `retired_at` was cleared); they keep their
    /// stored name, description, status and history.
    pub restored_concepts: Vec<String>,
    /// `REQUIRES` edges created by this call, as `(from, to)`.
    pub new_edges: Vec<(String, String)>,
    /// `REQUIRES` edges that already existed (kept as they are). Edges stored earlier but not
    /// named in this call are not removed.
    pub existing_edges: Vec<(String, String)>,
    /// Concepts whose stored `dependents` changed.
    pub dependents_changed: usize,
    /// The materials of the call, in the order given, as stored.
    pub materials: Vec<AddedMaterial>,
    /// The subject the call's concepts belong to (#59): the named subject, or the one the
    /// omitted-subject resolution picked. `None` when the call added no concepts.
    pub subject: Option<AddedSubject>,
}

/// A subject as stored after a call found or created it (#59).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddedSubject {
    pub id: String,
    /// The stored name: trimmed with whitespace collapsed, in its first given case.
    pub name: String,
    /// Whether this call created it.
    pub created: bool,
}

/// A subject with the counts `list_subjects` reports (#59): live concepts only, since a
/// retired concept keeps its subject edge for history but counts nowhere.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubjectInfo {
    pub id: String,
    pub name: String,
    pub created_at: Option<String>,
    /// Live (non-retired) concepts in the subject.
    pub concepts: i64,
    /// Live concepts in the subject whose status is `mastered`.
    pub mastered: i64,
}

/// The name a pre-subject store migrates to when no concept has a material (#59).
pub const DEFAULT_SUBJECT_NAME: &str = "First subject";
/// Longest subject name, in characters (the same limit as concept names and material titles).
pub const MAX_SUBJECT_NAME: usize = 200;

/// A subject name normalised for storage and matching: trimmed, with every run of
/// whitespace collapsed to one space. Case is kept for display; matching lower-cases.
pub fn normalize_subject_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The slug a subject name starts from: lower-case ASCII letters and digits kept, every
/// other run (punctuation, spaces, non-ASCII) collapsed to one `-`, leading and trailing
/// `-` trimmed, cut to 64 characters. An empty result is `"subject"`.
pub fn subject_slug(name: &str) -> String {
    let mut out = String::new();
    let mut last_hyphen = true;
    for c in name.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_hyphen = false;
        } else if !last_hyphen {
            out.push('-');
            last_hyphen = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "subject".to_string()
    } else {
        trimmed.to_string()
    }
}

/// A material of an [`add_concepts`] call as stored after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddedMaterial {
    pub id: String,
    /// The stored title: an existing material keeps its own, whatever this call passed.
    pub title: String,
    /// Whether this call created it.
    pub created: bool,
}

/// Applies a concept-graph change and recomputes `dependents`, in one transaction (see the module
/// docs for retries and joined transactions). `f` runs after the graph clock is bumped, and the
/// recompute sees its writes. `f` may run more than once (once per attempt), always on a fresh
/// transaction. Returns `f`'s value and the number of concepts whose `dependents` changed.
pub fn change<T>(
    conn: &mut Connection,
    mut f: impl FnMut(&mut Connection) -> Result<T>,
) -> Result<(T, usize)> {
    let mut body = |conn: &mut Connection| -> Result<(T, usize)> {
        queries::BUMP_GRAPH_CLOCK.run_applied(conn, Default::default())?;
        let v = f(conn)?;
        let n = recompute_dependents(conn)?;
        Ok((v, n))
    };
    if conn.in_transaction() {
        return body(conn).map_err(|cause| {
            // The caller's transaction holds this change's partial writes: roll all of it back.
            let _ = conn.rollback();
            Error::RolledBack {
                cause: Box::new(cause),
            }
        });
    }
    for attempt in 1..=MAX_ATTEMPTS {
        if attempt > 1 {
            conflict_backoff(attempt - 1);
        }
        conn.begin()?;
        let result = body(conn).and_then(|v| Ok(conn.commit().map(|_| v)?));
        match result {
            Ok(v) => return Ok(v),
            Err(e) => {
                // A failed statement or refused commit can leave the transaction open.
                if conn.in_transaction() {
                    let _ = conn.rollback();
                }
                if !matches!(e, Error::Relate(relate::Error::Conflict)) {
                    return Err(e);
                }
            }
        }
    }
    Err(Error::GraphConflict {
        attempts: MAX_ATTEMPTS,
    })
}

/// Adds materials and concepts with their prerequisites and material links, then recomputes
/// `dependents`, all in one transaction: if any part is refused (an unknown prerequisite or
/// material, a self-requirement, a cycle) nothing is written and the typed error says why.
/// Repeating a call is harmless: existing concepts, materials and edges are kept as they are, and
/// [`Added`] tells them apart from what is new. `now` is UTC RFC 3339 with a `Z`.
///
/// Every concept belongs to exactly one subject (#59, see [`add_concepts_in_subject`]). With
/// no subject named: a store with no subjects yet gets a default one, named from the first
/// material the call's concepts link to (else [`DEFAULT_SUBJECT_NAME`]); a store with
/// exactly one subject puts the concepts there; a store with several refuses with
/// [`Error::SubjectRequired`], naming them, so concepts never land in the wrong subject.
pub fn add_concepts(
    conn: &mut Connection,
    materials: &[NewMaterial],
    concepts: &[NewConcept],
    now: &str,
) -> Result<Added> {
    add_concepts_in_subject(conn, materials, concepts, now, None)
}

/// [`add_concepts`] in one subject (#59): `subject` is a subject **name**, found or created
/// (see [`add_subject`]) in the same transaction, and every concept of the call belongs to
/// it. `None` resolves the subject as [`add_concepts`] documents (the store's only subject,
/// a default named from the first linked material when there are none yet, and a refusal
/// naming the subjects when there are several). All concepts of one call share the subject;
/// a batch spanning subjects is two calls.
pub fn add_concepts_in_subject(
    conn: &mut Connection,
    materials: &[NewMaterial],
    concepts: &[NewConcept],
    now: &str,
    subject: Option<&str>,
) -> Result<Added> {
    let (mut added, n) = change(conn, |conn| {
        let mut added = Added::default();
        for m in materials {
            let r = queries::CREATE_MATERIAL.run_applied(
                conn,
                params([
                    ("id", s(&m.id)),
                    ("title", s(&m.title)),
                    ("source", s(&m.source)),
                    ("now", s(now)),
                ]),
            )?;
            let title = match r.header.columns.iter().position(|c| c == "title") {
                Some(i) => match r.rows.first().map(|row| &row[i]) {
                    Some(Value::String(t)) => t.to_string(),
                    other => {
                        return Err(Error::BadValue {
                            field: "title",
                            value: format!("{other:?}"),
                        });
                    }
                },
                None => {
                    return Err(Error::BadValue {
                        field: "title",
                        value: "missing".into(),
                    });
                }
            };
            added.materials.push(AddedMaterial {
                id: m.id.clone(),
                title,
                created: flag(&r, "created")?,
            });
        }
        // The one subject every concept of this call belongs to (#59), resolved before any
        // concept is written so a refusal (several subjects, none named) writes nothing.
        added.subject = resolve_subject_in_tx(conn, subject, materials, concepts, now)?;
        for c in concepts {
            let r = queries::CREATE_CONCEPT.run_applied(
                conn,
                params([
                    ("id", s(&c.id)),
                    ("name", s(&c.name)),
                    ("description", s(&c.description)),
                    ("now", s(now)),
                ]),
            )?;
            if flag(&r, "created")? {
                added.new_concepts.push(c.id.clone());
            } else if ts_at(&r, "retired_at")?.is_some() {
                // Re-adding a retired id restores it (retire is reversible, not a clash).
                queries::RESTORE_CONCEPT.run_applied(conn, params([("id", s(&c.id))]))?;
                added.restored_concepts.push(c.id.clone());
            } else {
                added.existing_concepts.push(c.id.clone());
            }
            // A concept keeps the subject it was added to: link the unlinked (new, or a
            // pre-subject store's), refuse a different one (rolled back with the call).
            if let Some(subj) = &added.subject {
                ensure_concept_subject(conn, &c.id, subj)?;
            }
        }
        for c in concepts {
            for m in &c.materials {
                let r = queries::LINK_CONCEPT_MATERIAL.run(
                    conn,
                    params([("concept_id", s(&c.id)), ("material_id", s(m))]),
                );
                if refused(r)?.is_none() {
                    return Err(Error::UnknownMaterial(m.clone()));
                }
            }
            for p in &c.prerequisites {
                let edge = (c.id.clone(), p.clone());
                if create_requires(conn, &c.id, p)? {
                    added.new_edges.push(edge);
                } else {
                    added.existing_edges.push(edge);
                }
            }
        }
        Ok(added)
    })?;
    added.dependents_changed = n;
    Ok(added)
}

/// Finds or creates the subject called `name` (normalised: trimmed, whitespace collapsed;
/// matched case-insensitively) in its own graph-change transaction, and says which it did.
/// `now` is UTC RFC 3339 with a `Z`. The id is derived from the name by [`subject_slug`],
/// with `-2`, `-3`, … appended while another subject (of a different name) holds it.
pub fn add_subject(conn: &mut Connection, name: &str, now: &str) -> Result<AddedSubject> {
    let normalized = normalize_subject_name(name);
    Ok(change(conn, |conn| {
        find_or_create_subject_in_tx(conn, &normalized, now)
    })?
    .0)
}

/// Every subject in the store, with its live concept counts, ordered by name then id.
/// Read-only (works on a read-only connection; a pre-subject store has none).
pub fn list_subjects(conn: &mut Connection) -> Result<Vec<SubjectInfo>> {
    let r = queries::LIST_SUBJECTS.run(conn, Default::default())?;
    let mut out = Vec::with_capacity(r.rows.len());
    for row in 0..r.rows.len() {
        out.push(SubjectInfo {
            id: string_col(&r, row, "id")?,
            name: string_col(&r, row, "name")?,
            created_at: ts_col(&r, row, "created_at")?,
            concepts: int_col(&r, row, "concepts")?,
            mastered: int_col(&r, row, "mastered")?,
        });
    }
    Ok(out)
}

/// The subject `input` names: an exact subject id wins, else a case-insensitive match on
/// the normalised name. [`Error::UnknownSubject`] when neither matches.
pub fn resolve_subject(conn: &mut Connection, input: &str) -> Result<SubjectInfo> {
    let subjects = list_subjects(conn)?;
    if let Some(s) = subjects.iter().find(|s| s.id == input) {
        return Ok(s.clone());
    }
    let want = normalize_subject_name(input).to_lowercase();
    if let Some(s) = subjects
        .iter()
        .find(|s| normalize_subject_name(&s.name).to_lowercase() == want)
    {
        return Ok(s.clone());
    }
    Err(Error::UnknownSubject(input.to_string()))
}

/// The subject of one concept (#59): `None` when it has none yet (a pre-subject store opened
/// read-only). [`Error::UnknownConcept`] for an unknown id. Counts are zero: this is the
/// subject's identity, not its listing entry (see [`list_subjects`]).
pub fn concept_subject(conn: &mut Connection, concept_id: &str) -> Result<Option<SubjectInfo>> {
    let r = queries::CONCEPT_SUBJECT.run(conn, params([("id", s(concept_id))]))?;
    let Some(_) = r.rows.first() else {
        return Err(Error::UnknownConcept(concept_id.to_string()));
    };
    match tc_at(&r, 0, "subject_id")? {
        None => Ok(None),
        Some(id) => Ok(Some(SubjectInfo {
            id,
            name: tc_at(&r, 0, "subject_name")?.unwrap_or_default(),
            created_at: ts_col(&r, 0, "subject_created_at")?,
            concepts: 0,
            mastered: 0,
        })),
    }
}

/// Every stored material's `(id, title)`, ordered by id (`list_materials`).
fn material_titles(conn: &mut Connection) -> Result<Vec<(String, String)>> {
    let r = queries::LIST_MATERIALS.run(conn, Default::default())?;
    let mut out = Vec::with_capacity(r.rows.len());
    for row in 0..r.rows.len() {
        out.push((string_col(&r, row, "id")?, string_col(&r, row, "title")?));
    }
    Ok(out)
}

/// The subject a call's concepts belong to (#59), found or created in the caller's
/// transaction. See [`add_concepts`] for the `None` resolution.
fn resolve_subject_in_tx(
    conn: &mut Connection,
    subject: Option<&str>,
    materials: &[NewMaterial],
    concepts: &[NewConcept],
    now: &str,
) -> Result<Option<AddedSubject>> {
    if concepts.is_empty() {
        return Ok(None);
    }
    if let Some(name) = subject {
        let normalized = normalize_subject_name(name);
        return Ok(Some(find_or_create_subject_in_tx(conn, &normalized, now)?));
    }
    let subjects = list_subjects(conn)?;
    match subjects.len() {
        0 => {
            // Named from the first material (in concept, then material order as given) the
            // batch's concepts link to: stored titles first (the tool path passes no
            // materials of its own — they were added earlier with add_material), then this
            // call's materials. Batch order is the add-path analogue of the migration's
            // earliest-created concept. Else the fallback name.
            let stored = material_titles(conn)?;
            let mut name = None;
            'outer: for c in concepts {
                for mid in &c.materials {
                    if let Some((_, title)) = stored.iter().find(|(id, _)| id == mid) {
                        name = Some(title.clone());
                        break 'outer;
                    }
                }
            }
            if name.is_none() {
                'outer2: for c in concepts {
                    for mid in &c.materials {
                        if let Some(m) = materials.iter().find(|m| &m.id == mid) {
                            name = Some(m.title.clone());
                            break 'outer2;
                        }
                    }
                }
            }
            let name = name.unwrap_or_else(|| DEFAULT_SUBJECT_NAME.to_string());
            let normalized = truncate_name(&normalize_subject_name(&name));
            let normalized = if normalized.is_empty() {
                DEFAULT_SUBJECT_NAME.to_string()
            } else {
                normalized
            };
            Ok(Some(find_or_create_subject_in_tx(conn, &normalized, now)?))
        }
        1 => Ok(Some(AddedSubject {
            id: subjects[0].id.clone(),
            name: subjects[0].name.clone(),
            created: false,
        })),
        _ => {
            let names: Vec<&str> = subjects.iter().map(|s| s.name.as_str()).collect();
            Err(Error::SubjectRequired(names.join(", ")))
        }
    }
}

/// `name` (already normalised) found by case-insensitive equality, else created with a
/// slug id (suffixed `-2`, `-3`, … while a different name's subject holds the slug).
fn find_or_create_subject_in_tx(
    conn: &mut Connection,
    name: &str,
    now: &str,
) -> Result<AddedSubject> {
    if name.is_empty() || name.chars().count() > MAX_SUBJECT_NAME {
        return Err(Error::BadValue {
            field: "subject",
            value: format!("`{name}` (1 to {MAX_SUBJECT_NAME} characters)"),
        });
    }
    let subjects = list_subjects(conn)?;
    let want = name.to_lowercase();
    if let Some(s) = subjects
        .iter()
        .find(|s| normalize_subject_name(&s.name).to_lowercase() == want)
    {
        return Ok(AddedSubject {
            id: s.id.clone(),
            name: s.name.clone(),
            created: false,
        });
    }
    let base = subject_slug(name);
    let mut id = base.clone();
    let mut n = 2u32;
    while subjects.iter().any(|s| s.id == id) {
        let suffix = format!("-{n}");
        let keep = 64usize.saturating_sub(suffix.len());
        id = format!(
            "{}{suffix}",
            base.chars()
                .take(keep)
                .collect::<String>()
                .trim_end_matches('-')
        );
        n += 1;
    }
    let r = queries::CREATE_SUBJECT.run_applied(
        conn,
        params([("id", s(&id)), ("name", s(name)), ("now", s(now))]),
    )?;
    Ok(AddedSubject {
        id,
        name: string_col(&r, 0, "name")?,
        created: flag(&r, "created")?,
    })
}

/// Links an unlinked concept to `subject`; a concept already in another subject is refused
/// with [`Error::CrossSubject`] (concepts never move subjects by being re-added).
fn ensure_concept_subject(
    conn: &mut Connection,
    concept_id: &str,
    subject: &AddedSubject,
) -> Result<()> {
    if let Some(existing) = concept_subject(conn, concept_id)? {
        if existing.id == subject.id {
            return Ok(());
        }
        return Err(Error::CrossSubject(format!(
            "concept `{concept_id}` belongs to subject `{}`; a concept keeps the subject it \
             was added to",
            existing.name
        )));
    }
    let r = queries::LINK_CONCEPT_SUBJECT.run(
        conn,
        params([
            ("concept_id", s(concept_id)),
            ("subject_id", s(&subject.id)),
        ]),
    );
    if refused(r)?.is_none() {
        return Err(Error::CrossSubject(format!(
            "concept `{concept_id}` already has a subject"
        )));
    }
    Ok(())
}

/// Refuses with [`Error::CrossSubject`] when both concepts have subjects and they differ
/// (#59: prerequisites and merges stay inside one subject). A concept with no subject yet
/// (a pre-subject store) matches anything, as before subjects existed.
fn check_same_subject(conn: &mut Connection, from: &str, to: &str) -> Result<()> {
    let (a, b) = (concept_subject(conn, from)?, concept_subject(conn, to)?);
    if let (Some(a), Some(b)) = (a, b)
        && a.id != b.id
    {
        return Err(Error::CrossSubject(format!(
            "`{from}` is in subject `{}` but `{to}` is in `{}`; this needs one subject",
            a.name, b.name
        )));
    }
    Ok(())
}

/// The pre-subject migration (#59), run by `schema::apply` on every writable open: when the
/// store has concepts but no Subject nodes, creates one default subject — named from the
/// material of the earliest-created concept that has one, else [`DEFAULT_SUBJECT_NAME`] —
/// and links every concept (live or retired) to it. Idempotent: a store with any subject
/// is left alone, so the schema version does not change for this additive edge.
pub(crate) fn migrate_subjects(conn: &mut Connection, now: &str) -> Result<()> {
    if !list_subjects(conn)?.is_empty() {
        return Ok(());
    }
    if queries::LIST_DEPENDENTS
        .run(conn, Default::default())?
        .rows
        .is_empty()
    {
        return Ok(()); // no concepts yet: the first add_concepts resolves the subject
    }
    let r = queries::SUBJECT_FIRST_MATERIAL.run(conn, Default::default())?;
    let title = r
        .rows
        .first()
        .and_then(|row| match &row[0] {
            Value::String(t) => Some(t.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let normalized = truncate_name(&normalize_subject_name(&title));
    let name = if normalized.is_empty() {
        DEFAULT_SUBJECT_NAME.to_string()
    } else {
        normalized
    };
    let id = subject_slug(&name);
    queries::CREATE_SUBJECT.run_applied(
        conn,
        params([("id", s(&id)), ("name", s(&name)), ("now", s(now))]),
    )?;
    queries::LINK_ALL_CONCEPTS_TO_SUBJECT.run_applied(conn, params([("subject_id", s(&id))]))?;
    Ok(())
}

fn truncate_name(name: &str) -> String {
    name.chars()
        .take(MAX_SUBJECT_NAME)
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn string_col(r: &QueryResult, row: usize, name: &str) -> Result<String> {
    match r.header.columns.iter().position(|c| c == name) {
        Some(i) => match r.rows.get(row).map(|r| &r[i]) {
            Some(Value::String(v)) => Ok(v.to_string()),
            v => Err(Error::BadValue {
                field: "subject",
                value: format!("{name} = {v:?}"),
            }),
        },
        None => Err(Error::BadValue {
            field: "subject",
            value: format!("missing column {name}"),
        }),
    }
}

fn tc_at(r: &QueryResult, row: usize, name: &str) -> Result<Option<String>> {
    match r.header.columns.iter().position(|c| c == name) {
        Some(i) => match r.rows.get(row).map(|r| &r[i]) {
            Some(Value::String(v)) => Ok(Some(v.to_string())),
            Some(Value::Null) | None => Ok(None),
            v => Err(Error::BadValue {
                field: "subject",
                value: format!("{name} = {v:?}"),
            }),
        },
        None => Err(Error::BadValue {
            field: "subject",
            value: format!("missing column {name}"),
        }),
    }
}

fn ts_col(r: &QueryResult, row: usize, name: &str) -> Result<Option<String>> {
    match r.header.columns.iter().position(|c| c == name) {
        Some(i) => match r.rows.get(row).map(|r| &r[i]) {
            Some(v) => ts_value(v),
            None => Ok(None),
        },
        None => Ok(None),
    }
}

fn int_col(r: &QueryResult, row: usize, name: &str) -> Result<i64> {
    match r.header.columns.iter().position(|c| c == name) {
        Some(i) => match r.rows.get(row).map(|r| &r[i]) {
            Some(Value::Int(n)) => Ok(*n),
            v => Err(Error::BadValue {
                field: "subject",
                value: format!("{name} = {v:?}"),
            }),
        },
        None => Err(Error::BadValue {
            field: "subject",
            value: format!("missing column {name}"),
        }),
    }
}

/// Consolidate source into target while retaining questions, history, materials and edges.
/// The target's identity and mastery fields remain authoritative.
pub fn merge_concepts(conn: &mut Connection, source: &str, target: &str) -> Result<usize> {
    Ok(change(conn, |conn| {
        check_concepts_exist(conn, [source, target])?;
        if source == target {
            return Err(Error::SelfRequires(source.into()));
        }
        check_not_retired(conn, [source, target])?;
        // Subjects never merge across (#59): the target keeps its subject, so a cross-subject
        // merge would move the source's concepts into the wrong subject.
        check_same_subject(conn, source, target)?;
        // All stored REQUIRES edges, including ones touching a retired third concept: those are
        // dropped below rather than moved (a retired endpoint cannot gain a new edge). The
        // RELATED_TO moves (merge_related_out/in) do the same: the source's related edge to a
        // retired concept is deleted without recreating it on the target.
        let retired = retired_ids(conn)?;
        let edges = queries::LIST_REQUIRES_ALL.run(conn, Default::default())?;
        let mut moved = Vec::new();
        for row in &edges.rows {
            let (a, b) = (id_of(&row[0])?, id_of(&row[1])?);
            if a == source || b == source {
                let new_a = if a == source {
                    target.to_string()
                } else {
                    a.clone()
                };
                let new_b = if b == source {
                    target.to_string()
                } else {
                    b.clone()
                };
                moved.push((a, b, new_a, new_b));
            }
        }
        for (a, b, _, _) in &moved {
            queries::DELETE_REQUIRES.run_applied(conn, params([("from", s(a)), ("to", s(b))]))?;
        }
        for (_, _, a, b) in &moved {
            if a != b && !retired.contains(a) && !retired.contains(b) {
                create_requires(conn, a, b)?;
            }
        }
        let args = || params([("source", s(source)), ("target", s(target))]);
        for q in [
            queries::MERGE_QUESTIONS,
            queries::MERGE_HISTORY,
            queries::MERGE_MATERIALS,
            queries::MERGE_RELATED_OUT,
            queries::MERGE_RELATED_IN,
            queries::MERGE_RELATED_BETWEEN,
        ] {
            match q.run(conn, args()) {
                Ok(_) | Err(Error::NotApplied { .. }) => (),
                Err(e) => return Err(e),
            }
        }
        // The source's subject edge is the one edge merge does not move (the target keeps
        // its own subject): delete it explicitly, or the plain DELETE below would refuse
        // the still-connected node — the same refusal that guards unknown edge kinds.
        match queries::DELETE_CONCEPT_SUBJECT.run(conn, params([("concept_id", s(source))])) {
            Ok(_) | Err(Error::NotApplied { .. }) => (),
            Err(e) => return Err(e),
        }
        queries::MERGE_DELETE.run_applied(conn, params([("source", s(source))]))?;
        Ok(())
    })?
    .1)
}

/// Link two distinct concepts without changing prerequisites or mastery.
/// Callers must serialize this with other writers for the same store; MCP does so.
/// A link across subjects is allowed (#59): `RELATED_TO` is an explicit association with
/// no frontier or mastery effect, unlike a prerequisite.
pub fn link_concepts(conn: &mut Connection, from: &str, to: &str) -> Result<bool> {
    check_concepts_exist(conn, [from, to])?;
    if from == to {
        return Err(Error::SelfRequires(from.into()));
    }
    check_not_retired(conn, [from, to])?;
    let (from, to) = if from < to { (from, to) } else { (to, from) };
    flag(
        &queries::LINK_RELATED.run_applied(conn, params([("from", s(from)), ("to", s(to))]))?,
        "created",
    )
}

/// Adds `(from)-[:REQUIRES]->(to)` (`to` is a prerequisite of `from`) and recomputes
/// `dependents`, in one transaction. Returns the number of concepts whose `dependents` changed.
/// Refused with [`Error::UnknownConcept`], [`Error::SelfRequires`] or [`Error::Cycle`]; an edge
/// that already exists is kept.
pub fn add_requires(conn: &mut Connection, from: &str, to: &str) -> Result<usize> {
    Ok(change(conn, |conn| create_requires(conn, from, to))?.1)
}

/// Removes `(from)-[:REQUIRES]->(to)` and recomputes `dependents`, in one transaction. Returns
/// `false` when both concepts exist but there is no such edge (nothing changes, so a repeat is
/// harmless), and [`Error::UnknownConcept`] when either concept does not exist.
pub fn remove_requires(conn: &mut Connection, from: &str, to: &str) -> Result<bool> {
    Ok(change(conn, |conn| {
        let r = queries::DELETE_REQUIRES.run(conn, params([("from", s(from)), ("to", s(to))]));
        if refused(r)?.is_none() {
            check_concepts_exist(conn, [from, to])?;
            return Ok(false);
        }
        Ok(true)
    })?
    .0)
}

/// What retiring a concept would change (or, after [`retire_concept`], changed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetireImpact {
    pub concept_id: String,
    pub name: String,
    /// The stored status name (retiring does not change it).
    pub status: String,
    /// Whether the concept was already retired before this call (an idempotent no-op).
    pub already_retired: bool,
    /// When it was (or, for a dry run on a live concept, would be) retired; `None` on a dry run
    /// of a concept that is not retired yet.
    pub retired_at: Option<String>,
    /// Transitive dependents in the effective graph: the non-retired concepts that require this
    /// one and stop being held back by it. Empty when already retired (its edges already do not
    /// count).
    pub dependents: Vec<String>,
    /// Questions testing the concept (kept in the store either way).
    pub questions: i64,
    /// Answers to those questions (kept in the store either way).
    pub answers: i64,
    /// A warning when other concepts rest on this one, in the load-bearing style of
    /// [`crate::study::load_bearing_warnings`]: `Some` exactly when `dependents` is non-empty.
    pub warning: Option<String>,
    /// Concepts whose stored `dependents` changed (0 for a dry run).
    pub dependents_changed: usize,
}

/// What restoring a retired concept did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreImpact {
    pub concept_id: String,
    /// Whether this call cleared `retired_at` (`false` when it was not retired: a no-op).
    pub restored: bool,
    /// Transitive dependents in the effective graph again after the restore.
    pub dependents: Vec<String>,
    /// Concepts whose stored `dependents` changed.
    pub dependents_changed: usize,
}

/// Reads what retiring `id` would change, writing nothing (no graph-clock bump, no recompute):
/// the impact a real [`retire_concept`] then reports has the same dependents, questions and
/// answers. [`Error::UnknownConcept`] for an unknown id.
pub fn retire_impact(conn: &mut Connection, id: &str) -> Result<RetireImpact> {
    read_retire_impact(conn, id)
}

fn read_retire_impact(conn: &mut Connection, id: &str) -> Result<RetireImpact> {
    let r = queries::CONCEPT_RETIRE_IMPACT.run(conn, params([("id", s(id))]))?;
    let Some(row) = r.rows.first() else {
        return Err(Error::UnknownConcept(id.to_string()));
    };
    let at = |name: &str| r.header.columns.iter().position(|c| c == name);
    let retired_at = match at("retired_at").map(|i| &row[i]) {
        Some(v) => ts_value(v)?,
        None => None,
    };
    let name = match at("name").map(|i| &row[i]) {
        Some(Value::String(v)) => v.to_string(),
        _ => id.to_string(),
    };
    let status = match at("status").map(|i| &row[i]) {
        Some(Value::String(v)) => v.to_string(),
        v => {
            return Err(Error::BadValue {
                field: "status",
                value: format!("{v:?}"),
            });
        }
    };
    let int = |field: &'static str| -> Result<i64> {
        match at(field).map(|i| &row[i]) {
            Some(Value::Int(n)) => Ok(*n),
            v => Err(Error::BadValue {
                field,
                value: format!("{v:?}"),
            }),
        }
    };
    let dependents = if retired_at.is_some() {
        Vec::new()
    } else {
        crate::graph_walk::concept_dependents(conn, id)?
            .into_iter()
            .map(|d| d.id)
            .collect()
    };
    let warning = if dependents.is_empty() {
        None
    } else {
        let noun = if dependents.len() == 1 {
            "concept"
        } else {
            "concepts"
        };
        Some(format!(
            "{name} holds up {} {noun} ({}) and retiring it stops it counting as their prerequisite",
            dependents.len(),
            dependents.join(", ")
        ))
    };
    Ok(RetireImpact {
        concept_id: id.to_string(),
        name,
        status,
        already_retired: retired_at.is_some(),
        retired_at,
        dependents,
        questions: int("questions")?,
        answers: int("answers")?,
        warning,
        dependents_changed: 0,
    })
}

/// Soft-retires `id`: sets `retired_at` to `now` (UTC RFC 3339 with a `Z`) through the graph
/// write path (graph clock, dependents recompute, one transaction), so the concept and its
/// `REQUIRES` edges stop counting everywhere reads happen while the node, its questions,
/// answers and mastery history are kept. Retiring an already-retired concept is an idempotent
/// no-op that keeps the original `retired_at`. [`Error::UnknownConcept`] for an unknown id.
pub fn retire_concept(conn: &mut Connection, id: &str, now: &str) -> Result<RetireImpact> {
    let (mut impact, changed) = change(conn, |conn| {
        let mut impact = read_retire_impact(conn, id)?;
        if impact.already_retired {
            return Ok(impact);
        }
        let r =
            queries::RETIRE_CONCEPT.run_applied(conn, params([("id", s(id)), ("now", s(now))]))?;
        impact.retired_at = ts_at(&r, "retired_at")?;
        Ok(impact)
    })?;
    impact.dependents_changed = changed;
    Ok(impact)
}

/// Restores a retired concept: clears `retired_at` through the graph write path, so it and its
/// stored `REQUIRES` edges count again. Restoring a concept that is not retired is an idempotent
/// no-op. [`Error::UnknownConcept`] for an unknown id.
pub fn restore_concept(conn: &mut Connection, id: &str) -> Result<RestoreImpact> {
    let (mut impact, changed) = change(conn, |conn| {
        let was_retired = concept_retired_at(conn, id)?.is_some();
        if was_retired {
            queries::RESTORE_CONCEPT.run_applied(conn, params([("id", s(id))]))?;
        }
        let dependents = crate::graph_walk::concept_dependents(conn, id)?
            .into_iter()
            .map(|d| d.id)
            .collect();
        Ok(RestoreImpact {
            concept_id: id.to_string(),
            restored: was_retired,
            dependents,
            dependents_changed: 0,
        })
    })?;
    impact.dependents_changed = changed;
    Ok(impact)
}

/// Removes the direct prerequisite edge `(source)-[:REQUIRES]->(target)` (`target` is a
/// prerequisite of `source`), through the graph write path: dependents recompute in the same
/// transaction. Returns `false` when both concepts exist but there is no such edge (a harmless
/// repeat); [`Error::UnknownConcept`] for an unknown id and [`Error::SelfRequires`] when
/// `source == target`, mirroring [`link_concepts`]. `RELATED_TO` links are not touched, and the
/// edge is removed whether or not either concept is retired.
pub fn unlink_concepts(conn: &mut Connection, source: &str, target: &str) -> Result<bool> {
    check_concepts_exist(conn, [source, target])?;
    if source == target {
        return Err(Error::SelfRequires(source.into()));
    }
    remove_requires(conn, source, target)
}

/// The `retired_at` of a concept (`None` when it is not retired), or [`Error::UnknownConcept`].
fn concept_retired_at(conn: &mut Connection, id: &str) -> Result<Option<String>> {
    let r = queries::READ_CONCEPT.run(conn, params([("id", s(id))]))?;
    let Some(row) = r.rows.first() else {
        return Err(Error::UnknownConcept(id.to_string()));
    };
    match r.header.columns.iter().position(|c| c == "retired_at") {
        Some(i) => ts_value(&row[i]),
        None => Ok(None),
    }
}

/// Refuses with [`Error::ConceptRetired`] when any named concept is retired (each must exist).
fn check_not_retired<'a>(
    conn: &mut Connection,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    for id in ids {
        if concept_retired_at(conn, id)?.is_some() {
            return Err(Error::ConceptRetired(id.to_string()));
        }
    }
    Ok(())
}

/// The ids of every retired concept.
fn retired_ids(conn: &mut Connection) -> Result<BTreeSet<String>> {
    let r = queries::LIST_DEPENDENTS.run(conn, Default::default())?;
    let retired_at = r.header.columns.iter().position(|c| c == "retired_at");
    let mut out = BTreeSet::new();
    for row in &r.rows {
        let is_retired = retired_at
            .map(|i| !matches!(row[i], Value::Null))
            .unwrap_or(false);
        if is_retired && let Value::String(id) = &row[0] {
            out.insert(id.to_string());
        }
    }
    Ok(out)
}

/// A timestamp property's value as an RFC 3339 string, or `None` for null.
fn ts_value(v: &Value) -> Result<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.to_string())),
        other => {
            let shown = other.to_display_string();
            shown
                .parse::<jiff::Timestamp>()
                .map(|t| Some(t.to_string()))
                .map_err(|_| Error::BadValue {
                    field: "retired_at",
                    value: shown,
                })
        }
    }
}

/// The timestamp column `name` of the first row, as an RFC 3339 string.
fn ts_at(r: &QueryResult, name: &'static str) -> Result<Option<String>> {
    match r.header.columns.iter().position(|c| c == name) {
        Some(i) => match r.rows.first().map(|row| &row[i]) {
            Some(v) => ts_value(v),
            None => Ok(None),
        },
        None => Ok(None),
    }
}

/// Runs the guarded `create_requires`: `true` if it created the edge, `false` if the edge was
/// already there, and when it refuses, a typed error that says why.
fn create_requires(conn: &mut Connection, from: &str, to: &str) -> Result<bool> {
    // Checked before the guarded write, not only when it refuses: a cross-subject edge
    // closes no cycle, so the query alone would happily create it (#59).
    check_concepts_exist(conn, [from, to])?;
    if from == to {
        return Err(Error::SelfRequires(from.to_string()));
    }
    check_not_retired(conn, [from, to])?;
    // Prerequisites stay inside one subject (#59).
    check_same_subject(conn, from, to)?;
    let r = queries::CREATE_REQUIRES.run(conn, params([("from", s(from)), ("to", s(to))]));
    if let Some(r) = refused(r)? {
        return flag(&r, "created");
    }
    Err(Error::Cycle {
        from: from.to_string(),
        to: to.to_string(),
    })
}

fn check_concepts_exist<'a>(
    conn: &mut Connection,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    for id in ids {
        if queries::READ_CONCEPT
            .run(conn, params([("id", s(id))]))?
            .rows
            .is_empty()
        {
            return Err(Error::UnknownConcept(id.to_string()));
        }
    }
    Ok(())
}

/// A guarded write's result with its refusal ([`Error::NotApplied`]) as `None`, for the callers
/// here that work out why it was refused.
fn refused(r: Result<QueryResult>) -> Result<Option<QueryResult>> {
    match r {
        Ok(r) => Ok(Some(r)),
        Err(Error::NotApplied { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The boolean column `name` of the first row.
fn flag(r: &QueryResult, name: &'static str) -> Result<bool> {
    let i = r.header.columns.iter().position(|c| c == name);
    match i.and_then(|i| r.rows.first().map(|row| &row[i])) {
        Some(Value::Bool(b)) => Ok(*b),
        v => Err(Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        }),
    }
}

/// Recomputes `dependents` for every concept and writes the counts that changed. Returns how
/// many changed. Run it inside the transaction of the change that made it necessary
/// ([`change`]), so the new counts commit with the change or not at all.
///
/// Two reads (`list_dependents` for the ids and stored counts, `list_requires` for the edges),
/// the count in Rust ([`count_reachable`]), and one `set_dependents` write of the changed counts.
pub fn recompute_dependents(conn: &mut Connection) -> Result<usize> {
    let stored = queries::LIST_DEPENDENTS.run(conn, Default::default())?;
    let retired_at = stored.header.columns.iter().position(|c| c == "retired_at");
    // Concept id -> the concepts that directly require it, over the effective graph only:
    // retired concepts are not nodes here and their edges do not count, so a retired
    // concept's stored count is left as it stands, frozen, and shown only by by-id inspection
    // (why/read_concept/dashboard concept detail), never by list or study reads; counts of live
    // concepts drop whatever reached them only through a retired concept.
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current = BTreeMap::new();
    for row in &stored.rows {
        if retired_at.is_some_and(|i| !matches!(row[i], Value::Null)) {
            continue;
        }
        let id = id_of(&row[0])?;
        current.insert(id.clone(), row[1].clone());
        adj.insert(id, Vec::new());
    }
    for row in &queries::LIST_REQUIRES.run(conn, Default::default())?.rows {
        let (from, to) = (id_of(&row[0])?, id_of(&row[1])?);
        let both_live = adj.contains_key(&to) && adj.contains_key(&from);
        if both_live {
            adj.get_mut(&to).unwrap().push(from);
        }
    }
    let rows: Vec<Value> = count_reachable(&adj)
        .into_iter()
        .filter(|(id, n)| current.get(id) != Some(&Value::Int(*n)))
        .map(|(id, n)| {
            Value::Map(Arc::new(
                [
                    ("id".to_string(), Value::String(id.into())),
                    ("dependents".to_string(), Value::Int(n)),
                ]
                .into_iter()
                .collect(),
            ))
        })
        .collect();
    if rows.is_empty() {
        return Ok(0);
    }
    let n = rows.len();
    let r = queries::SET_DEPENDENTS.run(conn, params([("rows", Value::List(Arc::new(rows)))]))?;
    match r.rows.first().map(|row| &row[0]) {
        Some(Value::Int(u)) if usize::try_from(*u) == Ok(n) => Ok(n),
        _ => Err(Error::NotApplied {
            query: queries::SET_DEPENDENTS.name,
        }),
    }
}

fn id_of(v: &Value) -> Result<String> {
    match v {
        Value::String(id) => Ok(id.to_string()),
        v => Err(Error::BadValue {
            field: "id",
            value: format!("{v:?}"),
        }),
    }
}

/// For each concept in `adj` (a concept mapped to its direct neighbours; every neighbour must
/// also be a key), the number of distinct other concepts reachable from it.
///
/// Bitset dynamic programming over a topological order: a concept's reachable set is the union
/// of its neighbours and their reachable sets, so each edge costs one OR of `n / 64` words and
/// nothing enumerates paths. A concept on a cycle (which `create_requires` never allows) falls
/// back to a breadth-first search, and is not counted as reaching itself.
pub fn count_reachable(adj: &BTreeMap<String, Vec<String>>) -> BTreeMap<String, i64> {
    let ids: Vec<&String> = adj.keys().collect();
    let index: BTreeMap<&String, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let n = ids.len();
    let out: Vec<Vec<usize>> = ids
        .iter()
        .map(|id| {
            adj[*id]
                .iter()
                .filter_map(|t| index.get(t).copied())
                .collect()
        })
        .collect();
    let mut rev: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (x, ts) in out.iter().enumerate() {
        for &t in ts {
            rev[t].push(x);
        }
    }
    let words = n.div_ceil(64);
    let mut bits: Vec<Vec<u64>> = vec![Vec::new(); n];
    let mut pending: Vec<usize> = out.iter().map(Vec::len).collect();
    let mut ready: VecDeque<usize> = (0..n).filter(|&x| pending[x] == 0).collect();
    let mut done = vec![false; n];
    while let Some(x) = ready.pop_front() {
        let mut b = vec![0u64; words];
        for &t in &out[x] {
            b[t / 64] |= 1 << (t % 64);
            for (w, tw) in b.iter_mut().zip(&bits[t]) {
                *w |= tw;
            }
        }
        bits[x] = b;
        done[x] = true;
        for &p in &rev[x] {
            pending[p] -= 1;
            if pending[p] == 0 {
                ready.push_back(p);
            }
        }
    }
    let mut counts = BTreeMap::new();
    for x in 0..n {
        let c = if done[x] {
            bits[x].iter().map(|w| w.count_ones() as i64).sum()
        } else {
            let mut seen = vec![false; n];
            seen[x] = true;
            let mut q = VecDeque::from([x]);
            let mut c = 0;
            while let Some(y) = q.pop_front() {
                for &t in &out[y] {
                    if !seen[t] {
                        seen[t] = true;
                        c += 1;
                        q.push_back(t);
                    }
                }
            }
            c
        };
        counts.insert(ids[x].clone(), c);
    }
    counts
}
