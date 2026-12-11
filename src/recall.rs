//! Hybrid recall (T5.3): "I'm confused about rates" -> rates, and the weak prerequisites under it.
//!
//! [`recall`] runs **one** Relate statement (`queries/recall.cypher`) that does all of it in the
//! store:
//!
//! 1. **Search.** The vector half (`SEARCH ... VECTOR INDEX concept_embedding`) and the keyword
//!    half (`SEARCH ... FULLTEXT INDEX concept_text`) each fetch [`CANDIDATES_PER_RESULT`] x
//!    `limit` candidates. Each hit gets an **absolute** relevance signal per half, not a rank:
//!    the vector signal from its cosine through the model's [`Calibration`] (0 at or below the
//!    floor, 1 at the full cosine), the keyword signal as the share of the search's content terms
//!    found as whole words in the concept. The two are fused as `1 - (1 - vector)(1 - keyword)`.
//!    Concepts with relevance at least [`MIN_RELEVANCE`] are the *direct hits* (best `limit`).
//!    So a weak match carries little relevance however it ranks, and gibberish finds nothing.
//! 2. **Walk.** From the direct hits, `REQUIRES` is walked breadth-first to the prerequisites,
//!    one layer per `CALL` subquery, up to `depth` hops ([`MAX_DEPTH`]). Each layer expands only
//!    its frontier's edges and skips every concept already reached, so the walk never produces
//!    one row per path, terminates on any graph, and reports each concept once at its shortest
//!    depth.
//! 3. **Rank.** `score = 0.5 relevance + 0.5 anchor x structure` (see [`Recalled`]): the
//!    structure of a concept counts as far as the hit it belongs to is relevant (`anchor`: a
//!    hit's own relevance, a walked concept's best root's). Concepts reached only by the walk have
//!    relevance 0, so they rank on their structure scaled by their root's relevance. Ties break
//!    by depth, then id. Candidates that cannot reach the top `limit` are pruned, exactly, before
//!    their slips are counted (the cost and timings are in `docs/graph-model.md`, "Recall").
//!
//! The vector half needs an embedder whose contract matches the store. Without one
//! (`--embedder none`, or the model not loaded yet), with another model's embedder, or when the
//! model fails on the search text, the statement runs with a null vector and the vector half
//! finds nothing: recall is then keyword plus graph, and [`VectorHalf`] says why. A concept with
//! no vector, or a stale one, is still found by its words through the keyword half.
//!
//! Relate 1.6.0 does not support the `COMBINE ... USING WRRF` search source, so fusion is
//! written out in Cypher over two searching `CALL` subqueries of the same statement; see
//! `docs/graph-model.md`, "Recall".

use std::collections::BTreeSet;

use relate::{Connection, QueryResult, Value};

use crate::embed::{self, Calibration, Embedder};
use crate::queries::{self, params, s, str_list};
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
/// A direct hit needs at least this relevance (0..1). Below it a match is too weak to count:
/// a vector hit barely over its model's floor, with no keyword support.
pub const MIN_RELEVANCE: f64 = 0.1;
/// Slips in this many days before `now` count as recent (a literal in the query).
pub const RECENT_SLIP_DAYS: i64 = 30;
/// Recent slips at which the slip signal saturates at 1 (a literal in the query).
pub const SLIP_SATURATION: i64 = 3;

/// English function words left out of the keyword half and of the keyword signal's denominator
/// ("confused about rates" searches `confused rates`): they match unrelated concepts and dilute
/// the share of terms matched. A text made only of them ("what is it") has no keyword half:
/// function words would match nearly every description.
pub const STOPWORDS: &[&str] = &[
    "a", "about", "after", "again", "all", "am", "an", "and", "any", "are", "as", "at", "be",
    "because", "been", "before", "being", "but", "by", "can", "could", "did", "do", "does",
    "doing", "dont", "for", "from", "get", "got", "had", "has", "have", "having", "he", "her",
    "him", "his", "how", "i", "if", "im", "in", "into", "is", "it", "its", "just", "me", "my",
    "no", "not", "of", "on", "or", "our", "out", "please", "really", "she", "so", "some", "still",
    "than", "that", "the", "their", "them", "then", "there", "these", "they", "this", "those",
    "to", "too", "up", "very", "was", "we", "were", "what", "when", "where", "which", "while",
    "who", "why", "will", "with", "would", "you", "your",
];

