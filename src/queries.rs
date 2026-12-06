//! Named Cypher queries, one per file in `queries/`, compiled in with `include_str!`.
//!
//! Each query has a constant (for typo-free use in Rust) and is listed in [`ALL`],
//! so it can also be looked up by its file name with [`get`] or [`run`].

use std::collections::BTreeMap;

use relate::{Connection, QueryResult, Value};

use crate::{Error, Result};

/// Parameters for a query, keyed by name without the `$`.
pub type Params = BTreeMap<String, Value>;

/// One named query: `name` is the file stem in `queries/`, `text` its contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query {
    pub name: &'static str,
    pub text: &'static str,
}

impl Query {
    /// Runs the query on `conn` with `params`.
    ///
    /// Time parameters are checked first (see [`check_time_params`]), so a null, non-UTC or
    /// malformed timestamp never reaches Relate.
    pub fn run(&self, conn: &mut Connection, params: Params) -> Result<QueryResult> {
        check_time_params(self, &params)?;
        Ok(conn.query_with_params(self.text, params)?)
    }

    /// Runs a guarded write: like [`Query::run`], but zero rows back means the guard refused it
    /// (unknown id, bad grader, unknown status, ...) and becomes [`Error::NotApplied`].
    pub fn run_applied(&self, conn: &mut Connection, params: Params) -> Result<QueryResult> {
        let r = self.run(conn, params)?;
        if r.rows.is_empty() {
            Err(Error::NotApplied { query: self.name })
        } else {
            Ok(r)
        }
    }

