//! The graph schema: constraints, indexes and the per-store Meta node.
//!
//! [`apply`] is run on every open. Each statement uses `IF NOT EXISTS` and the Meta
//! node is created with `MERGE … ON CREATE`, so applying it again changes nothing.

use std::path::Path;

use relate::{Connection, Database, Value};

use crate::queries::{self, params, s};
use crate::{Error, Result};

/// Version of the graph model in `docs/graph-model.md`, stored on the Meta node.
pub const SCHEMA_VERSION: i64 = 1;

/// The embedding model and dimension a store's vectors are made with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingContract {
    pub model: String,
    pub dim: i64,
}

impl Default for EmbeddingContract {
    /// fastembed's `BAAI/bge-small-en-v1.5`, 384 dimensions (the model the spike used).
    fn default() -> Self {
        Self {
            model: "BAAI/bge-small-en-v1.5".to_string(),
            dim: 384,
        }
    }
}

/// The store's Meta node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub schema_version: i64,
    pub embedding: EmbeddingContract,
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
            })
        }
    }
}

/// Opens (or creates) the `.rl` store at `path` and applies the schema.
///
/// `embedding` is recorded only when the store is new; an existing store keeps its own.
pub fn open(path: impl AsRef<Path>, embedding: &EmbeddingContract) -> Result<(Database, Meta)> {
    let path = path.as_ref().to_string_lossy();
    let db = Database::open(path.as_ref())?;
    let meta = apply(&mut db.connect()?, embedding)?;
    Ok((db, meta))
}

/// Applies every schema statement, then creates the Meta node if it is missing.
/// Returns the Meta node as stored (which may hold a different embedding contract).
pub fn apply(conn: &mut Connection, embedding: &EmbeddingContract) -> Result<Meta> {
    for q in queries::SCHEMA {
        conn.query(q.text)?;
    }
    let r = queries::META_INIT.run(
        conn,
        params([
            ("schema_version", Value::Int(SCHEMA_VERSION)),
            ("embedding_model", s(&embedding.model)),
            ("embedding_dim", Value::Int(embedding.dim)),
        ]),
    )?;
    meta_from_row(r.rows.first().ok_or(Error::MissingMeta)?)
}

/// Reads the store's Meta node.
pub fn meta(conn: &mut Connection) -> Result<Meta> {
    let r = queries::META_READ.run(conn, Default::default())?;
    meta_from_row(r.rows.first().ok_or(Error::MissingMeta)?)
}

/// Reads the store's embedding contract.
pub fn embedding_contract(conn: &mut Connection) -> Result<EmbeddingContract> {
    Ok(meta(conn)?.embedding)
}

fn meta_from_row(row: &[Value]) -> Result<Meta> {
    let int = |i: usize, field: &'static str| match row.get(i) {
        Some(Value::Int(n)) => Ok(*n),
        v => Err(Error::BadValue {
            field,
            value: format!("{v:?}"),
        }),
    };
    let model = match row.get(1) {
        Some(Value::String(m)) => m.to_string(),
        v => {
            return Err(Error::BadValue {
                field: "embedding_model",
                value: format!("{v:?}"),
            });
        }
    };
    Ok(Meta {
        schema_version: int(0, "schema_version")?,
        embedding: EmbeddingContract {
            model,
            dim: int(2, "embedding_dim")?,
        },
    })
}
