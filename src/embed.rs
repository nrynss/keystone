//! Concept embeddings and concept search.
//!
//! # The embedding contract
//!
//! A store records the model, dimension, metric and normalisation its vectors are made with on
//! its Meta node ([`EmbeddingContract`], fixed when the store is created). Every function here
//! that reads or writes vectors first checks the [`Embedder`]'s contract against the store's
//! ([`check_contract`]) and refuses a different one with [`Error::EmbeddingMismatch`] before
//! running the model or touching the store. `vector_set_embeddings` checks it again in Cypher.
//!
//! # Embedding on add
//!
//! [`add_concepts`] is [`graph::add_concepts`] followed by [`sync_embeddings`]. The graph change
//! commits first; the model runs after, with no transaction open; the vectors are then written in
//! a statement of their own. Inference never runs inside the graph change's transaction, which
//! may be retried up to [`graph::MAX_ATTEMPTS`] times and holds the `GraphClock` (so it would make
//! every other concept-graph change wait or conflict for as long as the model runs).
//!
//! [`sync_embeddings`] embeds every concept whose stored vector is missing or was made from
//! other text (`Concept.embedding_text`, compared with [`concept_text`]): concepts just added,
//! concepts added by `graph::add_concepts` (or any other writer) without an embedder, and concepts
//! renamed by `update_concept`. So a crash between the graph commit and the vector write leaves
//! concepts that the next sync picks up, never a wrong vector.
//!
//! **Who syncs.** [`add_concepts`] and [`update_concept`] sync themselves. Anything that writes
//! concepts another way (`graph::add_concepts`, the raw `update_concept` query) leaves them for
//! the next sync; the MCP layer (T3.1) must use the wrappers here, or call [`sync_embeddings`]
//! after its own writes.
//!
//! **Cost of a sync.** Every sync reads every concept's name, description and stored text (one
//! row each, no vectors) and embeds all that need it, in batches of [`SYNC_BATCH`], each batch one
//! statement. There is no cap per call: the first sync after concepts were added without an
//! embedder embeds all of them, and the caller's connection (a `StoreConn`, which pins the store
//! in the cache) is held throughout. At about 4 ms per text in a batch on the machine measured
//! (see `docs/graph-model.md`), a few hundred concepts take about a second.
//!
//! # Search
//!
//! [`search_concepts`] is hybrid: the nearest concepts by vector (`vector_search_nearest`) and
//! the best keyword matches on name and description (`vector_search_keyword`), fused by
//! reciprocal rank ([`RRF_K`]). A concept without a vector yet is still found by its words.
//! [`similar_concepts`] is the vector half alone, with the cosine score, for duplicate
//! candidates. Neither writes, so both work on a read-only store. Result counts are capped at
//! [`MAX_RESULTS`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use relate::{Connection, Value};

use crate::graph::{self, Added, NewConcept, NewMaterial};
use crate::queries::{self, params, s};
use crate::schema::{self, EmbeddingContract};
use crate::{Error, Result};

/// Name of the vector index on `Concept.embedding` (`queries/vector_concept_index.cypher`).
pub const VECTOR_INDEX: &str = "concept_embedding";
/// The most results [`search_concepts`] and [`similar_concepts`] return.
pub const MAX_RESULTS: usize = 50;
/// How many candidates each half of [`search_concepts`] fetches per result asked for.
pub const CANDIDATES_PER_RESULT: usize = 2;
/// Reciprocal-rank fusion constant: a hit at rank `r` (from 1) in one half adds `1 / (RRF_K + r)`.
pub const RRF_K: f64 = 60.0;
/// Search text beyond this many characters is ignored.
pub const MAX_QUERY_CHARS: usize = 1000;
/// Most terms passed to the full-text index.
pub const MAX_KEYWORD_TERMS: usize = 32;
/// Concepts embedded and written per batch by [`sync_embeddings`].
pub const SYNC_BATCH: usize = 64;

