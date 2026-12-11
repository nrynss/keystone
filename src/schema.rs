//! The graph schema: constraints, indexes and the per-store Meta node.
//!
//! [`apply`] is run on every open. Each statement uses `IF NOT EXISTS` and the Meta
//! node is created with `MERGE … ON CREATE`, so applying it again changes nothing.

use std::path::Path;

use relate::{Connection, Database, Value};

use crate::queries::{self, params, s};
use crate::time;
use crate::{Error, Result};

/// Version of the graph model in `docs/graph-model.md`, stored on the Meta node.
pub const SCHEMA_VERSION: i64 = 5;

/// The embedding model, dimension and vector convention a store's vectors are made with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingContract {
    pub model: String,
    pub dim: i64,
    /// Similarity the vector index uses: `"cosine"`.
    pub metric: String,
    /// Whether the stored vectors are unit length.
    pub normalized: bool,
}

impl Default for EmbeddingContract {
    /// fastembed's `BAAI/bge-small-en-v1.5`, 384 dimensions, cosine, normalised (the model the
    /// spike used).
    fn default() -> Self {
        Self {
            model: "BAAI/bge-small-en-v1.5".to_string(),
            dim: 384,
            metric: "cosine".to_string(),
            normalized: true,
        }
    }
}

/// What a new store is created with. An existing store keeps its own values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreConfig {
    pub embedding: EmbeddingContract,
    /// The student's IANA timezone, e.g. `"Asia/Kolkata"`; decides which local day an answer
    /// falls on (computed by the answer queries in Relate). Must be a zone both jiff and Relate
    /// know; checked when the store is opened.
    pub timezone: String,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            embedding: EmbeddingContract::default(),
            timezone: "UTC".to_string(),
        }
    }
}

/// The store's Meta node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub schema_version: i64,
    pub embedding: EmbeddingContract,
    pub timezone: String,
}

impl Meta {
    /// Fails with [`Error::EmbeddingMismatch`] unless the store was embedded with `expected`.
    pub fn check_embedding(&self, expected: &EmbeddingContract) -> Result<()> {
        if &self.embedding == expected {
            Ok(())
        } else {
            Err(Error::EmbeddingMismatch {
                stored_model: self.embedding.model.clone(),
                stored_dim: self.embedding.dim,
                model: expected.model.clone(),
                dim: expected.dim,
                stored_metric: self.embedding.metric.clone(),
                metric: expected.metric.clone(),
                stored_normalized: self.embedding.normalized,
                normalized: expected.normalized,
            })
        }
    }
}

/// Opens (or creates) the `.rl` store at `path` and applies the schema.
///
/// `config` is recorded only when the store is new; an existing store keeps its own. Fails with
/// [`Error::SchemaVersion`] if the store was written by a different schema version.
pub fn open(path: impl AsRef<Path>, config: &StoreConfig) -> Result<(Database, Meta)> {
    open_with_limit(path, config, None)
}

pub fn open_with_limit(
    path: impl AsRef<Path>,
    config: &StoreConfig,
    limit: Option<u64>,
) -> Result<(Database, Meta)> {
    time::check_timezone(&config.timezone)?;
    let path = path.as_ref().to_string_lossy();
    let db = Database::open_with(
        path.as_ref(),
        relate::OpenOptions {
            logical_graph_size_limit: limit,
            ..Default::default()
        },
    )?;
    let meta = apply(&mut db.connect()?, config)?;
    Ok((db, meta))
}

/// Opens an existing store read-only, without applying anything, and returns its Meta. The
/// concept vector index is checked against the Meta contract ([`Error::VectorIndexMismatch`]).
/// The dashboard does not use this: its reads share the serve process's `StoreManager`
/// (`existing_store`), whose opens are writable schema applies, and its handlers run only read
/// queries on those connections. This open is for callers that need a store without applying
/// anything — Keystone's read paths are written to work on it, and the integration tests open
/// stores this way. Fails with [`Error::SchemaVersion`] on a version mismatch
/// and [`Error::MissingMeta`] if the file was never opened with [`open`].
pub fn open_read_only(path: impl AsRef<Path>) -> Result<(Database, Meta)> {
    let path = path.as_ref().to_string_lossy();
    let db = Database::open_read_only(path.as_ref())?;
    let mut conn = db.connect()?;
    let meta = meta(&mut conn)?;
    crate::embed::check_vector_index(&mut conn, &meta.embedding)?;
    drop(conn);
    Ok((db, meta))
}

