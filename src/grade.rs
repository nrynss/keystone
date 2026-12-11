//! Questions and Keystone grading.
//!
//! A question tests one concept and has an answer key fixed when it is created
//! ([`create_question`]). The key is stored on its own `AnswerKey` node and never returned until
//! the question has been answered: [`submit_answer`] grades and records an answer in one
//! statement and returns the key with the result; [`reveal_key`] shows it again later, and
//! refuses with [`Error::KeyHidden`] while the question has no answer.
//!
//! | Kind | Key | Correct when |
//! |---|---|---|
//! | [`Kind::Mcq`] | one option id | the answer, trimmed and lower-cased, is that id |
//! | [`Kind::Numeric`] | value and tolerance | `|answer - value| <= tolerance` (absolute, inclusive) |
//! | [`Kind::ShortExact`] | accepted answers, case flag | [`normalize_short`] of the answer is one of them |
//! | [`Kind::FreeText`] | a rubric | graded by the model ([`grade_free_text`]) |
//!
//! Keystone grades the first three itself and records the answer with grader `keystone`, always
//! with a result. A free-text answer is recorded ungraded with grader `model`; the model grades it
//! once it has seen the rubric. Model-graded answers are weaker evidence: they are kept in the
//! answer log but never count as mastery evidence (`record_mastery_change` does not link them and
//! `questions_evidence` does not list them), so they never promote a concept.
//!
//! An answer that cannot be graded (empty, not a number, not one of the options) is refused with
//! [`Error::BadAnswer`] and nothing is recorded, so the chat can ask again. Every answer's `day`
//! is computed in the store from its time and `Meta.timezone`; callers never pass it. See
//! `docs/graph-model.md`, "Questions and grading".

use relate::{Connection, QueryResult, Value};
use unicode_normalization::UnicodeNormalization;

use crate::queries::{self, params, s, str_list};
use crate::{Error, Result};

/// The kinds of question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mcq,
    Numeric,
    ShortExact,
    FreeText,
}

impl Kind {
    /// The stored name: `mcq`, `numeric`, `short_exact` or `free_text`.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Mcq => "mcq",
            Kind::Numeric => "numeric",
            Kind::ShortExact => "short_exact",
            Kind::FreeText => "free_text",
        }
    }

    fn parse(v: &str) -> Result<Self> {
        Ok(match v {
            "mcq" => Kind::Mcq,
            "numeric" => Kind::Numeric,
            "short_exact" => Kind::ShortExact,
            "free_text" => Kind::FreeText,
            other => {
                return Err(Error::BadValue {
                    field: "kind",
                    value: other.to_string(),
                });
            }
        })
    }
}

/// Who graded an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grader {
    /// Graded by Keystone against the stored key: mastery evidence.
    Keystone,
    /// Graded by the model (free text): kept, but never mastery evidence.
    Model,
}

/// One option of a multiple-choice question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What the student answers with: 1 to 32 characters of `a-z`, `0-9`, `-`, `_`.
    pub id: String,
    pub text: String,
}

/// An answer key, fixed when the question is created.
#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    /// The id of the one correct option.
    Mcq { choice: String },
    /// Correct when `|answer - value| <= tolerance`. Both finite; tolerance `>= 0`.
    Numeric { value: f64, tolerance: f64 },
    /// The accepted answers as written. Matched after [`normalize_short`]; lower-cased first
    /// unless `case_sensitive`.
    ShortExact {
        accepted: Vec<String>,
        case_sensitive: bool,
    },
    /// What the model grades a free-text answer against.
    FreeText { rubric: String },
}

impl Key {
    pub fn kind(&self) -> Kind {
        match self {
            Key::Mcq { .. } => Kind::Mcq,
            Key::Numeric { .. } => Kind::Numeric,
            Key::ShortExact { .. } => Kind::ShortExact,
            Key::FreeText { .. } => Kind::FreeText,
        }
    }
}

/// A question to create. `choices` is for [`Kind::Mcq`] only and must be empty otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct NewQuestion {
    pub id: String,
    pub concept_id: String,
    pub prompt: String,
    pub choices: Vec<Choice>,
    pub key: Key,
}

/// A question as served: never its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub kind: Kind,
    pub prompt: String,
    /// The options of a multiple-choice question, in order; empty for other kinds.
    pub choices: Vec<Choice>,
    pub concept_id: String,
    /// When the concept this question tests was retired (`None` while it is live). A question on
    /// a retired concept can still be read by id, but it is out of the study flow: new answers
    /// to it are refused with [`Error::ConceptRetired`].
    pub retired_at: Option<String>,
}

