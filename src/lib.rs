//! Keystone: a study guide where mastery has to be earned, on a Relate `.rl` store.
//!
//! The graph model is the schema applied to each store ([`schema`]) and the named Cypher queries
//! in `queries/*.cypher` ([`queries`]). On it sit grading ([`grade`]), the mastery ladder
//! ([`mastery`]), study order ([`study`]), embeddings ([`embed`]), hybrid recall ([`recall`]),
//! the dashboard ([`dashboard`]) and the MCP server ([`mcp`]); [`serve`] runs MCP over streamable
//! HTTP with the dashboard.

pub mod backup;
pub mod bench;
pub mod dashboard;
pub mod embed;
pub mod export;
pub mod grade;
pub mod graph;
pub mod graph_walk;
pub mod mastery;
pub mod mcp;
pub mod queries;
mod quota;
pub mod recall;
pub mod schema;
pub mod serve;
pub mod simulate;
pub mod store;
pub mod study;
pub mod time;

pub use relate;

/// Keystone's error type.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Relate(#[from] relate::Error),
    #[error("no named query `{0}`")]
    UnknownQuery(String),
    #[error("invalid student id `{id}`: {why}")]
    BadStudentId { id: String, why: &'static str },
    #[error("the store manager has been shut down")]
    StoreManagerClosed,
    #[error("account deletion is in progress")]
    AccountDeleting,
    #[error("the server has reached its store quota")]
    StoreQuota,
    /// Relate refused to open the student's `.rl` file because another `Database` holds its
    /// lock: in practice another Keystone process (a `serve --stdio` session, say). The message
    /// names no path. See "The one-process rule" in `docs/clients.md`.
    #[error(
        "this student's store is open in another Keystone process; \
         close that session or use its dashboard"
    )]
    StoreInUse,
    #[error("cannot create data directory {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("refusing to overwrite the existing file {0}")]
    OutputExists(String),
    #[error("export source and destination must be .rl bundle paths")]
    InvalidExportPath,
    #[error("export source file does not exist: {0}")]
    ExportSourceMissing(String),
    #[error("the directory {0} does not exist (it is not created)")]
    OutputDirMissing(String),
    #[error("store has no Meta node; apply the schema first")]
    MissingMeta,
    #[error("cannot grade this guide: its answer keys were removed during export")]
    KeysRemoved,
    #[error(
        "`{query}` was not applied: its guard refused it (unknown id, bad value or not allowed)"
    )]
    NotApplied { query: &'static str },
    #[error("`{from}` cannot require `{to}`: `{to}` already requires `{from}`, a cycle")]
    Cycle { from: String, to: String },
    #[error("concept `{0}` cannot require itself")]
    SelfRequires(String),
    #[error("no concept `{0}`")]
    UnknownConcept(String),
    #[error("no subject `{0}`")]
    UnknownSubject(String),
    #[error("cross-subject: {0}")]
    CrossSubject(String),
    #[error(
        "specify a subject: this record has more than one subject ({0}); pass one of them by name"
    )]
    SubjectRequired(String),
    #[error(
        "concept `{0}` is retired; restore it before using it as a prerequisite, merging, linking, adding questions or answering"
    )]
    ConceptRetired(String),
    #[error("no material `{0}`")]
    UnknownMaterial(String),
    #[error("no question `{0}`")]
    UnknownQuestion(String),
    #[error("invalid question `{id}`: {why}")]
    BadQuestion { id: String, why: String },
    #[error("cannot grade this answer to `{question}`: {why}; nothing was recorded")]
    BadAnswer { question: String, why: String },
    #[error("the key of question `{0}` is hidden until the question has been answered")]
    KeyHidden(String),
    #[error("invalid {what} id `{id}`: {why}")]
    BadId {
        what: &'static str,
        id: String,
        why: &'static str,
    },
    #[error(
        "`{query}` uses `${param}` inside a temporal function in a form Keystone cannot check; \
         pass it as the whole argument of datetime(...) or date(...)"
    )]
    UncheckedTimeParam { query: &'static str, param: String },
    #[error(
        "{cause}; the change ran inside the caller's transaction, \
         so that whole transaction was rolled back"
    )]
    RolledBack { cause: Box<Error> },
    #[error(
        "concept-graph change conflicted with concurrent changes {attempts} times; not applied"
    )]
    GraphConflict { attempts: u32 },
    #[error("`${param}` must be a UTC RFC 3339 timestamp ending in Z, not null: got {value}")]
    BadTimestamp { param: String, value: String },
    #[error("`${param}` must be an ISO date (YYYY-MM-DD), not null: got {value}")]
    BadDay { param: String, value: String },
    #[error("unknown IANA timezone `{0}`")]
    BadTimezone(String),
    #[error(
        "store has schema version {stored}, this build supports {supported}; \
         open it with a matching build (there is no migration)"
    )]
    SchemaVersion { stored: i64, supported: i64 },
    #[error("unexpected value in `{field}`: {value}")]
    BadValue { field: &'static str, value: String },
    #[error("embedding model failed: {0}")]
    Embedding(String),
    #[error(
        "vector index `{index}` is {index_dim} dims, {index_metric}, but the store's embedding \
         contract says {dim} dims, {metric}; the store was changed outside Keystone"
    )]
    VectorIndexMismatch {
        index: &'static str,
        index_dim: i64,
        index_metric: String,
        dim: i64,
        metric: String,
    },
    #[error(
        "embedding contract mismatch: store was embedded with {stored_model} ({stored_dim} dims, \
         {stored_metric}, normalized: {stored_normalized}), this build uses {model} ({dim} dims, \
         {metric}, normalized: {normalized})"
    )]
    EmbeddingMismatch {
        stored_model: String,
        stored_dim: i64,
        model: String,
        dim: i64,
        stored_metric: String,
        metric: String,
        stored_normalized: bool,
        normalized: bool,
    },
}

pub type Result<T> = std::result::Result<T, Error>;