/// A text embedding model. Implementations return one vector per text; callers go through
/// [`embed`], which checks the count, length and finiteness and normalises when the contract
/// says so, so an implementation cannot store a malformed vector.
pub trait Embedder: Send + Sync {
    /// The model, dimension, metric and normalisation of the vectors this embedder makes.
    fn contract(&self) -> &EmbeddingContract;
    /// One vector per text, in order. Prefer [`embed`].
    fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// How this model's cosine similarities read as relevance (see [`Calibration`]). By default,
    /// the calibration of the contract's model name ([`Calibration::for_model`]).
    fn calibration(&self) -> Calibration {
        Calibration::for_model(&self.contract().model)
    }
}

/// How a model's cosine similarity between a search text and a concept turns into relevance.
///
/// Embedding models are anisotropic: bge-small-en-v1.5 gives almost every pair of English texts a
/// positive cosine, unrelated ones included, so "cos > 0" says nothing. A vector hit therefore
/// counts only above `floor_cos`, and its relevance rises linearly from 0 at `floor_cos` to 1 at
/// `full_cos`: `clamp((cos - floor_cos) / (full_cos - floor_cos), 0, 1)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Calibration {
    /// Below or at this cosine a vector hit is noise and is dropped.
    pub floor_cos: f64,
    /// At or above this cosine a vector hit is fully relevant.
    pub full_cos: f64,
}

impl Calibration {
    /// `BAAI/bge-small-en-v1.5`, measured: 20 concepts across four subjects, 20 student search
    /// texts (`bge_calibration_with_the_real_model` in `tests/it/recall.rs`, `#[ignore]`d: it needs
    /// the model in the local cache). Gibberish against any concept peaked at 0.654 and a concept
    /// of another subject at 0.652, while every true match sharing a word scored 0.707 or more
    /// (median 0.814) and paraphrases had a median of 0.752. So a hit must beat 0.66, just above
    /// the noise, and the typical true match (0.82) is fully relevant. `docs/graph-model.md`,
    /// "Recall", has the full distributions.
    pub const BGE_SMALL_EN_V15: Self = Self {
        floor_cos: 0.66,
        full_cos: 0.82,
    };
    /// [`HashEmbedder`]: unrelated texts share no word and are orthogonal (cos 0, up to a rare
    /// bucket collision), and one shared word between a short query and a concept text gives about
    /// 0.15 to 0.3. So any positive cosine is a hit and 0.5 is fully relevant.
    pub const HASHED_WORDS: Self = Self {
        floor_cos: 0.0,
        full_cos: 0.5,
    };
    /// Any other model: a strict floor, so an uncalibrated model errs towards fewer vector hits
    /// (the keyword half still finds concepts by their words).
    pub const UNKNOWN: Self = Self {
        floor_cos: 0.70,
        full_cos: 0.90,
    };

    /// The calibration for a model name (the store contract's `model`).
    pub fn for_model(model: &str) -> Self {
        match model {
            "BAAI/bge-small-en-v1.5" => Self::BGE_SMALL_EN_V15,
            HashEmbedder::MODEL => Self::HASHED_WORDS,
            _ => Self::UNKNOWN,
        }
    }

    /// The relevance of a vector hit with cosine `cos`, 0..1.
    pub fn relevance(&self, cos: f64) -> f64 {
        ((cos - self.floor_cos) / (self.full_cos - self.floor_cos)).clamp(0.0, 1.0)
    }
}

/// The text a concept is embedded from: its name, then its description if it has one.
pub fn concept_text(name: &str, description: &str) -> String {
    let (name, description) = (name.trim(), description.trim());
    if description.is_empty() {
        name.to_string()
    } else {
        format!("{name}: {description}")
    }
}

