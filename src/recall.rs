//! Hybrid recall (T5.3): "I'm confused about rates" -> rates, and the weak prerequisites under it.
//!
//! [`recall`] runs **one** Relate statement (`queries/recall.cypher`) that does all of it in the
//! store:
//!
//! 1. **Search.** The vector half (`SEARCH ... VECTOR INDEX concept_embedding`, hits above
//!    [`MIN_SIMILARITY`]) and the keyword half (`SEARCH ... FULLTEXT INDEX concept_text`) each
//!    fetch [`CANDIDATES_PER_RESULT`] x `limit` candidates; they are fused by reciprocal rank
//!    (`1 / (RRF_K + rank)` from each half, [`embed::RRF_K`]) and the best `limit` are the
//!    *direct hits*.
//! 2. **Walk.** From the direct hits, `REQUIRES` is walked breadth-first to the prerequisites,
//!    one layer per `CALL` subquery, up to `depth` hops ([`MAX_DEPTH`]). Each layer expands only
//!    its frontier's edges and skips every concept already reached, so the walk costs the edges of
//!    the reachable subgraph (never one row per path), terminates on any graph, and reports each
//!    concept once at its shortest depth.
//! 3. **Rank.** Every result gets a structure score and a relevance score, each in 0..1, and
//!    `score = 0.5 structure + 0.5 relevance` (see [`STRUCTURE_WEIGHT`] and the docs on
//!    [`Recalled`]). Concepts reached only by the walk have relevance 0, so they rank on structure
//!    alone. Ties break by depth, then id.
//!
//! The vector half needs an embedder whose contract matches the store. Without one
//! (`--embedder none`, or the model not loaded yet) the statement runs with a null vector and the
//! vector half finds nothing: recall is then keyword plus graph. If the model fails on the search
//! text, the same fallback is taken and reported ([`VectorHalf::Failed`]). A concept with no
//! vector, or a stale one, is still found by its words through the keyword half.
//!
//! Relate 1.5.0 cannot fuse the two indexes in one `SEARCH` (its `COMBINE ... USING WRRF` is
//! behind the process-wide `RELATE_PREVIEW=hybrid-search` gate), so the fusion is written out in
//! Cypher over two searching `CALL` subqueries of the same statement; see `docs/graph-model.md`,
//! "Recall".

use relate::{Connection, QueryResult, Value};

use crate::embed::{self, Embedder};
use crate::queries::{self, params, s};
use crate::{Error, Result};

/// Most results [`recall`] returns (and most direct hits it walks from).
pub const MAX_LIMIT: usize = 50;
/// Results when the caller does not say.
pub const DEFAULT_LIMIT: usize = 10;
/// Deepest walk: the query has this many layers.
pub const MAX_DEPTH: u32 = 4;
/// Walk depth when the caller does not say.
pub const DEFAULT_DEPTH: u32 = 2;
/// Candidates each search half fetches per result asked for.
pub const CANDIDATES_PER_RESULT: usize = 2;
/// A vector hit must score above this (`(1 + cos) / 2`; 0.5 is orthogonal, so this is `cos > 0`).
/// The vector half is a nearest-k scan, so without a floor every concept of a small store would be
/// a "hit". With `bge` nearly every pair of texts has `cos > 0`; there the fused rank and the
/// limit do the work.
pub const MIN_SIMILARITY: f64 = 0.5;
/// Weight of the structure score in the final score (and `1 -` this for relevance).
pub const STRUCTURE_WEIGHT: f64 = 0.5;
/// Slips in this many days before `now` count as recent (a literal in the query).
pub const RECENT_SLIP_DAYS: i64 = 30;
/// Recent slips at which the slip signal saturates at 1 (a literal in the query).
pub const SLIP_SATURATION: i64 = 3;

