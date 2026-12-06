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
    pub fn run(&self, conn: &mut Connection, params: Params) -> Result<QueryResult> {
        Ok(conn.query_with_params(self.text, params)?)
    }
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
    // Meta node (embedding contract).
    META_INIT => "meta_init",
    META_READ => "meta_read",
    // Writes.
    CREATE_CONCEPT => "create_concept",
    CREATE_REQUIRES => "create_requires",
    CREATE_MATERIAL => "create_material",
    LINK_CONCEPT_MATERIAL => "link_concept_material",
    CREATE_QUESTION => "create_question",
    RECORD_ANSWER => "record_answer",
    RECORD_MASTERY_CHANGE => "record_mastery_change",
    // Reads.
    READ_CONCEPT => "read_concept",
    LIST_CONCEPTS => "list_concepts",
    LIST_REQUIRES => "list_requires",
    CONCEPT_PREREQUISITES => "concept_prerequisites",
    GET_QUESTION => "get_question",
    READ_QUESTION_KEY => "read_question_key",
    LIST_ANSWERS => "list_answers",
    CONCEPT_HISTORY => "concept_history",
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