/// Embeds `texts` with `embedder` and checks the result against its contract: one vector per
/// text, each `dim` long and finite, and unit length (normalised here) when `normalized`.
pub fn embed<E: Embedder + ?Sized>(embedder: &E, texts: &[String]) -> Result<Vec<Vec<f32>>> {
    let contract = embedder.contract();
    let bad = |why: String| Error::Embedding(format!("{}: {why}", contract.model));
    let mut vectors = embedder.embed_texts(texts)?;
    if vectors.len() != texts.len() {
        return Err(bad(format!(
            "returned {} vectors for {} texts",
            vectors.len(),
            texts.len()
        )));
    }
    for v in &mut vectors {
        if i64::try_from(v.len()) != Ok(contract.dim) {
            return Err(bad(format!(
                "returned a {}-dim vector, the contract says {}",
                v.len(),
                contract.dim
            )));
        }
        if !v.iter().all(|x| x.is_finite()) {
            return Err(bad("returned a vector with a NaN or infinite value".into()));
        }
        if contract.normalized {
            let norm = v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
            if norm == 0.0 {
                return Err(bad(
                    "returned a zero vector, which cannot be normalised".into()
                ));
            }
            for x in v.iter_mut() {
                *x = (f64::from(*x) / norm) as f32;
            }
        }
    }
    Ok(vectors)
}

/// Reads the store's contract and refuses an embedder with another one
/// ([`Error::EmbeddingMismatch`]).
pub fn check_contract<E: Embedder + ?Sized>(
    conn: &mut Connection,
    embedder: &E,
) -> Result<EmbeddingContract> {
    let meta = schema::meta(conn)?;
    meta.check_embedding(embedder.contract())?;
    Ok(meta.embedding)
}

// Embedders ------------------------------------------------------------------------------------

/// `BAAI/bge-small-en-v1.5` (384 dims, cosine, normalised) run locally by fastembed on ONNX
/// Runtime. No API key. The weights are the Xenova ONNX export of the model
/// (`Xenova/bge-small-en-v1.5` on Hugging Face, about 128 MB), downloaded on first use into the
/// cache directory (`HF_HOME` if set, which fastembed prefers, else the directory given here) and
/// loaded from there afterwards.
pub struct FastEmbedder {
    model: Mutex<fastembed::TextEmbedding>,
    contract: EmbeddingContract,
}

impl FastEmbedder {
    /// Loads the model, caching its files in `FASTEMBED_CACHE_DIR` if set, else
    /// `.fastembed_cache` in the working directory (fastembed's default). `HF_HOME`, when set,
    /// wins over both (fastembed reads it).
    pub fn new() -> Result<Self> {
        Self::with_cache_dir(fastembed::get_cache_dir())
    }

    /// Loads the model, caching its files in `cache_dir`, unless `HF_HOME` is set: fastembed
    /// then uses that instead.
    pub fn with_cache_dir(cache_dir: impl Into<PathBuf>) -> Result<Self> {
        let options = fastembed::TextInitOptions::new(fastembed::EmbeddingModel::BGESmallENV15)
            .with_cache_dir(cache_dir.into())
            .with_show_download_progress(false);
        let model = fastembed::TextEmbedding::try_new(options)
            .map_err(|e| Error::Embedding(format!("loading BAAI/bge-small-en-v1.5: {e}")))?;
        Ok(Self {
            model: Mutex::new(model),
            contract: EmbeddingContract::default(),
        })
    }
}

impl Embedder for FastEmbedder {
    fn contract(&self) -> &EmbeddingContract {
        &self.contract
    }

    fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.model
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .embed(texts, None)
            .map_err(|e| Error::Embedding(format!("{}: {e}", self.contract.model)))
    }
}

/// A deterministic stand-in for tests: hashed bag of words (each lower-cased word adds ±1 to one
/// of `dim` buckets, by FNV-1a), so texts that share words are similar. No model, no download.
/// Its own contract names the model `keystone/hashed-words`; [`HashEmbedder::with_contract`]
/// lets a test pose as another model to exercise a store made with it.
#[derive(Debug, Clone)]
pub struct HashEmbedder {
    contract: EmbeddingContract,
}

impl HashEmbedder {
    /// Model name of [`HashEmbedder::new`].
    pub const MODEL: &'static str = "keystone/hashed-words";