/// The search's content terms: [`embed::keyword_query`]'s words (lower-cased letters and digits,
/// distinct, at most [`embed::MAX_KEYWORD_TERMS`]) without [`STOPWORDS`]. Empty when the text
/// has only stopwords.
pub fn content_terms(text: &str) -> Vec<String> {
    let all: Vec<String> = embed::keyword_query(text)
        .split(' ')
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let stop: BTreeSet<&str> = STOPWORDS.iter().copied().collect();
    all.into_iter()
        .filter(|w| !stop.contains(w.as_str()))
        .collect()
}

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
    /// The embedder is another model than the store's (keyword plus graph only); the message says
    /// which.
    Mismatch(String),
    /// The embedder failed on the search text (keyword plus graph only); the error is logged.
    Failed(String),
}

/// A concept named in a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub id: String,
    pub name: String,
}

/// Why a concept is in the results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// Found by the search itself (vector, keyword or both).
    Hit,
    /// Reached by the walk: a prerequisite, `depth` hops down, of the direct hits `of` (every hit
    /// that reaches it at that shortest depth, best hit first; at most `limit` of them), through
    /// `via` (the concept one hop nearer the first of them; `via == of[0]` at depth 1). A hit that
    /// reaches it only by a longer path is not listed.
    Prerequisite { of: Vec<Named>, via: Named },
}

/// One recalled concept, with every part of its score.
///
/// - `vector_signal`: `clamp((cos - floor) / (full - floor), 0, 1)` by the model's
///   [`Calibration`], 0 when the vector half did not find it.
/// - `keyword_signal`: the share of [`content_terms`] found as whole words in its name or
///   description, 0 when the keyword half did not find it.
/// - `relevance = 1 - (1 - vector_signal)(1 - keyword_signal)`; 0 for a walk-only concept.
/// - `need`: [`status_need`] of its status.
/// - `slip_signal`: `min(recent_slips, 3) / 3`, slips in the [`RECENT_SLIP_DAYS`] before `now`.
/// - `load`: `dependents / max dependents in the store` (0 when no concept has dependents).
/// - `structure = 0.5 need + 0.25 slip_signal + 0.25 load`.
/// - `anchor`: its own relevance for a hit; for a walk-only concept, the relevance of the best
///   hit it is a prerequisite of.
/// - `score = 0.5 relevance + 0.5 anchor x structure`.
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
    /// The cosine with the search text, when the vector half found it above the floor.
    pub cosine: Option<f64>,
    /// Raw BM25, when the keyword half found it.
    pub keyword_score: Option<f64>,
    /// How many content terms it contains, when the keyword half found it.
    pub matched_terms: Option<i64>,
    pub vector_signal: f64,
    pub keyword_signal: f64,
    pub need: f64,
    pub slip_signal: f64,
    pub load: f64,
    pub structure: f64,
    pub relevance: f64,
    pub anchor: f64,
    pub score: f64,
}

/// What [`recall`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct Recall {
    /// Best first: score, then depth, then id.
    pub results: Vec<Recalled>,
    pub vector: VectorHalf,
    /// The calibration the vector half used (the embedder's, or the store model's).
    pub calibration: Calibration,
}

/// Concepts for `text`: direct hits and their prerequisites up to `depth` hops, ranked on
/// relevance and structure, at most `limit` (capped at [`MAX_LIMIT`]; `depth` at [`MAX_DEPTH`]).
/// One statement; a read, so it works on a read-only store.
///
/// `embedder`: `None` for keyword plus graph only. One whose contract differs from the store's is
/// not used ([`VectorHalf::Mismatch`]): recall falls back to keyword plus graph rather than
/// failing. Empty `text` or `limit` 0 finds nothing. `now` (UTC, with a `Z`) dates the recent
/// slips.
pub fn recall(
    conn: &mut Connection,
    embedder: Option<&dyn Embedder>,
    text: &str,
    limit: usize,
    depth: u32,
    now: &str,
) -> Result<Recall> {
    recall_subject(conn, embedder, text, limit, depth, now, None)
}

