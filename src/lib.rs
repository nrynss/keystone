//! Keystone: a study guide where mastery has to be earned, on a Relate `.rl` store.
//!
//! This crate currently holds the graph model: the schema applied to each store
//! ([`schema`]) and the named Cypher queries in `queries/*.cypher` ([`queries`]).

pub mod queries;
pub mod schema;

pub use relate;

/// Keystone's error type.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Relate(#[from] relate::Error),
    #[error("no named query `{0}`")]
    UnknownQuery(String),
    #[error("store has no Meta node; apply the schema first")]
    MissingMeta,
    #[error("unexpected value in `{field}`: {value}")]
    BadValue { field: &'static str, value: String },
    #[error(
        "embedding contract mismatch: store was embedded with {stored_model} ({stored_dim} dims), \
         this build uses {model} ({dim} dims)"
    )]
    EmbeddingMismatch {
        stored_model: String,
        stored_dim: i64,
        model: String,
        dim: i64,
    },
}

pub type Result<T> = std::result::Result<T, Error>;