    /// `dim`-dim vectors, cosine, normalised.
    pub fn new(dim: i64) -> Self {
        Self::with_contract(EmbeddingContract {
            model: Self::MODEL.to_string(),
            dim,
            metric: "cosine".to_string(),
            normalized: true,
        })
    }

    /// The same hashing under another contract (tests only: the vectors are not that model's).
    pub fn with_contract(contract: EmbeddingContract) -> Self {
        Self { contract }
    }
}

impl Embedder for HashEmbedder {
    fn contract(&self) -> &EmbeddingContract {
        &self.contract
    }

    fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let dim = usize::try_from(self.contract.dim)
            .ok()
            .filter(|d| *d > 0)
            .ok_or_else(|| Error::Embedding(format!("bad dimension {}", self.contract.dim)))?;
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0f32; dim];
                for word in words(t) {
                    let h = fnv1a(word.as_bytes());
                    let sign = if h >> 63 == 0 { 1.0 } else { -1.0 };
                    v[(h % dim as u64) as usize] += sign;
                }
                // A text with no words still gets a vector (the contract has no zero vector).
                if v.iter().all(|x| *x == 0.0) {
                    v[0] = 1.0;
                }
                v
            })
            .collect())
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Lower-cased runs of letters and digits.
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
}

// Schema -----------------------------------------------------------------------------------------

/// Creates the concept vector index for `contract` (the store's own, from Meta) if it is missing,
/// then checks it ([`check_vector_index`]): `IF NOT EXISTS` matches by name only, so it would
/// silently keep an index of the wrong size. Run by [`schema::apply`].
pub fn apply_vector_index(conn: &mut Connection, contract: &EmbeddingContract) -> Result<()> {
    queries::VECTOR_CONCEPT_INDEX.run(
        conn,
        params([
            ("dim", Value::Int(contract.dim)),
            ("metric", s(&contract.metric)),
        ]),
    )?;
    check_vector_index(conn, contract)
}

/// Reads the concept vector index back and refuses one that is missing or of another size or
/// metric than `contract` with [`Error::VectorIndexMismatch`] (a missing index reports
/// dimension 0). A read: [`schema::open_read_only`] runs it too, so a store whose Meta was
/// edited fails on open with this error, not with Relate's dimensionality error at search time.
pub fn check_vector_index(conn: &mut Connection, contract: &EmbeddingContract) -> Result<()> {
    let r = queries::VECTOR_INDEX_CONFIG.run(conn, Default::default())?;
    let (dim, metric) = match r.rows.first() {
        Some(row) => (row[0].clone(), row[1].clone()),
        None => (Value::Int(0), s("missing")),
    };
    match (&dim, &metric) {
        (Value::Int(d), Value::String(m))
            if *d == contract.dim && m.eq_ignore_ascii_case(&contract.metric) =>
        {
            Ok(())
        }
        _ => Err(Error::VectorIndexMismatch {
            index: VECTOR_INDEX,
            index_dim: match dim {
                Value::Int(d) => d,
                _ => -1,
            },
            index_metric: match metric {
                Value::String(m) => m.to_string(),
                v => format!("{v:?}"),
            },
            dim: contract.dim,
            metric: contract.metric.clone(),
        }),
    }
}

// Writes -----------------------------------------------------------------------------------------

/// What [`sync_embeddings`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Synced {
    /// Concepts given a new vector, by id.
    pub embedded: Vec<String>,
    /// Concepts renamed (or deleted) between the read and the write: left for the next sync.
    pub skipped: Vec<String>,
}

/// What [`add_concepts`] did.
#[derive(Debug)]
pub struct AddedConcepts {
    /// The graph change, committed.
    pub added: Added,
    /// The vectors written after it, or why they could not be. The graph change is committed
    /// either way; concepts left without a vector are picked up by the next [`sync_embeddings`].
    pub embedded: Result<Synced>,
}