/// The status part of the structure score (`need`), as the query computes it: how much a concept
/// in this status needs attention.
pub fn status_need(status: &str) -> f64 {
    match status {
        "slipped" => 1.0,
        "due" => 0.8,
        "not_started" => 0.7,
        "seen" => 0.6,
        "practising" => 0.35,
        _ => 0.0,
    }
}

/// Whether the vector half ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VectorHalf {
    /// It ran with the search text's vector.
    Used,
    /// No embedder (keyword plus graph only).
    NoEmbedder,
    /// The embedder failed on the search text (keyword plus graph only); the error is logged.
    Failed(String),
}

/// Why a concept is in the results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// Found by the search itself (vector, keyword or both).
    Hit,
    /// Reached by the walk: a prerequisite, `depth` hops down, of the direct hit `of`, through
    /// `via` (the concept one hop nearer `of` that requires it; `via == of` at depth 1).
    Prerequisite {
        of: String,
        of_name: String,
        via: String,
        via_name: String,
    },
}

/// One recalled concept, with every part of its score.
///
/// - `need`: [`status_need`] of its status.
/// - `slip_signal`: `min(recent_slips, 3) / 3`, slips in the [`RECENT_SLIP_DAYS`] before `now`.
/// - `load`: `dependents / max dependents in the store` (0 when no concept has dependents).
/// - `structure = 0.5 need + 0.25 slip_signal + 0.25 load`.
/// - `relevance`: its fused reciprocal-rank score over the best direct hit's (1 for the best
///   hit), 0 for a concept reached only by the walk.
/// - `score = 0.5 structure + 0.5 relevance`.
#[derive(Debug, Clone, PartialEq)]
pub struct Recalled {
    pub id: String,
    pub name: String,
    pub description: String,
    pub status: String,
    pub dependents: i64,
    pub recent_slips: i64,
    /// 0 for a direct hit, else the shortest number of `REQUIRES` hops from its direct hit.
    pub depth: u32,
    pub why: Why,
    /// `(1 + cos) / 2` when the vector half found it.
    pub similarity: Option<f64>,
    /// Raw BM25 when the keyword half found it.
    pub keyword_score: Option<f64>,
    pub need: f64,
    pub slip_signal: f64,
    pub load: f64,
    pub structure: f64,
    pub relevance: f64,
    pub score: f64,
}

/// What [`recall`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct Recall {
    /// Best first: score, then depth, then id.
    pub results: Vec<Recalled>,
    pub vector: VectorHalf,
}

/// Concepts for `text`: direct hits and their prerequisites up to `depth` hops, ranked half on
/// structure and half on relevance, at most `limit` (capped at [`MAX_LIMIT`]; `depth` at
/// [`MAX_DEPTH`]). One statement; a read, so it works on a read-only store.
///
/// `embedder`: `None` for keyword plus graph only. One whose contract differs from the store's is
/// refused ([`Error::EmbeddingMismatch`]) before the model runs. Empty `text` or `limit` 0 finds
/// nothing. `now` (UTC, with a `Z`) dates the recent slips.
pub fn recall(
    conn: &mut Connection,
    embedder: Option<&dyn Embedder>,
    text: &str,
    limit: usize,
    depth: u32,
    now: &str,
) -> Result<Recall> {
    let limit = limit.min(MAX_LIMIT);
    let depth = depth.min(MAX_DEPTH);
    let text = embed::clip(text);
    let contract = match embedder {
        Some(e) => embed::check_contract(conn, e)?,
        None => crate::schema::meta(conn)?.embedding,
    };
    let (vector, vector_half) = match embedder {
        None => (Value::Null, VectorHalf::NoEmbedder),
        Some(e) => {
            if text.is_empty() || limit == 0 {
                (Value::Null, VectorHalf::Used)
            } else {
                match embed::embed(e, &[text.to_string()]) {
                    Ok(mut v) => (floats(&v.remove(0)), VectorHalf::Used),
                    Err(err) => {
                        tracing::warn!(error = %err, "recall: the model failed on the search text; keyword and graph only");
                        (Value::Null, VectorHalf::Failed(err.to_string()))
                    }
                }
            }
        }
    };
    if text.is_empty() || limit == 0 {
        return Ok(Recall {
            results: Vec::new(),
            vector: vector_half,
        });
    }
    let r = queries::RECALL.run(
        conn,
        params([
            ("embedding", vector),
            ("dim", Value::Int(contract.dim)),
            ("min_similarity", Value::Float(MIN_SIMILARITY)),
            ("terms", s(&embed::keyword_query(text))),
            (
                "candidates",
                Value::Int((limit * CANDIDATES_PER_RESULT) as i64),
            ),
            ("limit", Value::Int(limit as i64)),
            ("depth", Value::Int(i64::from(depth))),
            ("rrf_k", Value::Float(embed::RRF_K)),
            ("now", s(now)),
        ]),
    )?;
    Ok(Recall {
        results: parse(&r)?,
        vector: vector_half,
    })
}

