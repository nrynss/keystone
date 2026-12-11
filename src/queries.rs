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
    /// uses `CREATE`, `MERGE`, `SET`, `DELETE` or `REMOVE` as a clause (not as a property key,
    /// label, parameter, map key or alias). Schema statements (`CREATE ... INDEX`,
    /// `CREATE CONSTRAINT`, `DROP ...`) are not writes in this sense: they return no rows and
    /// are run by [`crate::schema::apply`]. Every registered write ends in a `RETURN` (a test
    /// enforces it), so that an applied write always returns a row.
    pub fn is_write(&self) -> bool {
        let words = clause_words(&self.bare());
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

    /// Whether the code has a `RETURN` clause.
    pub fn has_return(&self) -> bool {
        clause_words(&self.bare()).iter().any(|w| w == "RETURN")
    }

    /// Every parameter used anywhere inside a call to a temporal function ([`TEMPORAL_FUNCTIONS`],
    /// also in their namespaced forms such as `datetime.fromepoch(...)`), including inside map
    /// arguments and nested expressions. Each is reported once per innermost temporal call, as
    /// [`TemporalParam`]: `direct` when the parameter is that call's whole argument
    /// (`datetime($now)`, `date( $day )`). [`check_time_params`] checks each of them.
    /// A backtick-quoted function name (`` `datetime`($x) ``) is found too.
    ///
    /// Only parameters written inside the call are found: a parameter that reaches a temporal
    /// call through a variable (`WITH $w AS w RETURN datetime(w)`, `UNWIND $rows AS r ...
    /// datetime(r.at)`) is not. For registered queries a test rules that out (every temporal
    /// call's argument is a literal, a parameter, a stored node property, or a map or temporal
    /// call of those: see [`Query::temporal_calls`]).
    pub fn temporal_params(&self) -> Vec<TemporalParam> {
        self.scan_temporal().0
    }

    /// Every call to a temporal function, as `(function, argument text)`, innermost first. The
    /// argument text has comments removed and string literals blanked to `''`.
    pub fn temporal_calls(&self) -> Vec<(&'static str, String)> {
        self.scan_temporal().1
    }

    fn scan_temporal(&self) -> (Vec<TemporalParam>, Vec<(&'static str, String)>) {
        struct Frame {
            func: Option<&'static str>,
            start: usize,
            params: Vec<String>,
        }
        let code = strip(self.text, true, true);
        let mut calls = Vec::new();
        let chars: Vec<(usize, char)> = code.char_indices().collect();
        let mut found: Vec<TemporalParam> = Vec::new();
        let mut stack: Vec<Frame> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let (pos, c) = chars[i];
            if c == '$' {
                let name: String = chars[i + 1..]
                    .iter()
                    .map(|(_, c)| *c)
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                i += 1 + name.chars().count();
                if let Some(f) = stack.iter_mut().rev().find(|f| f.func.is_some()) {
                    f.params.push(name);
                }
                continue;
            }
            if c.is_alphabetic() || c == '_' {
                let start = i;
                while i < chars.len()
                    && (chars[i].1.is_alphanumeric() || matches!(chars[i].1, '_' | '.'))
                {
                    i += 1;
                }
                let word: String = chars[start..i].iter().map(|(_, c)| *c).collect();
                let mut j = i;
                while j < chars.len() && chars[j].1.is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && chars[j].1 == '(' {
                    let base = word.split('.').next().unwrap_or("").to_lowercase();
                    let func = TEMPORAL_FUNCTIONS.iter().copied().find(|f| *f == base);
                    stack.push(Frame {
                        func,
                        start: chars[j].0 + 1,
                        params: Vec::new(),
                    });
                    i = j + 1;
                }
                continue;
            }
            match c {
                '(' => stack.push(Frame {
                    func: None,
                    start: pos + 1,
                    params: Vec::new(),
                }),
                ')' => {
                    if let Some(f) = stack.pop()
                        && let Some(func) = f.func
                    {
                        let arg = code[f.start..pos].trim();
                        calls.push((func, arg.to_string()));
                        for name in f.params {
                            let direct = arg == format!("${name}");
                            let p = TemporalParam { func, name, direct };
                            if !found.contains(&p) {
                                found.push(p);
                            }
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
        (found, calls)
    }

    /// The query text without comments (`// ...` and `/* ... */`); string literals, including a
    /// `//` or `/*` inside them, are kept.
    pub fn code(&self) -> String {
        strip(self.text, false, false)
    }

    /// Like [`Query::code`], and the contents of string literals and backtick-quoted names are
    /// blanked too, so nothing inside a literal counts as code.
    fn bare(&self) -> String {
        strip(self.text, true, false)
    }

    /// Whether the query code (outside comments and string literals) uses the parameter `$name`.
    pub fn uses_param(&self, name: &str) -> bool {
        let code = self.bare();
        let needle = format!("${name}");
        code.match_indices(&needle).any(|(i, _)| {
            !code[i + needle.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    }
}

/// The temporal functions whose parameters [`Query::temporal_params`] finds.
pub const TEMPORAL_FUNCTIONS: &[&str] = &[
    "datetime",
    "localdatetime",
    "date",
    "time",
    "localtime",
    "duration",
];

/// A parameter used inside a temporal function call (see [`Query::temporal_params`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemporalParam {
    /// The innermost temporal function around it, lower-cased (`datetime`, `date`, ...).
    pub func: &'static str,
    pub name: String,
    /// Whether the parameter is the function's whole argument (`datetime($x)`).
    pub direct: bool,
}

/// Parameters that must be UTC RFC 3339 with a `Z` and may not be null.
pub const REQUIRED_TIME_PARAMS: &[&str] = &["now", "at", "answered_at"];
/// Parameters that are UTC RFC 3339 with a `Z` when present, and may be null.
pub const OPTIONAL_TIME_PARAMS: &[&str] = &["cooldown_until"];
/// Parameters that are an ISO date (`YYYY-MM-DD`, the student's local day) and may not be null.
pub const DAY_PARAMS: &[&str] = &["day"];

/// Parameters that are an IANA timezone name; inside a temporal call they are checked with
/// [`crate::time::check_timezone`].
pub const TIMEZONE_PARAMS: &[&str] = &["timezone"];

/// Validates the time parameters `query` uses, before it runs. Every write that takes a
/// timestamp goes through this, so a null or non-UTC time is a typed error, not a stored value.
///
/// Checked: the parameters named in the lists above, and every parameter used inside a temporal
/// function call ([`Query::temporal_params`]), whatever its name:
/// - the whole argument of `datetime(...)`: a UTC timestamp, required unless it is in
///   [`OPTIONAL_TIME_PARAMS`] (then null is allowed);
/// - the whole argument of `date(...)`: an ISO day;
/// - a [`TIMEZONE_PARAMS`] name anywhere in a temporal call: a timezone the store accepts;
/// - anything else (a parameter in a map argument such as `datetime({epochSeconds: $x})`, in a
///   nested expression such as `datetime(coalesce($x, ...))`, or given to `time`,
///   `localdatetime`, `localtime` or `duration`) cannot be checked, so the query is refused with
///   [`Error::UncheckedTimeParam`] before it runs.
pub fn check_time_params(query: &Query, params: &Params) -> Result<()> {
    for p in query.temporal_params() {
        let name = p.name.as_str();
        let value = params.get(name);
        match (p.func, p.direct) {
            _ if TIMEZONE_PARAMS.contains(&name) => match value {
                Some(Value::String(tz)) => crate::time::check_timezone(tz)?,
                v => return Err(Error::BadTimezone(format!("{v:?}"))),
            },
            ("date", true) => crate::time::check_day(name, value)?,
            ("datetime", true)
                if OPTIONAL_TIME_PARAMS.contains(&name) && matches!(value, Some(Value::Null)) => {}
            ("datetime", true) => crate::time::check_utc(name, value)?,
            _ => {
                return Err(Error::UncheckedTimeParam {
                    query: query.name,
                    param: p.name,
                });
            }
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

/// `text` without `//` and `/* */` comments. String literals (`'...'`, `"..."`, with backslash
/// escapes) and backtick-quoted names are kept whole, so a `//` inside one is not a comment; with
/// `blank`, their contents are dropped (the quotes stay). With `names`, a backtick-quoted simple
/// name is written without its backticks (for the temporal scan, so `` `datetime`($x) `` is seen).
fn strip(text: &str, blank: bool, names: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
                out.push(' ');
            }
            '`' if names => {
                // A backtick-quoted name, unquoted: `datetime`(...) is a call to datetime.
                let mut name = String::new();
                for d in chars.by_ref() {
                    if d == '`' {
                        break;
                    }
                    name.push(d);
                }
                if !name.is_empty() && name.chars().all(|d| d.is_alphanumeric() || d == '_') {
                    out.push_str(&name);
                } else {
                    out.push_str("`x`");
                }
            }
            '\'' | '"' | '`' => {
                out.push(c);
                while let Some(d) = chars.next() {
                    if d == '\\' && c != '`' {
                        let e = chars.next();
                        if !blank {
                            out.push(d);
                            out.extend(e);
                        }
                        continue;
                    }
                    if d == c {
                        break;
                    }
                    if !blank {
                        out.push(d);
                    }
                }
                if blank && c == '`' {
                    out.push('x');
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The upper-cased words of `bare` code (comments and literals already removed) that can be
/// clause keywords: words right after `.`, `:` or `$` (property keys, labels, parameters), words
/// followed by `:` (map keys) and the word after `AS` (aliases) are left out. A later use of an
/// alias counts as a keyword only when an identifier follows it (`SET set.x` is a clause and a
/// variable; `RETURN set` is a variable).
fn clause_words(bare: &str) -> Vec<String> {
    let chars: Vec<char> = bare.chars().collect();
    let mut words = Vec::new();
    let mut aliases: Vec<String> = Vec::new();
    let mut prev_sig = ' ';
    let mut after_as = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect::<String>().to_uppercase();
            let next_sig = chars[i..].iter().find(|c| !c.is_whitespace()).copied();
            let alias_use = aliases.contains(&word)
                && !next_sig.is_some_and(|c| c.is_alphabetic() || c == '_' || c == '`');
            let skip = matches!(prev_sig, '.' | ':' | '$')
                || next_sig == Some(':')
                || after_as
                || alias_use;
            if after_as {
                aliases.push(word.clone());
            }
            after_as = word == "AS" && !skip;
            if !skip {
                words.push(word);
            }
            prev_sig = chars[i - 1];
            continue;
        }
        if !c.is_whitespace() {
            prev_sig = c;
            after_as = false;
        }
        i += 1;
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
    SCHEMA_SUBJECT_ID_UNIQUE => "schema_subject_id_unique",
    SCHEMA_CONCEPT_STATUS_INDEX => "schema_concept_status_index",
    SCHEMA_ANSWER_ANSWERED_AT_INDEX => "schema_answer_answered_at_index",
    SCHEMA_CONCEPT_FULLTEXT => "schema_concept_fulltext",
    SCHEMA_GRAPH_CLOCK_KEY_UNIQUE => "schema_graph_clock_key_unique",
    // Meta node (embedding contract).
    META_INIT => "meta_init",
    META_READ => "meta_read",
    META_CHECK_TIMEZONE => "meta_check_timezone",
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
    CREATE_SUBJECT => "create_subject",
    LINK_CONCEPT_SUBJECT => "link_concept_subject",
    LINK_ALL_CONCEPTS_TO_SUBJECT => "link_all_concepts_to_subject",
    DELETE_CONCEPT_SUBJECT => "delete_concept_subject",
    LINK_CONCEPT_MATERIAL => "link_concept_material",
    QUESTIONS_CREATE_MCQ => "questions_create_mcq",
    QUESTIONS_CREATE_NUMERIC => "questions_create_numeric",
    QUESTIONS_CREATE_SHORT_EXACT => "questions_create_short_exact",
    QUESTIONS_CREATE_FREE_TEXT => "questions_create_free_text",
    SUBMIT_ANSWER => "submit_answer",
    RECORD_ANSWER => "record_answer",
    EXPORT_REMOVE_KEYS => "export_remove_keys",
    GRADE_ALLOWED => "grade_allowed",
    QUESTIONS_GRADE_FREE_TEXT => "questions_grade_free_text",
    RECORD_MASTERY_CHANGE => "record_mastery_change",
    MASTERY_TOUCH_TIMESTAMPS => "mastery_touch_timestamps",
    MASTERY_SET_REVIEW_INTERVAL => "mastery_set_review_interval",
    MERGE_QUESTIONS => "merge_questions",
    MERGE_HISTORY => "merge_history",
    MERGE_MATERIALS => "merge_materials",
    MERGE_RELATED_OUT => "merge_related_out",
    MERGE_RELATED_IN => "merge_related_in",
    MERGE_RELATED_BETWEEN => "merge_related_between",
    MERGE_DELETE => "merge_delete",
    LINK_RELATED => "link_related",
    RETIRE_CONCEPT => "retire_concept",
    RESTORE_CONCEPT => "restore_concept",
    // Reads.
    READ_CONCEPT => "read_concept",
    LIST_SUBJECTS => "list_subjects",
    LIST_MATERIALS => "list_materials",
    CONCEPT_SUBJECT => "concept_subject",
    SUBJECT_FIRST_MATERIAL => "subject_first_material",
    COUNT_QUESTIONS_IN_SUBJECT => "count_questions_in_subject",
    LIST_CONCEPTS => "list_concepts",
    LIST_REQUIRES => "list_requires",
    LIST_REQUIRES_ALL => "list_requires_all",
    CONCEPT_RETIRE_IMPACT => "concept_retire_impact",
    PREREQUISITE_LAYER => "prerequisite_layer",
    DEPENDENT_LAYER => "dependent_layer",
    LIST_DEPENDENTS => "list_dependents",
    AUDIT_DEPENDENTS => "audit_dependents",
    GET_QUESTION => "get_question",
    LIST_QUESTIONS => "list_questions",
    READ_QUESTION_KEY => "read_question_key",
    LIST_ANSWERS => "list_answers",
    QUESTIONS_EVIDENCE => "questions_evidence",
    CONCEPT_HISTORY => "concept_history",
    MASTERY_TIMELINE => "mastery_timeline",
    MASTERY_SUBJECT_START => "mastery_subject_start",
    MASTERY_ANSWER_TIMESTAMP => "mastery_answer_timestamp",
    DUE_FOR_REVIEW => "due_for_review",
    NEXT_TO_STUDY => "next_to_study",
    NEXT_TO_STUDY_PROJECTED => "next_to_study_projected",
    WHY => "why",
    AT_RISK => "at_risk",
    LOAD_BEARING => "load_bearing",
    // Embeddings and concept search (src/embed.rs). The vector index is created by
    // `schema::apply` after the Meta node, sized from it, so it is not in `SCHEMA`.
    VECTOR_CONCEPT_INDEX => "vector_concept_index",
    VECTOR_INDEX_CONFIG => "vector_index_config",
    DUPLICATE_VECTOR_STATE => "duplicate_vector_state",
    VECTOR_EMBEDDING_STATE => "vector_embedding_state",
    VECTOR_SET_EMBEDDINGS => "vector_set_embeddings",
    VECTOR_SEARCH_NEAREST => "vector_search_nearest",
    VECTOR_SEARCH_KEYWORD => "vector_search_keyword",
    VECTOR_READ_EMBEDDING => "vector_read_embedding",
    // Hybrid recall (src/recall.rs): both searches, the prerequisite walk and the ranking.
    RECALL => "recall",
}

/// The schema statements, in the order they are applied.
pub const SCHEMA: &[Query] = &[
    SCHEMA_META_KEY_UNIQUE,
    SCHEMA_CONCEPT_ID_UNIQUE,
    SCHEMA_QUESTION_ID_UNIQUE,
    SCHEMA_ANSWER_ID_UNIQUE,
    SCHEMA_MASTERY_CHANGE_ID_UNIQUE,
    SCHEMA_MATERIAL_ID_UNIQUE,
    SCHEMA_SUBJECT_ID_UNIQUE,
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