/// [`graph::add_concepts`], then [`sync_embeddings`]: adds the concepts and embeds every concept
/// that needs it (see the module docs for why the model runs after the graph commit).
///
/// A store embedded with another model is refused before anything is written
/// ([`Error::EmbeddingMismatch`]). Inside a caller's transaction both parts join it, and the model
/// runs while it is open.
pub fn add_concepts<E: Embedder + ?Sized>(
    conn: &mut Connection,
    embedder: &E,
    materials: &[NewMaterial],
    concepts: &[NewConcept],
    now: &str,
) -> Result<AddedConcepts> {
    check_contract(conn, embedder)?;
    let added = graph::add_concepts(conn, materials, concepts, now)?;
    let embedded = sync_embeddings(conn, embedder);
    if let Err(e) = &embedded {
        tracing::warn!(error = %e, "concepts added but not embedded; the next sync retries");
    }
    Ok(AddedConcepts { added, embedded })
}

/// Embeds every concept whose vector is missing or stale (made from text other than
/// [`concept_text`] of its current name and description) and stores the vectors, [`SYNC_BATCH`]
/// at a time. Each batch is one statement; outside a transaction a write conflict is retried up
/// to [`graph::MAX_ATTEMPTS`] times, then returned. Refuses another model's embedder
/// ([`Error::EmbeddingMismatch`]) before reading anything else.
pub fn sync_embeddings<E: Embedder + ?Sized>(
    conn: &mut Connection,
    embedder: &E,
) -> Result<Synced> {
    let contract = check_contract(conn, embedder)?;
    let state = queries::VECTOR_EMBEDDING_STATE.run(conn, Default::default())?;
    let mut pending = Vec::new();
    for row in &state.rows {
        let field = |i: usize, name: &'static str| match &row[i] {
            Value::String(v) => Ok(v.to_string()),
            v => Err(Error::BadValue {
                field: name,
                value: format!("{v:?}"),
            }),
        };
        let (id, name, description) =
            (field(0, "id")?, field(1, "name")?, field(2, "description")?);
        let text = concept_text(&name, &description);
        let current = matches!(&row[4], Value::Bool(true))
            && matches!(&row[3], Value::String(t) if **t == *text);
        if !current {
            pending.push((id, name, description, text));
        }
    }
    let mut synced = Synced::default();
    for batch in pending.chunks(SYNC_BATCH) {
        let texts: Vec<String> = batch.iter().map(|p| p.3.clone()).collect();
        let vectors = embed(embedder, &texts)?;
        let rows: Vec<Value> = batch
            .iter()
            .zip(vectors)
            .map(|((id, name, description, text), v)| {
                map([
                    ("id", s(id)),
                    ("name", s(name)),
                    ("description", s(description)),
                    ("text", s(text)),
                    ("embedding", floats(&v)),
                ])
            })
            .collect();
        let p = params([
            ("rows", Value::List(Arc::new(rows))),
            ("model", s(&contract.model)),
            ("dim", Value::Int(contract.dim)),
            ("metric", s(&contract.metric)),
            ("normalized", Value::Bool(contract.normalized)),
        ]);
        let written = write_with_retry(conn, p)?;
        for (id, ..) in batch {
            if written.contains(id) {
                synced.embedded.push(id.clone());
            } else {
                synced.skipped.push(id.clone());
            }
        }
    }
    Ok(synced)
}

/// Runs `vector_set_embeddings` and returns the ids it wrote. Zero rows ([`Error::NotApplied`])
/// means every row was refused by its guard: the contract was checked in Rust just before, so
/// those concepts were renamed or deleted since the read, and are reported as skipped.
fn write_with_retry(conn: &mut Connection, p: queries::Params) -> Result<BTreeSet<String>> {
    let mut attempts = 0;
    let r = loop {
        attempts += 1;
        match queries::VECTOR_SET_EMBEDDINGS.run(conn, p.clone()) {
            Err(Error::Relate(relate::Error::Conflict))
                if !conn.in_transaction() && attempts < graph::MAX_ATTEMPTS =>
            {
                graph::conflict_backoff(attempts);
            }
            Err(Error::NotApplied { .. }) => return Ok(BTreeSet::new()),
            other => break other?,
        }
    };
    Ok(r.rows
        .iter()
        .filter_map(|r| match &r[0] {
            Value::String(id) => Some(id.to_string()),
            _ => None,
        })
        .collect())
}