    /// The query text without `//` comments.
    pub fn code(&self) -> String {
        self.text
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether the query text (outside comments) uses the parameter `$name`.
    pub fn uses_param(&self, name: &str) -> bool {
        let code = self.code();
        let needle = format!("${name}");
        code.match_indices(&needle).any(|(i, _)| {
            !code[i + needle.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    }
}

/// Parameters that must be UTC RFC 3339 with a `Z` and may not be null.
pub const REQUIRED_TIME_PARAMS: &[&str] = &["now", "at", "answered_at"];
/// Parameters that are UTC RFC 3339 with a `Z` when present, and may be null.
pub const OPTIONAL_TIME_PARAMS: &[&str] = &["cooldown_until"];
/// Parameters that are an ISO date (`YYYY-MM-DD`, the student's local day) and may not be null.
pub const DAY_PARAMS: &[&str] = &["day"];

/// Validates the time parameters `query` uses, before it runs. Every write that takes a
/// timestamp goes through this, so a null or non-UTC time is a typed error, not a stored value.
pub fn check_time_params(query: &Query, params: &Params) -> Result<()> {
    for name in REQUIRED_TIME_PARAMS.iter().filter(|n| query.uses_param(n)) {
        crate::time::check_utc(name, params.get(*name))?;
    }
    for name in OPTIONAL_TIME_PARAMS.iter().filter(|n| query.uses_param(n)) {
        if !matches!(params.get(*name), Some(Value::Null)) {
            crate::time::check_utc(name, params.get(*name))?;
        }
    }
    for name in DAY_PARAMS.iter().filter(|n| query.uses_param(n)) {
        crate::time::check_day(name, params.get(*name))?;
    }
    Ok(())
}

macro_rules! queries {
    ($($konst:ident => $name:literal),* $(,)?) => {
        $(
            #[doc = concat!("`queries/", $name, ".cypher`")]
            pub const $konst: Query = Query {
                name: $name,
                text: include_str!(concat!("../queries/", $name, ".cypher")),
            };
        )*
        /// Every named query, in registry order.
        pub const ALL: &[Query] = &[$($konst),*];
    };
}

queries! {
    // Schema (applied in this order by `schema::apply`).
    SCHEMA_META_KEY_UNIQUE => "schema_meta_key_unique",
    SCHEMA_CONCEPT_ID_UNIQUE => "schema_concept_id_unique",
    SCHEMA_QUESTION_ID_UNIQUE => "schema_question_id_unique",
    SCHEMA_ANSWER_ID_UNIQUE => "schema_answer_id_unique",
    SCHEMA_MASTERY_CHANGE_ID_UNIQUE => "schema_mastery_change_id_unique",
    SCHEMA_MATERIAL_ID_UNIQUE => "schema_material_id_unique",
    SCHEMA_CONCEPT_STATUS_INDEX => "schema_concept_status_index",
    SCHEMA_ANSWER_ANSWERED_AT_INDEX => "schema_answer_answered_at_index",
    SCHEMA_CONCEPT_FULLTEXT => "schema_concept_fulltext",
    SCHEMA_GRAPH_CLOCK_KEY_UNIQUE => "schema_graph_clock_key_unique",
    // Meta node (embedding contract).
    META_INIT => "meta_init",
    META_READ => "meta_read",
    // GraphClock node (serialises concept-graph changes).
    GRAPH_CLOCK_INIT => "graph_clock_init",
    BUMP_GRAPH_CLOCK => "bump_graph_clock",
    // Writes.
    CREATE_CONCEPT => "create_concept",
    UPDATE_CONCEPT => "update_concept",
    CREATE_REQUIRES => "create_requires",
    DELETE_REQUIRES => "delete_requires",
    SET_DEPENDENTS => "set_dependents",
    CREATE_MATERIAL => "create_material",
    LINK_CONCEPT_MATERIAL => "link_concept_material",
    CREATE_QUESTION => "create_question",
    RECORD_ANSWER => "record_answer",
    RECORD_MASTERY_CHANGE => "record_mastery_change",
    // Reads.
    READ_CONCEPT => "read_concept",
    LIST_CONCEPTS => "list_concepts",
    LIST_REQUIRES => "list_requires",
    PREREQUISITE_LAYER => "prerequisite_layer",
    DEPENDENT_LAYER => "dependent_layer",
    LIST_DEPENDENTS => "list_dependents",
    AUDIT_DEPENDENTS => "audit_dependents",
    GET_QUESTION => "get_question",
    READ_QUESTION_KEY => "read_question_key",
    LIST_ANSWERS => "list_answers",
    CONCEPT_HISTORY => "concept_history",
    // Embeddings and concept search (src/embed.rs). The vector index is created by
    // `schema::apply` after the Meta node, sized from it, so it is not in `SCHEMA`.
    VECTOR_CONCEPT_INDEX => "vector_concept_index",
    VECTOR_INDEX_CONFIG => "vector_index_config",
    VECTOR_EMBEDDING_STATE => "vector_embedding_state",
    VECTOR_SET_EMBEDDINGS => "vector_set_embeddings",
    VECTOR_SEARCH_NEAREST => "vector_search_nearest",
    VECTOR_SEARCH_KEYWORD => "vector_search_keyword",
    VECTOR_READ_EMBEDDING => "vector_read_embedding",
}

/// The schema statements, in the order they are applied.
pub const SCHEMA: &[Query] = &[
    SCHEMA_META_KEY_UNIQUE,
    SCHEMA_CONCEPT_ID_UNIQUE,
    SCHEMA_QUESTION_ID_UNIQUE,
    SCHEMA_ANSWER_ID_UNIQUE,
    SCHEMA_MASTERY_CHANGE_ID_UNIQUE,
    SCHEMA_MATERIAL_ID_UNIQUE,
    SCHEMA_CONCEPT_STATUS_INDEX,
    SCHEMA_ANSWER_ANSWERED_AT_INDEX,
    SCHEMA_CONCEPT_FULLTEXT,
    SCHEMA_GRAPH_CLOCK_KEY_UNIQUE,
];

/// Looks a query up by name (its file stem in `queries/`).
pub fn get(name: &str) -> Result<&'static Query> {
    ALL.iter()
        .find(|q| q.name == name)
        .ok_or_else(|| Error::UnknownQuery(name.to_string()))
}

/// Runs the query called `name` on `conn`.
pub fn run(conn: &mut Connection, name: &str, params: Params) -> Result<QueryResult> {
    get(name)?.run(conn, params)
}

/// Builds [`Params`] from `(name, value)` pairs.
pub fn params<const N: usize>(pairs: [(&str, Value); N]) -> Params {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// A string [`Value`].
pub fn s(v: &str) -> Value {
    Value::String(v.into())
}

/// A list [`Value`] of strings.
pub fn str_list<'a>(items: impl IntoIterator<Item = &'a str>) -> Value {
    Value::List(std::sync::Arc::new(items.into_iter().map(s).collect()))
}