fn parse(r: &QueryResult) -> Result<Vec<Recalled>> {
    let col = |name: &'static str| -> Result<usize> {
        r.header
            .columns
            .iter()
            .position(|c| c.as_str() == name)
            .ok_or(Error::BadValue {
                field: name,
                value: "missing column".into(),
            })
    };
    let bad = |field: &'static str, v: &Value| Error::BadValue {
        field,
        value: format!("{v:?}"),
    };
    let names = [
        "id",
        "name",
        "description",
        "status",
        "dependents",
        "recent_slips",
        "depth",
        "prerequisite_of",
        "prerequisite_of_name",
        "via",
        "via_name",
        "similarity",
        "keyword_score",
        "need",
        "slip_signal",
        "load",
        "relevance",
        "structure",
        "score",
    ];
    let idx: Vec<usize> = names.iter().map(|n| col(n)).collect::<Result<_>>()?;
    let mut out = Vec::with_capacity(r.rows.len());
    for row in &r.rows {
        let get = |i: usize| &row[idx[i]];
        let string = |i: usize| match get(i) {
            Value::String(v) => Ok(v.to_string()),
            v => Err(bad(names[i], v)),
        };
        let opt_string = |i: usize| match get(i) {
            Value::Null => Ok(None),
            Value::String(v) => Ok(Some(v.to_string())),
            v => Err(bad(names[i], v)),
        };
        let int = |i: usize| match get(i) {
            Value::Int(n) => Ok(*n),
            v => Err(bad(names[i], v)),
        };
        let float = |i: usize| match get(i) {
            Value::Float(f) => Ok(*f),
            Value::Int(n) => Ok(*n as f64),
            v => Err(bad(names[i], v)),
        };
        let opt_float = |i: usize| match get(i) {
            Value::Null => Ok(None),
            _ => float(i).map(Some),
        };
        let depth = u32::try_from(int(6)?).map_err(|_| bad("depth", get(6)))?;
        let why = match (opt_string(7)?, opt_string(9)?) {
            (Some(of), Some(via)) if depth > 0 => Why::Prerequisite {
                of,
                of_name: string(8)?,
                via,
                via_name: string(10)?,
            },
            (None, None) if depth == 0 => Why::Hit,
            _ => return Err(bad("prerequisite_of", get(7))),
        };
        out.push(Recalled {
            id: string(0)?,
            name: string(1)?,
            description: opt_string(2)?.unwrap_or_default(),
            status: string(3)?,
            dependents: int(4)?,
            recent_slips: int(5)?,
            depth,
            why,
            similarity: opt_float(11)?,
            keyword_score: opt_float(12)?,
            need: float(13)?,
            slip_signal: float(14)?,
            load: float(15)?,
            relevance: float(16)?,
            structure: float(17)?,
            score: float(18)?,
        });
    }
    Ok(out)
}

fn floats(v: &[f32]) -> Value {
    Value::List(std::sync::Arc::new(
        v.iter().map(|x| Value::Float(f64::from(*x))).collect(),
    ))
}