/// What [`update_concept`] did.
#[derive(Debug)]
pub struct UpdatedConcept {
    /// Whether the concept existed and its new name and description were stored (committed).
    pub updated: bool,
    /// The re-embedding that ran after the update, or why it could not run. The update is
    /// committed either way: an `Err` here does not mean the update failed, only that the vector
    /// still describes the old text until the next [`sync_embeddings`] (retrying is harmless).
    /// `Ok` with nothing embedded when `updated` is `false`.
    pub embedded: Result<Synced>,
}

/// Corrects a concept's name and description (`update_concept`), then re-embeds it with
/// [`sync_embeddings`], so its vector never describes the old text for longer than this call.
/// Refused with [`Error::EmbeddingMismatch`] before anything is written. `updated: false` for an
/// unknown id (nothing written). Once the update has committed this returns `Ok` even if the
/// model then fails: that failure is in [`UpdatedConcept::embedded`] (like
/// [`AddedConcepts::embedded`]), so a caller never reports a committed rename as failed. Code
/// that runs the `update_concept` query directly must run [`sync_embeddings`] afterwards itself.
pub fn update_concept<E: Embedder + ?Sized>(
    conn: &mut Connection,
    embedder: &E,
    id: &str,
    name: &str,
    description: &str,
) -> Result<UpdatedConcept> {
    check_contract(conn, embedder)?;
    match queries::UPDATE_CONCEPT.run(
        conn,
        params([
            ("id", s(id)),
            ("name", s(name)),
            ("description", s(description)),
        ]),
    ) {
        Ok(_) => {}
        Err(Error::NotApplied { .. }) => {
            return Ok(UpdatedConcept {
                updated: false,
                embedded: Ok(Synced::default()),
            });
        }
        Err(e) => return Err(e),
    }
    let embedded = sync_embeddings(conn, embedder);
    if let Err(e) = &embedded {
        tracing::warn!(concept = id, error = %e, "concept updated but not re-embedded; the next sync retries");
    }
    Ok(UpdatedConcept {
        updated: true,
        embedded,
    })
}

/// The stored vector of a concept, or `None` if it has none (or no such concept).
pub fn stored_embedding(conn: &mut Connection, id: &str) -> Result<Option<Vec<f32>>> {
    let r = queries::VECTOR_READ_EMBEDDING.run(conn, params([("id", s(id))]))?;
    match r.rows.first().map(|row| &row[0]) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Vector { coords, .. }) => Ok(Some(
            coords.to_f64_vec().into_iter().map(|x| x as f32).collect(),
        )),
        Some(v) => Err(Error::BadValue {
            field: "embedding",
            value: format!("{v:?}"),
        }),
    }
}

// Search -----------------------------------------------------------------------------------------

/// One concept found by [`search_concepts`] or [`similar_concepts`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConceptHit {
    pub id: String,
    pub name: String,
    pub description: String,
    pub status: String,
    /// The ranking score. [`search_concepts`]: the fused reciprocal-rank score (only the order
    /// means anything). [`similar_concepts`]: the same as `similarity`.
    pub score: f64,
    /// Cosine similarity mapped to 0..1, `(1 + cos) / 2`, when the vector half found it.
    pub similarity: Option<f64>,
    /// Raw BM25 score, when the keyword half found it.
    pub keyword_score: Option<f64>,
}