/// A recorded answer, with its grade and the question's key (now that it has been answered).
#[derive(Debug, Clone, PartialEq)]
pub struct Submitted {
    pub id: String,
    pub question_id: String,
    pub kind: Kind,
    /// Always `Some` for a Keystone-graded answer; `None` for a free-text answer until the model
    /// grades it.
    pub correct: Option<bool>,
    pub grader: Grader,
    /// The student's local date (`YYYY-MM-DD`), from the answer time and `Meta.timezone`.
    pub day: String,
    pub seq: i64,
    pub key: Key,
}

/// Normalises a short exact answer (and each accepted answer): Unicode NFC (so a precomposed
/// `café` and one written `cafe` + combining acute match), trims, collapses every run of
/// whitespace to one space, and lower-cases unless `case_sensitive`. Nothing else: punctuation,
/// accents and inner spacing differences other than run length are significant.
///
/// Lower-casing is Rust's `to_lowercase`, not full case folding: `ß` stays `ß` (so `STRASSE` does
/// not match `straße`), `ẞ` becomes `ß`, and `İ` (dotted capital I) becomes `i` + combining dot
/// above, so `İstanbul` does not match `istanbul`.
pub fn normalize_short(answer: &str, case_sensitive: bool) -> String {
    let nfc: String = answer.nfc().collect();
    let collapsed = nfc.split_whitespace().collect::<Vec<_>>().join(" ");
    if case_sensitive {
        collapsed
    } else {
        collapsed.to_lowercase().nfc().collect()
    }
}

/// `v` for an error message: whole if it is at most 64 characters, else its first 64 characters
/// and its length.
pub fn shown(v: &str) -> String {
    let n = v.chars().count();
    if n <= 64 {
        v.to_string()
    } else {
        format!(
            "{}... ({n} characters)",
            v.chars().take(64).collect::<String>()
        )
    }
}