/// Applies every schema statement, then creates the Meta and GraphClock nodes if they are missing,
/// then the concept vector index sized from the stored Meta ([`crate::embed::apply_vector_index`],
/// which refuses an existing index of another size with [`Error::VectorIndexMismatch`]).
/// Returns the Meta node as stored (which may hold a different embedding contract).
///
/// A store written by another schema version is refused before anything is changed.
pub fn apply(conn: &mut Connection, config: &StoreConfig) -> Result<Meta> {
    time::check_timezone(&config.timezone)?;
    if let Some(row) = queries::META_READ
        .run(conn, Default::default())?
        .rows
        .first()
    {
        check_version(row)?;
    }
    check_store_timezone(conn, &config.timezone)?;
    for q in queries::SCHEMA {
        conn.query(q.text)?;
    }
    let e = &config.embedding;
    let r = queries::META_INIT.run(
        conn,
        params([
            ("now", s(&time::now_utc())),
            ("schema_version", Value::Int(SCHEMA_VERSION)),
            ("embedding_model", s(&e.model)),
            ("embedding_dim", Value::Int(e.dim)),
            ("embedding_metric", s(&e.metric)),
            ("embedding_normalized", Value::Bool(e.normalized)),
            ("timezone", s(&config.timezone)),
        ]),
    )?;
    let meta = meta_from_row(r.rows.first().ok_or(Error::MissingMeta)?)?;
    // An existing store keeps its own timezone, which an older build may have accepted.
    check_store_timezone(conn, &meta.timezone)?;
    // #59 migration: a pre-subject store's concepts become one subject (named from the
    // first material). Additive only, so the schema version stays; read-only opens skip
    // this and the subject-aware queries treat a missing subject as "none".
    crate::graph::migrate_subjects(conn, &time::now_utc())?;
    queries::GRAPH_CLOCK_INIT.run_applied(conn, Default::default())?;
    crate::embed::apply_vector_index(conn, &meta.embedding)?;
    Ok(meta)
}

/// Fails with [`Error::BadTimezone`] unless a store could be created in the zone `tz`: exactly
/// the check [`open`] makes (jiff knows it, then Relate's `datetime({timezone})` accepts it, so
/// the exact case and Relate's own zone set; `asia/kolkata`, `posixrules` and `Factory` are
/// refused), run on a process-wide `:memory:` Relate database, so nothing touches the disk.
pub fn check_timezone(tz: &str) -> Result<()> {
    static PROBE: std::sync::OnceLock<Database> = std::sync::OnceLock::new();
    time::check_timezone(tz)?;
    let db = match PROBE.get() {
        Some(db) => db,
        None => {
            let db = Database::open(":memory:")?;
            PROBE.get_or_init(|| db)
        }
    };
    check_store_timezone(&mut db.connect()?, tz)
}

/// Fails with [`Error::BadTimezone`] unless both jiff and Relate know the zone `tz`.
fn check_store_timezone(conn: &mut Connection, tz: &str) -> Result<()> {
    match queries::META_CHECK_TIMEZONE.run(conn, params([("timezone", s(tz))])) {
        Ok(_) => Ok(()),
        Err(Error::Relate(_)) => Err(Error::BadTimezone(tz.to_string())),
        Err(e) => Err(e),
    }
}

/// Reads the store's Meta node, refusing a store of another schema version.
pub fn meta(conn: &mut Connection) -> Result<Meta> {
    let r = queries::META_READ.run(conn, Default::default())?;
    let row = r.rows.first().ok_or(Error::MissingMeta)?;
    check_version(row)?;
    meta_from_row(row)
}

/// Reads the store's embedding contract.
pub fn embedding_contract(conn: &mut Connection) -> Result<EmbeddingContract> {
    Ok(meta(conn)?.embedding)
}

/// The store must have been written by exactly this schema version: a newer store may mean
/// things this build does not know, an older one lacks fields the queries use, and there is no
/// migration.
fn check_version(row: &[Value]) -> Result<()> {
    match row.first() {
        Some(Value::Int(v)) if *v == SCHEMA_VERSION => Ok(()),
        Some(Value::Int(v)) => Err(Error::SchemaVersion {
            stored: *v,
            supported: SCHEMA_VERSION,
        }),
        v => Err(Error::BadValue {
            field: "schema_version",
            value: format!("{v:?}"),
        }),
    }
}

fn meta_from_row(row: &[Value]) -> Result<Meta> {
    let bad = |field: &'static str, v: Option<&Value>| Error::BadValue {
        field,
        value: format!("{v:?}"),
    };
    let int = |i: usize, field: &'static str| match row.get(i) {
        Some(Value::Int(n)) => Ok(*n),
        v => Err(bad(field, v)),
    };
    let string = |i: usize, field: &'static str| match row.get(i) {
        Some(Value::String(m)) => Ok(m.to_string()),
        v => Err(bad(field, v)),
    };
    let normalized = match row.get(4) {
        Some(Value::Bool(b)) => *b,
        v => return Err(bad("embedding_normalized", v)),
    };
    Ok(Meta {
        schema_version: int(0, "schema_version")?,
        embedding: EmbeddingContract {
            model: string(1, "embedding_model")?,
            dim: int(2, "embedding_dim")?,
            metric: string(3, "embedding_metric")?,
            normalized,
        },
        timezone: string(5, "timezone")?,
    })
}