/// Concepts matching `text`, best first, at most `limit` (capped at [`MAX_RESULTS`]): the vector
/// and keyword halves fused by reciprocal rank (see the module docs). Ties break by id.
///
/// Refused with [`Error::EmbeddingMismatch`] when the store was embedded with another model,
/// before the model runs. Empty `text` or `limit` 0 returns nothing.
pub fn search_concepts<E: Embedder + ?Sized>(
    conn: &mut Connection,
    embedder: &E,
    text: &str,
    limit: usize,
) -> Result<Vec<ConceptHit>> {
    let contract = check_contract(conn, embedder)?;
    let text = clip(text);
    let limit = limit.min(MAX_RESULTS);
    if text.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let candidates = limit * CANDIDATES_PER_RESULT;
    let nearest = nearest(conn, embedder, &contract, text, candidates)?;
    let terms = keyword_query(text);
    let keyword = if terms.is_empty() {
        Vec::new()
    } else {
        hits(queries::VECTOR_SEARCH_KEYWORD.run(
            conn,
            params([
                ("text", s(&terms)),
                ("limit", Value::Int(candidates as i64)),
            ]),
        )?)?
    };
    let mut fused: BTreeMap<String, ConceptHit> = BTreeMap::new();
    for (rank, h) in nearest.into_iter().enumerate() {
        let e = fused
            .entry(h.id.clone())
            .or_insert(ConceptHit { score: 0.0, ..h });
        e.score += 1.0 / (RRF_K + rank as f64 + 1.0);
    }
    for (rank, h) in keyword.into_iter().enumerate() {
        let bm25 = h.score;
        let e = fused.entry(h.id.clone()).or_insert(ConceptHit {
            score: 0.0,
            similarity: None,
            ..h
        });
        e.keyword_score = Some(bm25);
        e.score += 1.0 / (RRF_K + rank as f64 + 1.0);
    }
    let mut out: Vec<ConceptHit> = fused.into_values().collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out.truncate(limit);
    Ok(out)
}

/// Finds advisory duplicates from a single current snapshot. The query vectors were embedded
/// outside the store. Only unchanged source concepts and current vectors outside this batch
/// participate; every eligible vector is ranked before truncation. When `subject_id` is
/// given (#59), only candidates in that subject are proposed — a cross-subject merge would
/// be refused, so a cross-subject candidate is noise. `None` proposes from every subject.
pub fn duplicate_matches(
    conn: &mut Connection,
    new_ids: &std::collections::BTreeSet<String>,
    sources: &[NewConcept],
    vectors: &[Vec<f32>],
    subject_id: Option<&str>,
) -> Result<Vec<(String, String, String, f64)>> {
    let state = queries::DUPLICATE_VECTOR_STATE.run(conn, Default::default())?;
    let mut current = std::collections::BTreeMap::new();
    let mut candidates = Vec::new();
    for row in state.rows {
        if let (Value::String(id), Value::String(name), Value::String(desc)) =
            (&row[0], &row[1], &row[2])
        {
            let text = concept_text(name, desc);
            current.insert(id.to_string(), text.clone());
            if new_ids.contains(id.as_ref()) {
                continue;
            }
            if let Some(want) = subject_id
                && !matches!(&row[5], Value::String(got) if got.as_ref() == want)
            {
                continue;
            }
            if let (Value::String(indexed), Value::Vector { coords, .. }) = (&row[3], &row[4])
                && indexed.as_ref() == text
            {
                let vector = coords.to_f64_vec();
                let norm = vector.iter().map(|x| x * x).sum::<f64>().sqrt();
                if norm > 0.0 && norm.is_finite() {
                    candidates.push((id.to_string(), name.to_string(), vector, norm));
                }
            }
        }
    }
    let mut out = Vec::new();
    for (source, vector) in sources.iter().zip(vectors) {
        if current.get(&source.id) != Some(&concept_text(&source.name, &source.description)) {
            continue;
        }
        let norm = vector
            .iter()
            .map(|x| f64::from(*x).powi(2))
            .sum::<f64>()
            .sqrt();
        if norm == 0.0 || !norm.is_finite() {
            continue;
        }
        let mut hits = Vec::new();
        for (id, name, other, other_norm) in &candidates {
            if other.len() != vector.len() {
                continue;
            }
            let dot: f64 = vector
                .iter()
                .zip(other)
                .map(|(a, b)| f64::from(*a) * b)
                .sum();
            let score = ((1.0 + dot / (norm * other_norm)) / 2.0).clamp(0.0, 1.0);
            if score.is_finite() {
                hits.push((score, id, name));
            }
        }
        hits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        for (score, id, name) in hits.into_iter().take(5) {
            out.push((source.id.clone(), id.clone(), name.clone(), score));
        }
    }
    Ok(out)
}

