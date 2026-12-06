//! Transitive walks over `REQUIRES`, driven from Rust one layer at a time.
//!
//! Why not one `*1..N` query: a variable-length pattern enumerates paths, so on a diamond-heavy
//! graph (every concept requiring every concept in the next layer) the cost is the number of
//! paths, exponential in depth: 10 s for 4 wide x 9 layers. A depth cap hides the problem by
//! silently dropping everything deeper. Here each layer is one indexed query, a visited set means
//! every concept is expanded once, so the cost is polynomial in the size of the reachable
//! subgraph and the walk has no depth limit (it ends when a layer adds nothing new).
//!
//! [`concept_dependents`] walks the other way (`dependent_layer`): what rests on a concept. The
//! stored `dependents` counts are recomputed differently, from the whole edge list at once
//! ([`crate::graph::recompute_dependents`]), which is cheaper when every count is needed.

use std::collections::HashSet;

use relate::Value;

use crate::queries::{self, Query, params, str_list};
use crate::{Error, Result};

/// A concept reached by a walk, with the length of the shortest path to it and the concept it
/// was first reached through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<String>,
    pub depth: i64,
    /// The concept one step nearer the root through which this one was first reached (the root
    /// itself at depth 1). Following `via` back to the root gives a shortest path, e.g.
    /// "Ratios -> rests on -> Fractions". When several concepts at the previous depth lead here,
    /// it is the one with the smallest id.
    pub via: String,
}

fn text(v: &Value, field: &'static str) -> Result<Option<String>> {
    match v {
        Value::String(s) => Ok(Some(s.to_string())),
        Value::Null => Ok(None),
        v => Err(Error::BadValue {
            field,
            value: format!("{v:?}"),
        }),
    }
}

/// Walks outward from `root` by repeating `layer` until it adds nothing new. `layer` takes
/// `$frontier` (a list of concept ids) and returns `id, name, status, via` for each edge from a
/// frontier concept (`via`) to a concept one step away (`id`), ordered by `id, via`.
/// `root` itself is never returned (even if the store holds a cycle). The result is ordered by
/// depth, then id. An unknown `root` gives an empty list.
pub fn walk(conn: &mut relate::Connection, layer: &Query, root: &str) -> Result<Vec<Reached>> {
    let mut seen: HashSet<String> = HashSet::from([root.to_string()]);
    let mut frontier = vec![root.to_string()];
    let mut out = Vec::new();
    let mut depth = 0;
    while !frontier.is_empty() {
        depth += 1;
        let res = layer.run(
            conn,
            params([("frontier", str_list(frontier.iter().map(String::as_str)))]),
        )?;
        let mut next = Vec::new();
        for row in &res.rows {
            let id = text(&row[0], "id")?.ok_or(Error::BadValue {
                field: "id",
                value: "null".into(),
            })?;
            if seen.insert(id.clone()) {
                let via = text(&row[3], "via")?.ok_or(Error::BadValue {
                    field: "via",
                    value: "null".into(),
                })?;
                out.push(Reached {
                    via,
                    name: text(&row[1], "name")?,
                    status: text(&row[2], "status")?,
                    id: id.clone(),
                    depth,
                });
                next.push(id);
            }
        }
        frontier = next;
    }
    out.sort_by(|a, b| (a.depth, &a.id).cmp(&(b.depth, &b.id)));
    Ok(out)
}

/// Every transitive prerequisite of `id`, nearest first.
pub fn concept_prerequisites(conn: &mut relate::Connection, id: &str) -> Result<Vec<Reached>> {
    walk(conn, &queries::PREREQUISITE_LAYER, id)
}

/// Every concept that transitively requires `id` (what rests on it), nearest first.
pub fn concept_dependents(conn: &mut relate::Connection, id: &str) -> Result<Vec<Reached>> {
    walk(conn, &queries::DEPENDENT_LAYER, id)
}
