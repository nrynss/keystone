//! Concept-graph writes: concepts with their prerequisites and materials, `REQUIRES` edges added
//! and removed, and the stored `Concept.dependents` count kept up to date.
//!
//! Every write here runs in one Relate transaction together with the dependents recompute
//! ([`atomically`]), so a refused edge, a failed statement or a failed recompute leaves the store
//! exactly as it was: never a half-added batch, never stale dependents.
//!
//! `dependents` is the number of distinct concepts that transitively require a concept. It is
//! recomputed for the whole store on every change ([`recompute_dependents`]): read every
//! concept's stored count and every `REQUIRES` edge, count in Rust with no path enumeration
//! ([`count_reachable`]) and write back only the counts that changed. Why the whole store and not
//! only the concepts an edge can affect, and why not the layer walk: see `docs/graph-model.md`,
//! "Dependents".

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use relate::{Connection, Value};

use crate::queries::{self, params, s};
use crate::{Error, Result};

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

/// A syllabus, chapter or notes that concepts are extracted from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewMaterial {
    pub id: String,
    pub title: String,
    pub source: String,
}

/// What [`add_concepts`] wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Added {
    /// The concept ids, in the order given. A concept that already existed keeps its fields.
    pub concepts: Vec<String>,
    /// `REQUIRES` edges written (an edge that already existed counts too).
    pub edges: usize,
    /// Concepts whose stored `dependents` changed.
    pub dependents_changed: usize,
}

/// Runs `f` in one transaction and commits it, or rolls it back if `f` fails. If the caller
/// already has a transaction open on `conn`, `f` joins it and the caller commits.
pub fn atomically<T>(
    conn: &mut Connection,
    f: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    if conn.in_transaction() {
        return f(conn);
    }
    conn.begin()?;
    match f(conn) {
        Ok(v) => match conn.commit() {
            Ok(_) => Ok(v),
            Err(e) => {
                // A refused commit (a write conflict, a failed statement) can leave the
                // transaction open; close it so the connection is usable again.
                if conn.in_transaction() {
                    let _ = conn.rollback();
                }
                Err(e.into())
            }
        },
        Err(e) => {
            // The original error is what the caller needs; a failed rollback leaves nothing
            // committed either (dropping the connection rolls back too).
            let _ = conn.rollback();
            Err(e)
        }
    }
}

/// Applies a concept-graph change and recomputes `dependents`, in one transaction. `change` runs
/// first; the recompute sees its writes. Returns `change`'s value and the number of concepts
/// whose `dependents` changed.
pub fn change<T>(
    conn: &mut Connection,
    change: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<(T, usize)> {
    atomically(conn, |conn| {
        let v = change(conn)?;
        let n = recompute_dependents(conn)?;
        Ok((v, n))
    })
}

/// Adds materials and concepts with their prerequisites and material links, then recomputes
/// `dependents`, all in one transaction: if any part is refused (an unknown prerequisite or
/// material, a self-requirement, a cycle) nothing is written and the typed error says why.
/// Repeating a call is harmless: existing concepts, materials and edges are kept as they are.
/// `now` is UTC RFC 3339 with a `Z`.
pub fn add_concepts(
    conn: &mut Connection,
    materials: &[NewMaterial],
    concepts: &[NewConcept],
    now: &str,
) -> Result<Added> {
    let (mut added, n) = change(conn, |conn| {
        for m in materials {
            queries::CREATE_MATERIAL.run_applied(
                conn,
                params([
                    ("id", s(&m.id)),
                    ("title", s(&m.title)),
                    ("source", s(&m.source)),
                    ("now", s(now)),
                ]),
            )?;
        }
        for c in concepts {
            queries::CREATE_CONCEPT.run_applied(
                conn,
                params([
                    ("id", s(&c.id)),
                    ("name", s(&c.name)),
                    ("description", s(&c.description)),
                    ("now", s(now)),
                ]),
            )?;
        }
        let mut edges = 0;
        for c in concepts {
            for m in &c.materials {
                let r = queries::LINK_CONCEPT_MATERIAL.run(
                    conn,
                    params([("concept_id", s(&c.id)), ("material_id", s(m))]),
                )?;
                if r.rows.is_empty() {
                    return Err(Error::UnknownMaterial(m.clone()));
                }
            }
            for p in &c.prerequisites {
                create_requires(conn, &c.id, p)?;
                edges += 1;
            }
        }
        Ok(Added {
            concepts: concepts.iter().map(|c| c.id.clone()).collect(),
            edges,
            dependents_changed: 0,
        })
    })?;
    added.dependents_changed = n;
    Ok(added)
}

/// Adds `(from)-[:REQUIRES]->(to)` (`to` is a prerequisite of `from`) and recomputes
/// `dependents`, in one transaction. Returns the number of concepts whose `dependents` changed.
/// Refused with [`Error::UnknownConcept`], [`Error::SelfRequires`] or [`Error::Cycle`]; an edge
/// that already exists is kept.
pub fn add_requires(conn: &mut Connection, from: &str, to: &str) -> Result<usize> {
    Ok(change(conn, |conn| create_requires(conn, from, to))?.1)
}

/// Removes `(from)-[:REQUIRES]->(to)` and recomputes `dependents`, in one transaction. Returns
/// `false` (and writes nothing) when there is no such edge, so a repeat is harmless.
pub fn remove_requires(conn: &mut Connection, from: &str, to: &str) -> Result<bool> {
    atomically(conn, |conn| {
        let r = queries::DELETE_REQUIRES.run(conn, params([("from", s(from)), ("to", s(to))]))?;
        if r.rows.is_empty() {
            return Ok(false);
        }
        recompute_dependents(conn)?;
        Ok(true)
    })
}

/// Runs the guarded `create_requires` and, when it refuses, says why.
fn create_requires(conn: &mut Connection, from: &str, to: &str) -> Result<()> {
    let r = queries::CREATE_REQUIRES.run(conn, params([("from", s(from)), ("to", s(to))]))?;
    if !r.rows.is_empty() {
        return Ok(());
    }
    for id in [from, to] {
        if queries::READ_CONCEPT
            .run(conn, params([("id", s(id))]))?
            .rows
            .is_empty()
        {
            return Err(Error::UnknownConcept(id.to_string()));
        }
    }
    if from == to {
        return Err(Error::SelfRequires(from.to_string()));
    }
    Err(Error::Cycle {
        from: from.to_string(),
        to: to.to_string(),
    })
}

/// Recomputes `dependents` for every concept and writes the counts that changed. Returns how
/// many changed. Run it inside the transaction of the change that made it necessary
/// ([`change`]), so the new counts commit with the change or not at all.
///
/// Two reads (`list_dependents` for the ids and stored counts, `list_requires` for the edges),
/// the count in Rust ([`count_reachable`]), and one `set_dependents` write of the changed counts.
pub fn recompute_dependents(conn: &mut Connection) -> Result<usize> {
    let stored = queries::LIST_DEPENDENTS.run(conn, Default::default())?;
    // Concept id -> the concepts that directly require it.
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current = BTreeMap::new();
    for row in &stored.rows {
        let id = id_of(&row[0])?;
        current.insert(id.clone(), row[1].clone());
        adj.insert(id, Vec::new());
    }
    for row in &queries::LIST_REQUIRES.run(conn, Default::default())?.rows {
        let (from, to) = (id_of(&row[0])?, id_of(&row[1])?);
        adj.entry(to).or_default().push(from);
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