/// The concepts nearest to `text` by vector alone, most similar first, at most `limit` (capped
/// at [`MAX_RESULTS`]); `score` is the similarity. For duplicate candidates: similar concepts
/// score close to true duplicates, so the caller (the student's AI) decides. Concepts without a
/// vector are not found. Refused with [`Error::EmbeddingMismatch`] like [`search_concepts`].
pub fn similar_concepts<E: Embedder + ?Sized>(
    conn: &mut Connection,
    embedder: &E,
    text: &str,
    limit: usize,
) -> Result<Vec<ConceptHit>> {
    let contract = check_contract(conn, embedder)?;
    let text = clip(text);
    let limit = limit.min(MAX_RESULTS);
    if text.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    nearest(conn, embedder, &contract, text, limit)
}

fn nearest<E: Embedder + ?Sized>(
    conn: &mut Connection,
    embedder: &E,
    contract: &EmbeddingContract,
    text: &str,
    limit: usize,
) -> Result<Vec<ConceptHit>> {
    let v = embed(embedder, &[text.to_string()])?.remove(0);
    let mut out = hits(queries::VECTOR_SEARCH_NEAREST.run(
        conn,
        params([
            ("embedding", floats(&v)),
            ("dim", Value::Int(contract.dim)),
            ("limit", Value::Int(limit as i64)),
        ]),
    )?)?;
    for h in &mut out {
        h.similarity = Some(h.score);
    }
    Ok(out)
}

fn hits(r: relate::QueryResult) -> Result<Vec<ConceptHit>> {
    r.rows
        .iter()
        .map(|row| {
            let string = |i: usize, field: &'static str| match &row[i] {
                Value::String(v) => Ok(v.to_string()),
                v => Err(Error::BadValue {
                    field,
                    value: format!("{v:?}"),
                }),
            };
            let score = match &row[4] {
                Value::Float(f) => *f,
                v => {
                    return Err(Error::BadValue {
                        field: "score",
                        value: format!("{v:?}"),
                    });
                }
            };
            Ok(ConceptHit {
                id: string(0, "id")?,
                name: string(1, "name")?,
                description: string(2, "description")?,
                status: string(3, "status")?,
                score,
                similarity: None,
                keyword_score: None,
            })
        })
        .collect()
}

/// The search text, trimmed and cut to [`MAX_QUERY_CHARS`] characters.
pub(crate) fn clip(text: &str) -> &str {
    let text = text.trim();
    match text.char_indices().nth(MAX_QUERY_CHARS) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// Free text turned into a query the full-text parser accepts: lower-cased words only (no
/// quotes, operators, wildcards, field prefixes or parentheses, which it parses or rejects),
/// distinct, at most [`MAX_KEYWORD_TERMS`]. Empty when the text has no words.
pub fn keyword_query(text: &str) -> String {
    let mut seen = BTreeSet::new();
    words(text)
        .filter(|w| seen.insert(w.clone()))
        .take(MAX_KEYWORD_TERMS)
        .collect::<Vec<_>>()
        .join(" ")
}

fn floats(v: &[f32]) -> Value {
    Value::List(Arc::new(
        v.iter().map(|x| Value::Float(f64::from(*x))).collect(),
    ))
}

fn map<const N: usize>(pairs: [(&str, Value); N]) -> Value {
    Value::Map(Arc::new(
        pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
    ))
}