/// Checks a question or answer id: 1 to 64 characters of `a-z`, `0-9`, `-`, `_`, starting with
/// a letter or digit (the student-id charset). [`Error::BadId`] otherwise, which echoes at most
/// the first 64 characters of the id (and its length), never a huge input whole.
pub fn check_id(what: &'static str, id: &str) -> Result<()> {
    let bad = |why| Error::BadId {
        what,
        id: shown(id),
        why,
    };
    if id.is_empty() || id.len() > 64 {
        return Err(bad("must be 1 to 64 characters"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(bad("only a-z, 0-9, '-' and '_' are allowed"));
    }
    if !id.as_bytes()[0].is_ascii_alphanumeric() {
        return Err(bad("must start with a letter or digit"));
    }
    Ok(())
}

/// Parses a numeric answer: a plain decimal or scientific number (`42`, `-0.5`, `+3`, `.5`,
/// `6.02e23`), surrounded by whitespace or not. `None` for anything else, and for NaN and
/// infinities (`NaN`, `inf`, `1e999`). No units, thousands separators or fractions.
pub fn parse_numeric(answer: &str) -> Option<f64> {
    let t = answer.trim();
    // Rust also reads "inf", "infinity" and "nan"; only digits, signs, '.' and exponents here.
    if t.is_empty()
        || !t
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E'))
    {
        return None;
    }
    t.parse::<f64>().ok().filter(|x| x.is_finite())
}

/// Whether `id` is a valid option id: 1 to 32 characters of `a-z`, `0-9`, `-`, `_`.
fn valid_choice_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Creates a question with its key. Checks the question first ([`Error::BadQuestion`]); an
/// unknown concept is [`Error::UnknownConcept`] and a repeated question id fails on the
/// uniqueness constraint. `now` is UTC RFC 3339 with a `Z`.
pub fn create_question(conn: &mut Connection, q: &NewQuestion, now: &str) -> Result<()> {
    let bad = |why: &str| Error::BadQuestion {
        id: q.id.clone(),
        why: why.to_string(),
    };
    check_id("question", &q.id)?;
    if q.prompt.trim().is_empty() {
        return Err(bad("empty prompt"));
    }
    if !matches!(q.key, Key::Mcq { .. }) && !q.choices.is_empty() {
        return Err(bad("only a multiple-choice question has choices"));
    }
    let mut p = params([
        ("id", s(&q.id)),
        ("concept_id", s(&q.concept_id)),
        ("prompt", s(&q.prompt)),
        ("now", s(now)),
    ]);
    let query = match &q.key {
        Key::Mcq { choice } => {
            if q.choices.len() < 2 {
                return Err(bad("a multiple-choice question needs at least two choices"));
            }
            for (i, c) in q.choices.iter().enumerate() {
                if !valid_choice_id(&c.id) {
                    return Err(bad(&format!(
                        "option id `{}` is not 1 to 32 characters of a-z, 0-9, '-', '_'",
                        c.id
                    )));
                }
                if q.choices[..i].iter().any(|d| d.id == c.id) {
                    return Err(bad(&format!("option id `{}` is repeated", c.id)));
                }
                if c.text.trim().is_empty() {
                    return Err(bad(&format!("option `{}` has no text", c.id)));
                }
            }
            if !q.choices.iter().any(|c| &c.id == choice) {
                return Err(bad(&format!(
                    "the key `{choice}` is not one of the options"
                )));
            }
            p.insert(
                "choice_ids".into(),
                str_list(q.choices.iter().map(|c| c.id.as_str())),
            );
            p.insert(
                "choices".into(),
                str_list(q.choices.iter().map(|c| c.text.as_str())),
            );
            p.insert("key_choice".into(), s(choice));
            queries::QUESTIONS_CREATE_MCQ
        }
        Key::Numeric { value, tolerance } => {
            if !value.is_finite() {
                return Err(bad("the key value must be a finite number"));
            }
            if !tolerance.is_finite() || *tolerance < 0.0 {
                return Err(bad("the tolerance must be a finite number >= 0"));
            }
            p.insert("key_value".into(), Value::Float(*value));
            p.insert("key_tolerance".into(), Value::Float(*tolerance));
            queries::QUESTIONS_CREATE_NUMERIC
        }
        Key::ShortExact {
            accepted,
            case_sensitive,
        } => {
            let normalized: Vec<String> = accepted
                .iter()
                .map(|a| normalize_short(a, *case_sensitive))
                .collect();
            if normalized.is_empty() || normalized.iter().any(String::is_empty) {
                return Err(bad(
                    "needs at least one accepted answer, none of them empty",
                ));
            }
            p.insert(
                "key_accepted".into(),
                str_list(accepted.iter().map(String::as_str)),
            );
            p.insert(
                "key_normalized".into(),
                str_list(normalized.iter().map(String::as_str)),
            );
            p.insert("key_case_sensitive".into(), Value::Bool(*case_sensitive));
            queries::QUESTIONS_CREATE_SHORT_EXACT
        }
        Key::FreeText { rubric } => {
            if rubric.trim().is_empty() {
                return Err(bad("empty rubric"));
            }
            p.insert("key_rubric".into(), s(rubric));
            queries::QUESTIONS_CREATE_FREE_TEXT
        }
    };
    match query.run(conn, p) {
        Ok(_) => Ok(()),
        Err(Error::NotApplied { .. }) => {
            let found = queries::READ_CONCEPT.run(conn, params([("id", s(&q.concept_id))]))?;
            if found.rows.is_empty() {
                Err(Error::UnknownConcept(q.concept_id.clone()))
            } else if opt_ts(&found, "retired_at")?.is_some() {
                Err(Error::ConceptRetired(q.concept_id.clone()))
            } else {
                Err(bad("refused by the store's guard"))
            }
        }
        Err(e) => Err(e),
    }
}

/// The question `id`, without its key. [`Error::UnknownQuestion`] if there is none.
pub fn get_question(conn: &mut Connection, id: &str) -> Result<Question> {
    let r = queries::GET_QUESTION.run(conn, params([("id", s(id))]))?;
    if r.rows.is_empty() {
        return Err(Error::UnknownQuestion(id.to_string()));
    }
    let ids = opt_strings(&r, "choice_ids")?;
    let texts = opt_strings(&r, "choices")?;
    Ok(Question {
        id: string(&r, "id")?,
        kind: Kind::parse(&string(&r, "kind")?)?,
        prompt: string(&r, "prompt")?,
        choices: ids
            .into_iter()
            .zip(texts)
            .map(|(id, text)| Choice { id, text })
            .collect(),
        concept_id: string(&r, "concept_id")?,
        retired_at: opt_ts(&r, "concept_retired_at")?,
    })
}

/// Records the student's answer `verbatim` (stored exactly as given) to `question_id` at
/// `answered_at` (UTC RFC 3339 with a `Z`) under the new answer id `answer_id`, and returns it
/// with the question's key.
///
/// mcq, numeric and short_exact answers are graded by Keystone against the stored key in the same
/// statement that records them (`submit_answer`). A free-text answer is recorded ungraded with
/// grader `model` (`record_answer`) and returned with its rubric; grade it with
/// [`grade_free_text`]. [`Error::UnknownQuestion`] for an unknown question, and
/// [`Error::BadAnswer`] (nothing recorded) for an answer that cannot be graded, and
/// [`Error::BadId`] for an answer id outside [`check_id`]'s rule.
///
/// This is the only supported way to record an answer: the queries trust that the parsed answer
/// they are given matches `verbatim`. With no transaction open on `conn`, the statement commits
/// on its own before the key is returned. Inside a caller's transaction the key comes back before
/// the caller commits; a caller that then rolls back must not show it (the question would still
/// have no answer). Accepted, and documented in `docs/graph-model.md`.
pub fn submit_answer(
    conn: &mut Connection,
    question_id: &str,
    answer_id: &str,
    verbatim: &str,
    answered_at: &str,
) -> Result<Submitted> {
    ensure_grade_allowed(conn)?;
    check_id("answer", answer_id)?;
    let q = get_question(conn, question_id)?;
    if q.retired_at.is_some() {
        // A retired topic is out of the study flow: refuse rather than record evidence for it
        // (restore the concept first if the answer should count). Nothing is recorded.
        return Err(Error::ConceptRetired(q.concept_id.clone()));
    }
    let bad = |why: String| Error::BadAnswer {
        question: question_id.to_string(),
        why,
    };
    if verbatim.trim().is_empty() {
        return Err(bad("the answer is empty".into()));
    }
    let mut p = params([
        ("id", s(answer_id)),
        ("question_id", s(question_id)),
        ("verbatim", s(verbatim)),
        ("answered_at", s(answered_at)),
        ("choice", Value::Null),
        ("number", Value::Null),
        ("exact", Value::Null),
        ("folded", Value::Null),
    ]);
    let query = match q.kind {
        Kind::Mcq => {
            // Option ids are ASCII: lower-case with ASCII rules only, so that no non-ASCII
            // character (such as the Kelvin sign, which Unicode lower-cases to `k`) can match.
            let choice = verbatim.trim().to_ascii_lowercase();
            if !choice.is_ascii() || !q.choices.iter().any(|c| c.id == choice) {
                let ids: Vec<_> = q.choices.iter().map(|c| c.id.as_str()).collect();
                return Err(bad(format!(
                    "`{}` is not one of the options ({})",
                    shown(verbatim.trim()),
                    ids.join(", ")
                )));
            }
            p.insert("choice".into(), s(&choice));
            queries::SUBMIT_ANSWER
        }
        Kind::Numeric => {
            let n = parse_numeric(verbatim)
                .ok_or_else(|| bad(format!("`{}` is not a number", shown(verbatim.trim()))))?;
            p.insert("number".into(), Value::Float(n));
            queries::SUBMIT_ANSWER
        }
        Kind::ShortExact => {
            p.insert("exact".into(), s(&normalize_short(verbatim, true)));
            p.insert("folded".into(), s(&normalize_short(verbatim, false)));
            queries::SUBMIT_ANSWER
        }
        Kind::FreeText => queries::RECORD_ANSWER,
    };
    let r = query.run(conn, p)?;
    Ok(Submitted {
        id: string(&r, "id")?,
        question_id: string(&r, "question_id")?,
        kind: Kind::parse(&string(&r, "question_kind")?)?,
        correct: match col(&r, "correct")? {
            Value::Bool(b) => Some(*b),
            Value::Null => None,
            v => {
                return Err(Error::BadValue {
                    field: "correct",
                    value: format!("{v:?}"),
                });
            }
        },
        grader: match string(&r, "grader")?.as_str() {
            "keystone" => Grader::Keystone,
            "model" => Grader::Model,
            other => {
                return Err(Error::BadValue {
                    field: "grader",
                    value: other.to_string(),
                });
            }
        },
        day: string(&r, "day")?,
        seq: match col(&r, "seq")? {
            Value::Int(n) => *n,
            v => {
                return Err(Error::BadValue {
                    field: "seq",
                    value: format!("{v:?}"),
                });
            }
        },
        key: key_from_row(&r, q.kind)?,
    })
}

/// The model's grade for a free-text answer recorded by [`submit_answer`]. Set once; the answer
/// stays model-graded and out of mastery evidence. [`Error::NotApplied`] for an unknown answer,
/// an answer that is not free text, or one already graded. `now` is UTC RFC 3339 with a `Z`.
pub fn grade_free_text(
    conn: &mut Connection,
    answer_id: &str,
    correct: bool,
    now: &str,
) -> Result<()> {
    ensure_grade_allowed(conn)?;
    queries::QUESTIONS_GRADE_FREE_TEXT.run(
        conn,
        params([
            ("answer_id", s(answer_id)),
            ("correct", Value::Bool(correct)),
            ("now", s(now)),
        ]),
    )?;
    Ok(())
}

fn ensure_grade_allowed(conn: &mut Connection) -> Result<()> {
    let r = queries::GRADE_ALLOWED.run_applied(conn, Default::default())?;
    if col(&r, "keys_removed")? == &Value::Bool(true) {
        return Err(Error::KeysRemoved);
    }
    Ok(())
}

/// The key of a question that has been answered. [`Error::KeyHidden`] while it has no answer,
/// [`Error::UnknownQuestion`] if there is no such question.
pub fn reveal_key(conn: &mut Connection, question_id: &str) -> Result<Key> {
    let q = get_question(conn, question_id)?;
    let r = queries::READ_QUESTION_KEY.run(conn, params([("id", s(question_id))]))?;
    if r.rows.is_empty() {
        return Err(Error::KeyHidden(question_id.to_string()));
    }
    key_from_row(&r, q.kind)
}

fn key_from_row(r: &QueryResult, kind: Kind) -> Result<Key> {
    Ok(match kind {
        Kind::Mcq => Key::Mcq {
            choice: string(r, "key_choice")?,
        },
        Kind::Numeric => Key::Numeric {
            value: float(r, "key_value")?,
            tolerance: float(r, "key_tolerance")?,
        },
        Kind::ShortExact => Key::ShortExact {
            accepted: opt_strings(r, "key_accepted")?,
            case_sensitive: match col(r, "key_case_sensitive")? {
                Value::Bool(b) => *b,
                v => {
                    return Err(Error::BadValue {
                        field: "key_case_sensitive",
                        value: format!("{v:?}"),
                    });
                }
            },
        },
        Kind::FreeText => Key::FreeText {
            rubric: string(r, "key_rubric")?,
        },
    })
}

/// Column `name` of the first row.
fn col<'a>(r: &'a QueryResult, name: &'static str) -> Result<&'a Value> {
    r.header
        .columns
        .iter()
        .position(|c| c == name)
        .and_then(|i| r.rows.first().map(|row| &row[i]))
        .ok_or(Error::BadValue {
            field: name,
            value: "missing".into(),
        })
}

/// The timestamp column `name` of the first row, as an RFC 3339 string (`None` for null).
fn opt_ts(r: &QueryResult, name: &'static str) -> Result<Option<String>> {
    match col(r, name)? {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.to_string())),
        v => {
            let shown = v.to_display_string();
            shown
                .parse::<jiff::Timestamp>()
                .map(|t| Some(t.to_string()))
                .map_err(|_| Error::BadValue {
                    field: name,
                    value: shown,
                })
        }
    }
}

fn string(r: &QueryResult, name: &'static str) -> Result<String> {
    match col(r, name)? {
        Value::String(v) => Ok(v.to_string()),
        v => Err(Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        }),
    }
}

fn float(r: &QueryResult, name: &'static str) -> Result<f64> {
    match col(r, name)? {
        Value::Float(v) => Ok(*v),
        Value::Int(v) => Ok(*v as f64),
        v => Err(Error::BadValue {
            field: name,
            value: format!("{v:?}"),
        }),
    }
}

/// A list of strings, or empty for null.
fn opt_strings(r: &QueryResult, name: &'static str) -> Result<Vec<String>> {
    let bad = |v: &Value| Error::BadValue {
        field: name,
        value: format!("{v:?}"),
    };
    match col(r, name)? {
        Value::Null => Ok(Vec::new()),
        Value::List(items) => items
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.to_string()),
                v => Err(bad(v)),
            })
            .collect(),
        v => Err(bad(v)),
    }
}