/// [`recall`] restricted to one subject (#59): both search halves only return that
/// subject's concepts, so the prerequisite walk stays inside it. `None` searches every
/// subject (cross-subject recall).
#[allow(clippy::too_many_arguments)]
pub fn recall_subject(
    conn: &mut Connection,
    embedder: Option<&dyn Embedder>,
    text: &str,
    limit: usize,
    depth: u32,
    now: &str,
    subject_id: Option<&str>,
) -> Result<Recall> {
    let limit = limit.min(MAX_LIMIT);
    let depth = depth.min(MAX_DEPTH);
    let text = embed::clip(text);
    let meta = crate::schema::meta(conn)?;
    let contract = meta.embedding.clone();
    let mut calibration = Calibration::for_model(&contract.model);
    let empty = text.is_empty() || limit == 0;
    let (vector, vector_half) = match embedder {
        None => (Value::Null, VectorHalf::NoEmbedder),
        Some(e) => match meta
            .check_embedding(e.contract())
            .map_err(|e| e.to_string())
        {
            Err(why) => {
                tracing::warn!(error = %why, "recall: the embedder is not the store's model; keyword and graph only");
                (Value::Null, VectorHalf::Mismatch(why))
            }
            Ok(()) if empty => (Value::Null, VectorHalf::Used),
            Ok(()) => {
                calibration = e.calibration();
                match embed::embed(e, &[text.to_string()]) {
                    Ok(mut v) => (floats(&v.remove(0)), VectorHalf::Used),
                    Err(err) => {
                        tracing::warn!(error = %err, "recall: the model failed on the search text; keyword and graph only");
                        (Value::Null, VectorHalf::Failed(err.to_string()))
                    }
                }
            }
        },
    };
    if empty {
        return Ok(Recall {
            results: Vec::new(),
            vector: vector_half,
            calibration,
        });
    }
    let terms = content_terms(text);
    let r = queries::RECALL.run(
        conn,
        params([
            ("embedding", vector),
            ("dim", Value::Int(contract.dim)),
            ("floor_cos", Value::Float(calibration.floor_cos)),
            ("full_cos", Value::Float(calibration.full_cos)),
            ("terms", s(&terms.join(" "))),
            ("term_list", str_list(terms.iter().map(String::as_str))),
            (
                "candidates",
                Value::Int((limit * CANDIDATES_PER_RESULT) as i64),
            ),
            ("min_relevance", Value::Float(MIN_RELEVANCE)),
            ("limit", Value::Int(limit as i64)),
            ("depth", Value::Int(i64::from(depth))),
            ("rrf_k", Value::Float(embed::RRF_K)),
            ("now", s(now)),
            (
                "subject_id",
                match subject_id {
                    Some(id) => s(id),
                    None => Value::Null,
                },
            ),
        ]),
    )?;
    Ok(Recall {
        results: parse(&r)?,
        vector: vector_half,
        calibration,
    })
}

const COLUMNS: [&str; 22] = [
    "id",
    "name",
    "description",
    "status",
    "dependents",
    "recent_slips",
    "depth",
    "prerequisite_of",
    "via",
    "via_name",
    "cosine",
    "vector_signal",
    "keyword_score",
    "matched_terms",
    "keyword_signal",
    "need",
    "slip_signal",
    "load",
    "structure",
    "relevance",
    "anchor",
    "score",
];

fn parse(r: &QueryResult) -> Result<Vec<Recalled>> {
    let names = &COLUMNS;
    let bad = |field: &'static str, v: &Value| Error::BadValue {
        field,
        value: format!("{v:?}"),
    };
    let idx: Vec<usize> = names
        .iter()
        .map(|n| {
            r.header
                .columns
                .iter()
                .position(|c| c == n)
                .ok_or(Error::BadValue {
                    field: n,
                    value: "missing column".into(),
                })
        })
        .collect::<Result<_>>()?;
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
        let opt = |i: usize| !matches!(get(i), Value::Null);
        let depth = u32::try_from(int(6)?).map_err(|_| bad("depth", get(6)))?;
        let roots: Vec<Named> = match get(7) {
            Value::List(items) => items
                .iter()
                .map(|m| match m {
                    Value::Map(m) => match (m.get("id"), m.get("name")) {
                        (Some(Value::String(id)), Some(Value::String(name))) => Ok(Named {
                            id: id.to_string(),
                            name: name.to_string(),
                        }),
                        _ => Err(bad("prerequisite_of", get(7))),
                    },
                    _ => Err(bad("prerequisite_of", get(7))),
                })
                .collect::<Result<_>>()?,
            v => return Err(bad("prerequisite_of", v)),
        };
        let why = match (depth, opt_string(8)?) {
            (0, None) if roots.is_empty() => Why::Hit,
            (d, Some(via)) if d > 0 && !roots.is_empty() => Why::Prerequisite {
                of: roots,
                via: Named {
                    id: via,
                    name: string(9)?,
                },
            },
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
            cosine: if opt(10) { Some(float(10)?) } else { None },
            vector_signal: float(11)?,
            keyword_score: if opt(12) { Some(float(12)?) } else { None },
            matched_terms: if opt(13) { Some(int(13)?) } else { None },
            keyword_signal: float(14)?,
            need: float(15)?,
            slip_signal: float(16)?,
            load: float(17)?,
            structure: float(18)?,
            relevance: float(19)?,
            anchor: float(20)?,
            score: float(21)?,
        });
    }
    Ok(out)
}

fn floats(v: &[f32]) -> Value {
    Value::List(std::sync::Arc::new(
        v.iter().map(|x| Value::Float(f64::from(*x))).collect(),
    ))
}
