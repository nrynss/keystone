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
    ///
    /// **A write never refuses silently.** Every write ([`Query::is_write`]) returns at least one
    /// row when it is applied and none when its guard refuses it (unknown id, bad value, not
    /// allowed), so zero rows from a write is [`Error::NotApplied`] here, for every caller. A
    /// caller that needs to know why a write was refused matches on that error.
    pub fn run(&self, conn: &mut Connection, params: Params) -> Result<QueryResult> {
        check_time_params(self, &params)?;
        let r = conn.query_with_params(self.text, params)?;
        if r.rows.is_empty() && self.is_write() {
            return Err(Error::NotApplied { query: self.name });
        }
        Ok(r)
    }

    /// Like [`Query::run`], and zero rows is [`Error::NotApplied`] for a read as well (a lookup
    /// that must find something).
    pub fn run_applied(&self, conn: &mut Connection, params: Params) -> Result<QueryResult> {
        let r = self.run(conn, params)?;
        if r.rows.is_empty() {
            Err(Error::NotApplied { query: self.name })
        } else {
            Ok(r)
        }
    }

    /// Whether the query writes to the graph: its code (outside comments and string literals)
    /// uses `CREATE`, `MERGE`, `SET`, `DELETE` or `REMOVE`. Schema statements (`CREATE ... INDEX`,
    /// `CREATE CONSTRAINT`, `DROP ...`) are not writes in this sense: they return no rows and
    /// are run by [`crate::schema::apply`].
    pub fn is_write(&self) -> bool {
        let words = clause_words(&self.code());
        let ddl = match words.as_slice() {
            [first, ..] if first == "DROP" => true,
            [first, second, rest @ ..] if first == "CREATE" => {
                second == "CONSTRAINT"
                    || second == "INDEX"
                    || rest.first().is_some_and(|w| w == "INDEX")
            }
            _ => false,
        };
        !ddl && words
            .iter()
            .any(|w| ["CREATE", "MERGE", "SET", "DELETE", "REMOVE"].contains(&w.as_str()))
    }

    /// The parameters the query passes straight to a temporal constructor, `datetime($name)` or
    /// `date($name)` (whitespace allowed), as `(function, name)`. [`check_time_params`] checks
    /// each of them, whatever its name.
    pub fn temporal_params(&self) -> Vec<(&'static str, String)> {
        let code = self.code();
        let mut found: Vec<(&'static str, String)> = Vec::new();
        for func in ["datetime", "date"] {
            for (i, _) in code.match_indices(func) {
                let before = code[..i].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                    continue;
                }
                let rest = code[i + func.len()..].trim_start();
                let Some(rest) = rest.strip_prefix('(') else {
                    continue;
                };
                let Some(rest) = rest.trim_start().strip_prefix('$') else {
                    continue;
                };
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() && !found.iter().any(|(f, n)| *f == func && *n == name) {
                    found.push((func, name));
                }
            }
        }
        found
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
///
/// Checked: the parameters named in the lists above, and also every parameter the query passes
/// to `datetime(...)` (a required timestamp unless it is in [`OPTIONAL_TIME_PARAMS`]) or to
/// `date(...)` (a day), whatever its name ([`Query::temporal_params`]).
pub fn check_time_params(query: &Query, params: &Params) -> Result<()> {
    for (func, name) in query.temporal_params() {
        let optional = OPTIONAL_TIME_PARAMS.contains(&name.as_str());
        match func {
            "date" => crate::time::check_day(&name, params.get(&name))?,
            _ if optional && matches!(params.get(&name), Some(Value::Null)) => {}
            _ => crate::time::check_utc(&name, params.get(&name))?,
        }
    }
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

/// The upper-cased words of `code` outside string literals, leaving out words right after `.`,
/// `:` or `$` (property keys, labels and parameters), so only clause keywords and variables
/// remain.
fn clause_words(code: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut quote: Option<char> = None;
    let mut word = String::new();
    let mut prev = ' ';
    let mut skip = false;
    for c in code.chars().chain([' ']) {
        if let Some(q) = quote {
            if c == q {
                quote = None;
                prev = c;
            }
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            if word.is_empty() {
                skip = matches!(prev, '.' | ':' | '$');
            }
            word.push(c);
            continue;
        }
        if !word.is_empty() && !skip {
            words.push(word.to_uppercase());
        }
        if !word.is_empty() {
            prev = word.chars().last().unwrap_or(' ');
        }
        word.clear();
        if matches!(c, '\'' | '"' | '`') {
            quote = Some(c);
        }
        if !c.is_whitespace() {
            prev = c;
        }
    }
    words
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
    QUESTIONS_CREATE_MCQ => "questions_create_mcq",
    QUESTIONS_CREATE_NUMERIC => "questions_create_numeric",
    QUESTIONS_CREATE_SHORT_EXACT => "questions_create_short_exact",
    QUESTIONS_CREATE_FREE_TEXT => "questions_create_free_text",
    SUBMIT_ANSWER => "submit_answer",
    RECORD_ANSWER => "record_answer",
    QUESTIONS_GRADE_FREE_TEXT => "questions_grade_free_text",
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
    QUESTIONS_EVIDENCE => "questions_evidence",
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
