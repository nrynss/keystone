//! The study tools, independent of any transport and of which student is asking.
//!
//! Every tool is a method on [`Tools`] that takes the student id first, so the stdio server
//! (one student per process) and a later per-student HTTP router (T3.2) share this layer. Each
//! returns the tool's JSON result or a [`ToolError`] with a stable code.
//!
//! **Connections.** A tool runs its store work on a blocking thread ([`Tools::with_store`]): it
//! asks the [`StoreManager`] for the student's store, opens one `StoreConn` and keeps it until the
//! work returns, so the store cannot be evicted (and its file lock released) mid-request. Nothing
//! here opens a database or a connection any other way.
//!
//! **Writes, then the feed.** A tool that writes publishes to the [`ChangeFeed`] only after its
//! transaction has committed: answers as `Answer` (plus `Mastery` when the rung moved), concepts
//! and materials as `Graph`, review transitions as `Mastery`.
//!
//! **Answer keys.** Answers go through [`mastery::submit_and_evaluate`], which records the answer
//! with [`grade::submit_answer`] and evaluates the ladder in one transaction that it commits
//! itself (the connection never has a transaction open when a tool starts, checked below). The
//! key is put in the result only after that returns `Ok`, so a refused or rolled-back answer
//! never shows it. No other tool returns a key.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::error::ToolError;
use super::guide;
use super::links::Links;
use super::sync::Syncer;
use crate::dashboard::{ChangeFeed, ChangeKind, json as rows};
use crate::grade::{self, Choice, Grader, Key, Kind, NewQuestion};
use crate::graph::{self, NewConcept, NewMaterial};
use crate::mastery::{self, Evaluation, Status, Transition};
use crate::queries;
use crate::recall;
use crate::store::{self, StoreConn, StoreManager};
use crate::study;
use crate::time;

// Limits ------------------------------------------------------------------------------------------

/// Pattern of every id a client passes (concept, material, question, answer): the
/// [`grade::check_id`] rule.
pub const ID_PATTERN: &str = "^[a-z0-9][a-z0-9_-]{0,63}$";
/// Longest concept name or material title, in characters.
pub const MAX_NAME: usize = 200;
/// Longest description, prompt, rubric or answer, in characters.
pub const MAX_TEXT: usize = 4000;
/// Longest material source, in characters.
pub const MAX_SOURCE: usize = 20_000;
/// Most concepts in one `add_concepts` call.
pub const MAX_CONCEPTS: usize = 100;
/// Most prerequisites, or materials, named by one concept.
pub const MAX_LINKS: usize = 32;
/// Most questions in one `add_questions` call.
pub const MAX_QUESTIONS: usize = 50;
/// Most options of a multiple-choice question (at least 2).
pub const MAX_CHOICES: usize = 10;
/// Longest option text, in characters.
pub const MAX_CHOICE_TEXT: usize = 500;
/// Most accepted answers of a short-exact question.
pub const MAX_ACCEPTED: usize = 20;
/// Longest accepted answer, in characters.
pub const MAX_ACCEPTED_LEN: usize = 200;
/// Largest `limit` of `next_to_study`.
pub const MAX_NEXT: u32 = 50;
/// Largest `limit` of `at_risk` and `due_for_review`.
pub const MAX_LIST: u32 = 100;
/// Longest `recall` text, in characters (the search reads no further).
pub const MAX_RECALL_TEXT: usize = crate::embed::MAX_QUERY_CHARS;

// Inputs ------------------------------------------------------------------------------------------

/// `add_material`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddMaterialInput {
    /// The material's id: 1 to 64 of a-z, 0-9, '-', '_', starting with a letter or digit.
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub id: String,
    /// Its title, e.g. "Chapter 3: Fractions".
    #[schemars(length(min = 1, max = 200))]
    pub title: String,
    /// Where it came from: a citation, a URL or an excerpt. Optional.
    #[serde(default)]
    #[schemars(length(max = 20000))]
    pub source: String,
}

/// One concept of `add_concepts`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConceptInput {
    /// The concept's id: 1 to 64 of a-z, 0-9, '-', '_', starting with a letter or digit.
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub id: String,
    /// Its name, e.g. "Equivalent fractions".
    #[schemars(length(min = 1, max = 200))]
    pub name: String,
    /// What it is, in a sentence or two. Optional.
    #[serde(default)]
    #[schemars(length(max = 4000))]
    pub description: String,
    /// Ids of the concepts this one requires (its prerequisites): other entries of this call or
    /// concepts already added. A cycle is refused.
    #[serde(default)]
    #[schemars(
        length(max = 32),
        inner(length(min = 1, max = 64), pattern(ID_PATTERN))
    )]
    pub prerequisites: Vec<String>,
    /// Ids of the materials it comes from (added with add_material first).
    #[serde(default)]
    #[schemars(
        length(max = 32),
        inner(length(min = 1, max = 64), pattern(ID_PATTERN))
    )]
    pub materials: Vec<String>,
}

/// `add_concepts`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddConceptsInput {
    /// The concepts to add, 1 to 100. All or nothing: if one is refused, none is added.
    #[schemars(length(min = 1, max = 100))]
    pub concepts: Vec<ConceptInput>,
    /// The one subject every concept of this call belongs to, by name (found or created).
    /// Optional: with no subjects yet a default is made from the first material; with
    /// exactly one, that one; with several, the call is refused naming them.
    #[serde(default)]
    #[schemars(length(min = 1, max = 200))]
    pub subject: Option<String>,
}

/// `add_subject`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddSubjectInput {
    /// The subject's name, e.g. "Kannada". Found or created by normalised name.
    #[schemars(length(min = 1, max = 200))]
    pub name: String,
}

/// `list_subjects` (no arguments).
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListSubjectsInput {}

/// Two concept IDs for an explicit merge, related link or prerequisite unlink.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConceptPairInput {
    /// Source concept (removed by merge; the dependent concept for unlink_concepts:
    /// unlink_concepts(source, target) removes the edge source REQUIRES target).
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub source: String,
    /// Surviving concept for merge, other endpoint for link, or the prerequisite for unlink.
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub target: String,
}

/// `remove_concept` (retire) and `restore_concept`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveConceptInput {
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub concept_id: String,
    /// Report what retiring would change without changing anything (default false).
    #[serde(default)]
    pub dry_run: bool,
}

/// `restore_concept`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreConceptInput {
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub concept_id: String,
}

/// One option of a multiple-choice question.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChoiceInput {
    /// What the student answers with, e.g. "a": 1 to 32 of a-z, 0-9, '-', '_'.
    #[schemars(length(min = 1, max = 32), pattern("^[a-z0-9_-]{1,32}$"))]
    pub id: String,
    /// The option's text.
    #[schemars(length(min = 1, max = 500))]
    pub text: String,
}

/// One question of `add_questions`, by kind. Keystone grades `mcq`, `numeric` and `short_exact`
/// answers itself, and only those count as mastery evidence. `free_text` answers are graded by
/// you (the model) against the rubric and never count as evidence.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum QuestionInput {
    /// Multiple choice: one correct option.
    Mcq {
        /// The question's id (generated if omitted): 1 to 64 of a-z, 0-9, '-', '_'.
        #[serde(default)]
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        id: Option<String>,
        /// The concept the question tests.
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        concept_id: String,
        /// The question as shown to the student.
        #[schemars(length(min = 1, max = 4000))]
        prompt: String,
        /// The options, 2 to 10, in order.
        #[schemars(length(min = 2, max = 10))]
        choices: Vec<ChoiceInput>,
        /// The id of the correct option. Stored as the key, never shown before an answer.
        #[schemars(length(min = 1, max = 32))]
        correct_choice: String,
    },
    /// A number, correct when |answer - value| <= tolerance.
    Numeric {
        /// The question's id (generated if omitted): 1 to 64 of a-z, 0-9, '-', '_'.
        #[serde(default)]
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        id: Option<String>,
        /// The concept the question tests.
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        concept_id: String,
        /// The question as shown to the student.
        #[schemars(length(min = 1, max = 4000))]
        prompt: String,
        /// The correct value (the key).
        value: f64,
        /// Allowed absolute difference, >= 0 (default 0: exact).
        #[serde(default)]
        #[schemars(range(min = 0.0))]
        tolerance: f64,
    },
    /// A short answer matched exactly after normalising whitespace (and case, unless
    /// case_sensitive).
    ShortExact {
        /// The question's id (generated if omitted): 1 to 64 of a-z, 0-9, '-', '_'.
        #[serde(default)]
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        id: Option<String>,
        /// The concept the question tests.
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        concept_id: String,
        /// The question as shown to the student.
        #[schemars(length(min = 1, max = 4000))]
        prompt: String,
        /// The accepted answers (the key), 1 to 20.
        #[schemars(length(min = 1, max = 20), inner(length(min = 1, max = 200)))]
        accepted: Vec<String>,
        /// Whether case matters (default false).
        #[serde(default)]
        case_sensitive: bool,
    },
    /// An open answer, graded by you against the rubric with grade_free_text. Never evidence.
    FreeText {
        /// The question's id (generated if omitted): 1 to 64 of a-z, 0-9, '-', '_'.
        #[serde(default)]
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        id: Option<String>,
        /// The concept the question tests.
        #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
        concept_id: String,
        /// The question as shown to the student.
        #[schemars(length(min = 1, max = 4000))]
        prompt: String,
        /// What a good answer contains (the key).
        #[schemars(length(min = 1, max = 4000))]
        rubric: String,
    },
}

/// `add_questions`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddQuestionsInput {
    /// The questions, 1 to 50. All or nothing.
    #[schemars(length(min = 1, max = 50))]
    pub questions: Vec<QuestionInput>,
}

/// `get_question`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetQuestionInput {
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub question_id: String,
}

/// `submit_answer`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitAnswerInput {
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub question_id: String,
    /// The student's answer exactly as they gave it (an option id for mcq, a number for
    /// numeric). Do not correct or rephrase it.
    #[schemars(length(min = 1, max = 4000))]
    pub answer: String,
}

/// `grade_free_text`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GradeFreeTextInput {
    /// The answer id submit_answer returned for a free_text question.
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub answer_id: String,
    /// Your grade against the rubric.
    pub correct: bool,
}

/// `next_to_study`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NextToStudyInput {
    /// How many suggestions, 1 to 50 (default 5).
    #[serde(default)]
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
    /// Only this subject's queue, by name or subject id. Optional: every subject.
    #[serde(default)]
    #[schemars(length(min = 1, max = 200))]
    pub subject: Option<String>,
}

/// `why`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhyInput {
    #[schemars(length(min = 1, max = 64), pattern(ID_PATTERN))]
    pub concept_id: String,
}

/// `at_risk` and `due_for_review`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListInput {
    /// Most entries to return, 1 to 100 (default 20); `total` says how many there are.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
    /// Only this subject, by name or subject id. Optional: every subject.
    #[serde(default)]
    #[schemars(length(min = 1, max = 200))]
    pub subject: Option<String>,
}

/// `recall`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecallInput {
    /// What the student is asking about or stuck on, in their words, e.g. "confused about
    /// rates". One line, 1 to 1000 characters.
    #[schemars(length(min = 1, max = 1000))]
    pub text: String,
    /// Most results, 1 to 50 (default 10).
    #[serde(default)]
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
    /// How many prerequisite hops to walk from each direct hit, 0 to 4 (default 2; 0: hits only).
    #[serde(default)]
    #[schemars(range(min = 0, max = 4))]
    pub depth: Option<u32>,
    /// Only search this subject, by name or subject id. Optional: every subject.
    #[serde(default)]
    #[schemars(length(min = 1, max = 200))]
    pub subject: Option<String>,
}

/// `progress`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgressInput {
    /// Only count this subject, by name or subject id. Optional: every subject.
    #[serde(default)]
    #[schemars(length(min = 1, max = 200))]
    pub subject: Option<String>,
}

/// `help`: which part of the student guide to return (`start`, `daily`, `mastery`,
/// `dashboard` or `mistakes`). No topic returns the full guide.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HelpInput {
    /// One of `start`, `daily`, `mastery`, `dashboard`, `mistakes`. Optional: no topic
    /// returns the full guide.
    #[serde(default)]
    #[schemars(length(max = 32))]
    pub topic: Option<String>,
}

// Clock and ids ----------------------------------------------------------------------------------

/// The time a tool uses as "now": UTC RFC 3339 with a `Z`. The server uses [`wall_clock`];
/// tests inject a fixed or stepped one.
pub type Clock = Arc<dyn Fn() -> String + Send + Sync>;

/// [`time::now_utc`].
pub fn wall_clock() -> Clock {
    Arc::new(time::now_utc)
}

/// Ids the server makes for answers, mastery changes and questions without one:
/// `{kind}-{prefix}-{n}`. The prefix differs per process start ([`Ids::from_wall_clock`]), so ids
/// never repeat across restarts; within a process the counter makes them unique.
#[derive(Debug)]
pub struct Ids {
    prefix: String,
    next: AtomicU64,
}

impl Ids {
    /// A fixed prefix (tests). It must be 1 to 20 of a-z, 0-9.
    pub fn new(prefix: &str) -> Self {
        assert!(
            (1..=20).contains(&prefix.len())
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "bad id prefix {prefix:?}"
        );
        Self {
            prefix: prefix.to_string(),
            next: AtomicU64::new(1),
        }
    }

    /// The prefix is the start time in nanoseconds, base 36.
    pub fn from_wall_clock() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut n = nanos;
        let mut digits = Vec::new();
        loop {
            digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
            n /= 36;
            if n == 0 {
                break;
            }
        }
        digits.reverse();
        Self::new(std::str::from_utf8(&digits).unwrap_or("0"))
    }

    /// The next id of `kind` (`ans`, `mc`, `q`).
    pub fn next(&self, kind: &str) -> String {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        format!("{kind}-{}-{n}", self.prefix)
    }
}

// In-flight requests -----------------------------------------------------------------------------

const PERMITS: u32 = 1 << 16;

/// Counts running store work so shutdown can wait for it before checkpointing.
#[derive(Debug)]
struct Gate {
    sem: Arc<Semaphore>,
    closing: AtomicBool,
}

impl Gate {
    fn new() -> Self {
        Self {
            sem: Arc::new(Semaphore::new(PERMITS as usize)),
            closing: AtomicBool::new(false),
        }
    }

    fn enter(&self) -> Result<OwnedSemaphorePermit, ToolError> {
        let closed = || ToolError::new("shutting_down", "the server is shutting down");
        if self.closing.load(Ordering::SeqCst) {
            return Err(closed());
        }
        self.sem.clone().try_acquire_owned().map_err(|_| closed())
    }
}

// The tools ---------------------------------------------------------------------------------------

/// The study tools over one [`StoreManager`]. Cheap to share behind an `Arc`.
pub struct Tools {
    manager: Arc<StoreManager>,
    feed: ChangeFeed,
    clock: Clock,
    ids: Arc<Ids>,
    links: Option<Links>,
    syncer: Syncer,
    gate: Gate,
    writers: WriterLocks,
    duplicate_inference: Arc<Semaphore>,
    quotas: std::sync::OnceLock<(usize, usize, usize)>,
}

/// One writer at a time per student.
///
/// Relate refuses the later of two overlapping transactions that write the same node, and a tool
/// call that writes runs in its own transaction on its own connection, so parallel writes for one
/// student (an MCP client may send many requests at once) would mostly fail with `conflict`. A
/// write takes its student's lock before its blocking store work and holds it until that work
/// returns; reads take no lock. Students never wait on each other. The background embedding sync
/// does not take it (it would hold it while the model runs); the conflicts it can still cause are
/// retried with a jittered backoff (`graph::conflict_backoff`).
///
/// **Bounded.** The map holds one entry per student seen. Once it has more than
/// [`WriterLocks::PRUNE_AT`] entries, every insert first forgets the entries nobody holds or
/// waits for, so it never holds more than `PRUNE_AT` idle entries plus one per writer that is
/// running or queued; and a queued writer holds a tool-call permit, which the in-flight gate
/// caps. Many HTTP students therefore cost at most `PRUNE_AT` idle entries.
#[derive(Debug, Default)]
pub struct WriterLocks {
    map: std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl WriterLocks {
    /// Entries kept before idle ones are pruned.
    pub const PRUNE_AT: usize = 1024;

    /// Waits for `student`'s writer lock. Hold the guard for the length of the write.
    pub async fn lock(&self, student: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut map = self
                .map
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.len() >= Self::PRUNE_AT && !map.contains_key(student) {
                // Forget locks nobody holds or waits for (the map's own reference is the 1).
                map.retain(|_, l| Arc::strong_count(l) > 1);
            }
            map.entry(student.to_string()).or_default().clone()
        };
        lock.lock_owned().await
    }

    /// Entries in the map now (held, queued and idle).
    pub fn len(&self) -> usize {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Whether the map is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Result of a tool: its JSON, or a typed refusal.
pub type ToolResult = Result<Json, ToolError>;

impl Tools {
    /// `links: None` when the dashboard is not running (tools then omit links).
    pub fn new(
        manager: Arc<StoreManager>,
        feed: ChangeFeed,
        clock: Clock,
        ids: Ids,
        links: Option<Links>,
        syncer: Syncer,
    ) -> Self {
        Self {
            manager,
            feed,
            clock,
            ids: Arc::new(ids),
            links,
            syncer,
            gate: Gate::new(),
            writers: WriterLocks::default(),
            duplicate_inference: Arc::new(Semaphore::new(1)),
            quotas: std::sync::OnceLock::new(),
        }
    }

    pub fn set_quotas(
        &self,
        concepts: usize,
        questions: usize,
        answers: usize,
    ) -> Result<(), String> {
        let values = (concepts, questions, answers);
        if let Some(current) = self.quotas.get() {
            return if *current == values {
                Ok(())
            } else {
                Err("tool quotas already configured differently".into())
            };
        }
        match self.quotas.set(values) {
            Ok(()) => Ok(()),
            Err(_) if self.quotas.get() == Some(&values) => Ok(()),
            Err(_) => Err("tool quotas already configured differently".into()),
        }
    }

    pub fn manager(&self) -> &Arc<StoreManager> {
        &self.manager
    }

    pub fn links(&self) -> Option<&Links> {
        self.links.as_ref()
    }

    pub fn syncer(&self) -> &Syncer {
        &self.syncer
    }

    /// Refuses new tool calls (`shutting_down`) and waits up to `timeout` for running ones to
    /// finish their store work. Returns whether they all did.
    pub async fn drain(&self, timeout: Duration) -> bool {
        self.gate.closing.store(true, Ordering::SeqCst);
        tokio::time::timeout(timeout, self.gate.sem.acquire_many(PERMITS))
            .await
            .is_ok_and(|p| p.is_ok())
    }

    fn now(&self) -> Result<String, ToolError> {
        let now = (self.clock)();
        time::check_utc("now", Some(&queries::s(&now)))?;
        Ok(now)
    }

    /// The per-student writer locks (shared by every transport that uses these tools).
    pub fn writers(&self) -> &WriterLocks {
        &self.writers
    }

    /// Opens `student`'s store through the [`StoreManager`], creating it in the IANA zone
    /// `timezone` if it is new (`None`: the manager's zone). An existing store keeps its own
    /// zone. The HTTP transport calls this before a tool call that names a zone, so the first
    /// contact decides a new student's zone. Counted as in-flight work, like a tool call.
    pub async fn open_student(&self, student: &str, timezone: Option<&str>) -> ToolResult {
        store::validate_student_id(student)?;
        let permit = self.gate.enter()?;
        let manager = self.manager.clone();
        let student = student.to_string();
        let timezone = timezone.map(str::to_string);
        let account_admission = super::current_account_admission();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _account_admission = account_admission;
            let store = manager.store_in_zone(&student, timezone.as_deref())?;
            Ok(json!({ "student": student, "timezone": store.meta().timezone }))
        })
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "tool task failed");
            ToolError::internal()
        })?
    }

    /// Runs `f` on a blocking thread with one `StoreConn` to `student`'s store, obtained from the
    /// [`StoreManager`] and held until `f` returns (so the store cannot be evicted under it).
    /// The connection never crosses an `.await` and never has a transaction open when `f` starts.
    /// For reads: any number run at once.
    pub async fn with_store<T: Send + 'static>(
        &self,
        student: &str,
        f: impl FnOnce(&mut StoreConn) -> Result<T, ToolError> + Send + 'static,
    ) -> Result<T, ToolError> {
        self.run(student, false, f).await
    }

    /// [`Tools::with_store`] for work that writes: it first takes `student`'s writer lock
    /// ([`WriterLocks`]) and holds it until `f` returns, so one student's writes never race each
    /// other into Relate's write conflicts.
    pub async fn with_writer<T: Send + 'static>(
        &self,
        student: &str,
        f: impl FnOnce(&mut StoreConn) -> Result<T, ToolError> + Send + 'static,
    ) -> Result<T, ToolError> {
        self.run(student, true, f).await
    }

    async fn run<T: Send + 'static>(
        &self,
        student: &str,
        write: bool,
        f: impl FnOnce(&mut StoreConn) -> Result<T, ToolError> + Send + 'static,
    ) -> Result<T, ToolError> {
        store::validate_student_id(student)?;
        // The in-flight permit first, then the lock: a caller waiting for the lock is already
        // counted, so `drain` waits for it, and the lock holder never waits on `drain`.
        let permit = self.gate.enter()?;
        let guard = if write {
            Some(self.writers.lock(student).await)
        } else {
            None
        };
        let manager = self.manager.clone();
        let student = student.to_string();
        let account_admission = super::current_account_admission();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _account_admission = account_admission;
            let _guard = guard;
            let store = manager.store(&student)?;
            let mut conn = store.connect()?;
            if conn.in_transaction() {
                tracing::error!("a fresh connection had a transaction open");
                return Err(ToolError::internal());
            }
            f(&mut conn)
        })
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "tool task failed");
            ToolError::internal()
        })?
    }

    fn student_links(&self, student: &str) -> Option<Json> {
        self.links.as_ref().map(|l| l.student(student))
    }

    fn concept_links(&self, student: &str, concept: &str) -> Option<Json> {
        self.links.as_ref().map(|l| l.concept(student, concept))
    }

    /// Adds `links` to an object when the dashboard is running.
    fn with_links(&self, mut v: Json, links: Option<Json>) -> Json {
        if let (Some(obj), Some(links)) = (v.as_object_mut(), links) {
            obj.insert("links".into(), links);
        }
        v
    }

    /// The `getting_started` block for a record with no topics yet (the student guide's
    /// opening, from [`guide`]). Its `dashboard_url`, when the dashboard is running, is the
    /// student's page -- the same value the MCP layer puts at the top level of the result;
    /// with no dashboard running the block carries the guidance and no link.
    fn with_getting_started(&self, student: &str, mut v: Json, empty: bool) -> Json {
        if empty && let Some(obj) = v.as_object_mut() {
            let url = self.links.as_ref().map(|l| l.dashboard_url(student));
            obj.insert(
                "getting_started".into(),
                guide::getting_started_json(url.as_deref()),
            );
        }
        v
    }

    // add_material ------------------------------------------------------------------------------

    pub async fn add_material(&self, student: &str, input: AddMaterialInput) -> ToolResult {
        check_id("material", &input.id)?;
        check_text("title", &input.title, 1, MAX_NAME)?;
        check_block("source", &input.source, 0, MAX_SOURCE)?;
        let now = self.now()?;
        let material = NewMaterial {
            id: input.id.clone(),
            title: input.title,
            source: input.source,
        };
        let added = self
            .with_writer(student, move |conn| {
                Ok(graph::add_concepts(conn, &[material], &[], &now)?)
            })
            .await?;
        let Some(stored) = added.materials.into_iter().next() else {
            tracing::error!("add_concepts returned no material");
            return Err(ToolError::internal());
        };
        if stored.created {
            self.feed.publish(student, ChangeKind::Graph);
        }
        Ok(self.with_links(
            json!({
                "material_id": stored.id,
                "title": stored.title,
                "created": stored.created,
                "note": "adding an existing material id again changes nothing: the stored title \
                         and source are kept",
            }),
            self.student_links(student),
        ))
    }

    // add_subject / list_subjects ------------------------------------------------------------

    /// Finds or creates a subject by normalised name (#59). Creating one early is how a
    /// second subject starts; `add_concepts` can also create it by naming it there.
    pub async fn add_subject(&self, student: &str, input: AddSubjectInput) -> ToolResult {
        check_text("name", &input.name, 1, MAX_NAME)?;
        let now = self.now()?;
        let name = graph::normalize_subject_name(&input.name);
        let created_subject = self
            .with_writer(student, move |conn| {
                Ok(graph::add_subject(conn, &name, &now)?)
            })
            .await?;
        if created_subject.created {
            self.feed.publish(student, ChangeKind::Graph);
        }
        Ok(self.with_links(
            json!({
                "id": created_subject.id,
                "name": created_subject.name,
                "created": created_subject.created,
            }),
            self.student_links(student),
        ))
    }

    /// Every subject with its live concept counts (#59). Read-only.
    pub async fn list_subjects(&self, student: &str, _input: ListSubjectsInput) -> ToolResult {
        let subjects = self
            .with_store(student, move |conn| Ok(graph::list_subjects(conn)?))
            .await?;
        let subjects: Vec<Json> = subjects
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "name": s.name,
                    "created_at": s.created_at,
                    "concepts": s.concepts,
                    "mastered": s.mastered,
                })
            })
            .collect();
        Ok(self.with_links(json!({ "subjects": subjects }), self.student_links(student)))
    }

    // add_concepts ------------------------------------------------------------------------------

    pub async fn add_concepts(&self, student: &str, input: AddConceptsInput) -> ToolResult {
        check_count("concepts", input.concepts.len(), 1, MAX_CONCEPTS)?;
        let subject_name = match &input.subject {
            Some(s) => {
                check_text("subject", s, 1, MAX_NAME)?;
                Some(graph::normalize_subject_name(s))
            }
            None => None,
        };
        let mut seen = BTreeSet::new();
        let mut concepts = Vec::with_capacity(input.concepts.len());
        for c in input.concepts {
            check_id("concept", &c.id)?;
            if !seen.insert(c.id.clone()) {
                return Err(ToolError::invalid(format!(
                    "concept `{}` appears twice in this call",
                    c.id
                )));
            }
            check_text("name", &c.name, 1, MAX_NAME)?;
            check_block("description", &c.description, 0, MAX_TEXT)?;
            check_count("prerequisites", c.prerequisites.len(), 0, MAX_LINKS)?;
            check_count("materials", c.materials.len(), 0, MAX_LINKS)?;
            for p in &c.prerequisites {
                check_id("concept", p)?;
            }
            for m in &c.materials {
                check_id("material", m)?;
            }
            concepts.push(NewConcept {
                id: c.id,
                name: c.name,
                description: c.description,
                // A repeated id would be reported both as new and as existing: once is enough.
                prerequisites: dedup(c.prerequisites),
                materials: dedup(c.materials),
            });
        }
        let now = self.now()?;
        let candidate_inputs = concepts.clone();
        let cap = self.quotas.get().map(|q| q.0);
        // The graph change only; vectors are written by the background sync, never here
        // (a sync has no cap and holds the connection while the model runs).
        let added = self
            .with_writer(student, move |conn| {
                if let Some(cap) = cap {
                    let existing = crate::quota::count(conn, "concept")?;
                    let mut new = 0usize;
                    for concept in &concepts {
                        if !crate::quota::concept_exists(conn, &concept.id)? {
                            new += 1;
                        }
                    }
                    if existing.saturating_add(new) > cap && new > 0 {
                        return Err(ToolError::new("quota_exceeded", "concept quota reached"));
                    }
                }
                Ok(graph::add_concepts_in_subject(
                    conn,
                    &[],
                    &concepts,
                    &now,
                    subject_name.as_deref(),
                )?)
            })
            .await?;
        if !added.new_concepts.is_empty()
            || !added.new_edges.is_empty()
            || !added.restored_concepts.is_empty()
        {
            self.feed.publish(student, ChangeKind::Graph);
        }
        // Queue sync immediately; candidate matching is advisory, bounded and does not
        // hold a connection during inference. Timed-out inference retains its single permit.
        self.syncer.request(student);
        let (duplicates, duplicate_search) = self
            .duplicate_candidates(
                student,
                candidate_inputs,
                added.new_concepts.iter().cloned().collect(),
                added.subject.as_ref().map(|s| s.id.clone()),
            )
            .await;
        let concept =
            |id: &String| self.with_links(json!({ "id": id }), self.concept_links(student, id));
        let edge = |(from, to): &(String, String)| json!({ "concept": from, "requires": to });
        Ok(self.with_links(
            json!({
                "new_concepts": added.new_concepts.iter().map(concept).collect::<Vec<_>>(),
                "existing_concepts": added.existing_concepts.iter().map(concept).collect::<Vec<_>>(),
                "restored_concepts": added.restored_concepts.iter().map(concept).collect::<Vec<_>>(),
                "new_requires": added.new_edges.iter().map(edge).collect::<Vec<_>>(),
                "existing_requires": added.existing_edges.iter().map(edge).collect::<Vec<_>>(),
                "dependents_changed": added.dependents_changed,
                "subject": added.subject.as_ref().map(|s| json!({
                    "id": s.id, "name": s.name, "created": s.created,
                })),
                "duplicate_candidates": duplicates,
                "duplicate_search": duplicate_search,
                "embedding": if self.syncer.enabled() { "queued" } else { "off" },
                "note": "existing concepts keep their stored name and description; re-adding a retired concept's id restores it (see restored_concepts)",
            }),
            self.student_links(student),
        ))
    }

    /// Advisory vector matches: one bounded lookup at a time, with no store held during inference.
    /// `subject_id` is the new concepts' subject (#59): candidates outside it are never
    /// proposed, because merging across subjects is refused.
    async fn duplicate_candidates(
        &self,
        student: &str,
        candidate_inputs: Vec<NewConcept>,
        new_ids: BTreeSet<String>,
        subject_id: Option<String>,
    ) -> (Vec<Json>, &'static str) {
        let embedder = self.syncer.embedder();
        if new_ids.is_empty() {
            return (Vec::new(), "available");
        }
        let permit = match self.duplicate_inference.clone().try_acquire_owned() {
            Ok(permit) => Arc::new(permit),
            Err(_) => return (Vec::new(), "unavailable"),
        };
        if let Some(embedder) = embedder {
            let result = tokio::time::timeout(Duration::from_millis(500), async {
                let ids = new_ids.clone();
                let check_embedder = embedder.clone();
                let check_permit = permit.clone();
                let check_subject = subject_id.clone();
                let eligible = self.with_store(student, move |conn| {
                    let _permit = check_permit;
                    crate::embed::check_contract(conn, &*check_embedder)?;
                    // The same filtered snapshot duplicate_matches ranks from, so a guide whose
                    // only embedded concepts are retired is not eligible (and no vector is
                    // wasted embedding the new concepts). Its last column is the embedding
                    // itself (a vector here, null when none), where vector_embedding_state
                    // had a boolean; the subject column (sixth) scopes eligibility too (#59).
                    let state = queries::DUPLICATE_VECTOR_STATE.run(conn, Default::default())?;
                    Ok(state.rows.iter().any(|row| match (&row[0], &row[1], &row[2], &row[3], &row[4], &row[5]) {
                        (relate::Value::String(id), relate::Value::String(name), relate::Value::String(desc), relate::Value::String(text), relate::Value::Vector { .. }, relate::Value::String(subj)) =>
                            !ids.contains(id.as_ref()) && text.as_ref() == crate::embed::concept_text(name, desc)
                                && check_subject.as_deref().is_none_or(|want| want == subj.as_ref()),
                        _ => false,
                    }))
                }).await?;
                if !eligible || new_ids.is_empty() { return Ok::<_, ToolError>(Vec::new()); }
                let selected: Vec<_> = candidate_inputs.into_iter().filter(|c| new_ids.contains(&c.id)).take(20).collect();
                let texts: Vec<_> = selected.iter().map(|c| crate::embed::concept_text(&c.name, &c.description)).collect();
                let model_permit = permit.clone();
                let account_admission = super::current_account_admission();
                let vectors = tokio::task::spawn_blocking(move || {
                    let _permit = model_permit;
                    let _account_admission = account_admission;
                    crate::embed::embed(&*embedder, &texts)
                }).await.map_err(|_| ToolError::internal())??;
                let snapshot_permit = permit.clone();
                self.with_store(student, move |conn| {
                    let _permit = snapshot_permit;
                    Ok(crate::embed::duplicate_matches(conn, &new_ids, &selected, &vectors, subject_id.as_deref())?
                        .into_iter().map(|(concept_id, candidate_id, name, similarity)|
                            json!({"concept_id": concept_id, "candidate_id": candidate_id, "name": name, "similarity": similarity})
                        ).collect())
                }).await
            }).await;
            match result {
                Ok(Ok(candidates)) => (candidates, "available"),
                _ => (Vec::new(), "unavailable"),
            }
        } else {
            (Vec::new(), "unavailable")
        }
    }

    /// Explicitly merge source into target; target retains its identity and mastery fields.
    pub async fn merge_concepts(&self, student: &str, input: ConceptPairInput) -> ToolResult {
        check_id("concept", &input.source)?;
        check_id("concept", &input.target)?;
        let source = input.source.clone();
        let target = input.target.clone();
        let changed = self
            .with_writer(student, move |conn| {
                Ok(graph::merge_concepts(conn, &source, &target)?)
            })
            .await?;
        self.feed.publish(student, ChangeKind::Graph);
        self.syncer.request(student);
        Ok(self.with_links(
            json!({"source": input.source, "target": input.target, "dependents_changed": changed}),
            self.student_links(student),
        ))
    }

    /// Explicitly mark two concepts as related.
    pub async fn link_concepts(&self, student: &str, input: ConceptPairInput) -> ToolResult {
        check_id("concept", &input.source)?;
        check_id("concept", &input.target)?;
        let source = input.source.clone();
        let target = input.target.clone();
        let created = self
            .with_writer(student, move |conn| {
                Ok(graph::link_concepts(conn, &source, &target)?)
            })
            .await?;
        if created {
            self.feed.publish(student, ChangeKind::Graph);
        }
        Ok(self.with_links(
            json!({"source": input.source, "target": input.target, "created": created}),
            self.student_links(student),
        ))
    }

    // remove_concept / restore_concept / unlink_concepts ----------------------------------------

    /// Retires a concept (soft delete): it and its prerequisite edges stop counting everywhere
    /// reads happen, while its questions, answers and history stay in the record. With
    /// `dry_run` it only reports what would change and writes nothing.
    pub async fn remove_concept(&self, student: &str, input: RemoveConceptInput) -> ToolResult {
        check_id("concept", &input.concept_id)?;
        let now = self.now()?;
        let id = input.concept_id.clone();
        let dry_run = input.dry_run;
        let impact = if dry_run {
            self.with_store(student, move |conn| Ok(graph::retire_impact(conn, &id)?))
                .await?
        } else {
            let done = self
                .with_writer(student, move |conn| {
                    Ok(graph::retire_concept(conn, &id, &now)?)
                })
                .await?;
            if !done.already_retired {
                self.feed.publish(student, ChangeKind::Graph);
            }
            done
        };
        Ok(self.with_links(
            json!({
                "concept_id": impact.concept_id,
                // A dry run reports the current state; a real run reports the new one.
                "retired": !dry_run || impact.already_retired,
                "already_retired": impact.already_retired,
                "retired_at": impact.retired_at,
                "dry_run": dry_run,
                "dependents": impact.dependents,
                "dependents_count": impact.dependents.len(),
                "questions_count": impact.questions,
                "answers_count": impact.answers,
                "dependents_changed": impact.dependents_changed,
                "warning": impact.warning,
                "note": if dry_run {
                    "dry run only: nothing was retired or changed"
                } else if impact.already_retired {
                    "already retired: nothing changed"
                } else {
                    "retired: the topic and its prerequisite edges no longer count, but its \
                     questions, answers and history stay in the record; restore_concept brings \
                     it back"
                },
            }),
            self.student_links(student),
        ))
    }

    /// Brings a retired concept back: clears `retired_at` so it and its prerequisite edges count
    /// again. Restoring a concept that is not retired is a harmless no-op.
    pub async fn restore_concept(&self, student: &str, input: RestoreConceptInput) -> ToolResult {
        check_id("concept", &input.concept_id)?;
        let id = input.concept_id.clone();
        let impact = self
            .with_writer(student, move |conn| Ok(graph::restore_concept(conn, &id)?))
            .await?;
        if impact.restored {
            self.feed.publish(student, ChangeKind::Graph);
        }
        Ok(self.with_links(
            json!({
                "concept_id": impact.concept_id,
                "retired": false,
                "restored": impact.restored,
                "dependents": impact.dependents,
                "dependents_count": impact.dependents.len(),
                "dependents_changed": impact.dependents_changed,
                "note": if impact.restored {
                    "restored: the topic and its prerequisite edges count again"
                } else {
                    "not retired: nothing changed"
                },
            }),
            self.student_links(student),
        ))
    }

    /// Removes one prerequisite link: `unlink_concepts(source, target)` removes the edge
    /// `source REQUIRES target` (source is the dependent concept, target its prerequisite).
    /// Related-to links are not touched. A missing edge is a harmless no-op (`removed: false`).
    pub async fn unlink_concepts(&self, student: &str, input: ConceptPairInput) -> ToolResult {
        check_id("concept", &input.source)?;
        check_id("concept", &input.target)?;
        let source = input.source.clone();
        let target = input.target.clone();
        let removed = self
            .with_writer(student, move |conn| {
                Ok(graph::unlink_concepts(conn, &source, &target)?)
            })
            .await?;
        if removed {
            self.feed.publish(student, ChangeKind::Graph);
        }
        Ok(self.with_links(
            json!({
                "source": input.source,
                "target": input.target,
                "removed": removed,
                "note": "only the prerequisite link source-requires-target was removed; related links are untouched",
            }),
            self.student_links(student),
        ))
    }

    // add_questions -----------------------------------------------------------------------------

    pub async fn add_questions(&self, student: &str, input: AddQuestionsInput) -> ToolResult {
        check_count("questions", input.questions.len(), 1, MAX_QUESTIONS)?;
        let mut seen = BTreeSet::new();
        let mut questions = Vec::with_capacity(input.questions.len());
        for q in input.questions {
            let q = self.new_question(q)?;
            if !seen.insert(q.id.clone()) {
                return Err(ToolError::invalid(format!(
                    "question `{}` appears twice in this call",
                    q.id
                )));
            }
            questions.push(q);
        }
        let now = self.now()?;
        let summary: Vec<(String, String, Kind)> = questions
            .iter()
            .map(|q| (q.id.clone(), q.concept_id.clone(), q.key.kind()))
            .collect();
        let cap = self.quotas.get().map(|q| q.1);
        self.with_writer(student, move |conn| {
            if let Some(cap) = cap {
                let count = crate::quota::count(conn, "question")?;
                if count.saturating_add(questions.len()) > cap { return Err(ToolError::new("quota_exceeded", "question quota reached")); }
            }
            // One transaction: all or nothing.
            conn.begin().map_err(crate::Error::from)?;
            let result = (|| -> Result<(), ToolError> {
                for q in &questions {
                    match grade::get_question(conn, &q.id) {
                        Ok(_) => {
                            return Err(ToolError::new(
                                "already_exists",
                                format!("question `{}` already exists; questions are never replaced (their key is fixed)", q.id),
                            ));
                        }
                        Err(crate::Error::UnknownQuestion(_)) => {}
                        Err(e) => return Err(e.into()),
                    }
                    grade::create_question(conn, q, &now)?;
                }
                conn.commit().map_err(crate::Error::from)?;
                Ok(())
            })();
            if result.is_err() && conn.in_transaction() {
                let _ = conn.rollback();
            }
            result
        })
        .await?;
        let list: Vec<Json> = summary
            .iter()
            .map(|(id, concept, kind)| {
                self.with_links(
                    json!({ "id": id, "concept_id": concept, "kind": kind.as_str() }),
                    self.concept_links(student, concept),
                )
            })
            .collect();
        // Top-level student links like every other tool; each question also carries its own
        // concept links.
        Ok(self.with_links(json!({ "questions": list }), self.student_links(student)))
    }

    fn new_question(&self, q: QuestionInput) -> Result<NewQuestion, ToolError> {
        let (id, concept_id, prompt, choices, key) = match q {
            QuestionInput::Mcq {
                id,
                concept_id,
                prompt,
                choices,
                correct_choice,
            } => {
                check_count("choices", choices.len(), 2, MAX_CHOICES)?;
                for c in &choices {
                    check_text("choice text", &c.text, 1, MAX_CHOICE_TEXT)?;
                    check_text("choice id", &c.id, 1, 32)?;
                }
                check_text("correct_choice", &correct_choice, 1, 32)?;
                let choices = choices
                    .into_iter()
                    .map(|c| Choice {
                        id: c.id,
                        text: c.text,
                    })
                    .collect();
                let key = Key::Mcq {
                    choice: correct_choice,
                };
                (id, concept_id, prompt, choices, key)
            }
            QuestionInput::Numeric {
                id,
                concept_id,
                prompt,
                value,
                tolerance,
            } => (
                id,
                concept_id,
                prompt,
                vec![],
                Key::Numeric { value, tolerance },
            ),
            QuestionInput::ShortExact {
                id,
                concept_id,
                prompt,
                accepted,
                case_sensitive,
            } => {
                check_count("accepted", accepted.len(), 1, MAX_ACCEPTED)?;
                for a in &accepted {
                    check_text("accepted answer", a, 1, MAX_ACCEPTED_LEN)?;
                }
                let key = Key::ShortExact {
                    accepted,
                    case_sensitive,
                };
                (id, concept_id, prompt, vec![], key)
            }
            QuestionInput::FreeText {
                id,
                concept_id,
                prompt,
                rubric,
            } => {
                check_block("rubric", &rubric, 1, MAX_TEXT)?;
                (id, concept_id, prompt, vec![], Key::FreeText { rubric })
            }
        };
        let id = id.unwrap_or_else(|| self.ids.next("q"));
        check_id("question", &id)?;
        check_id("concept", &concept_id)?;
        check_block("prompt", &prompt, 1, MAX_TEXT)?;
        Ok(NewQuestion {
            id,
            concept_id,
            prompt,
            choices,
            key,
        })
    }

    // get_question ------------------------------------------------------------------------------

    pub async fn get_question(&self, student: &str, input: GetQuestionInput) -> ToolResult {
        check_id("question", &input.question_id)?;
        let id = input.question_id;
        let q = self
            .with_store(student, move |conn| Ok(grade::get_question(conn, &id)?))
            .await?;
        let answer_with = match q.kind {
            Kind::Mcq => "the id of one option",
            Kind::Numeric => "a plain number (e.g. 0.5, -3, 6.02e23), no units",
            Kind::ShortExact => "a short text; whitespace and (usually) case are ignored",
            Kind::FreeText => {
                "free text; you grade it against the rubric with grade_free_text after \
                 submit_answer, and it never counts as mastery evidence"
            }
        };
        let choices: Vec<Json> = q
            .choices
            .iter()
            .map(|c| json!({ "id": c.id, "text": c.text }))
            .collect();
        Ok(self.with_links(
            json!({
                "question_id": q.id,
                "concept_id": q.concept_id,
                "concept_retired": q.retired_at.is_some(),
                "concept_retired_at": q.retired_at,
                "kind": q.kind.as_str(),
                "prompt": q.prompt,
                "choices": choices,
                "answer_with": answer_with,
            }),
            self.concept_links(student, &q.concept_id),
        ))
    }

    // submit_answer -----------------------------------------------------------------------------

    pub async fn submit_answer(&self, student: &str, input: SubmitAnswerInput) -> ToolResult {
        check_id("question", &input.question_id)?;
        check_block("answer", &input.answer, 0, MAX_TEXT)?; // emptiness: grade::submit_answer (invalid_answer)
        let now = self.now()?;
        let answer_id = self.ids.next("ans");
        let change_id = self.ids.next("mc");
        let qid = input.question_id;
        let verbatim = input.answer;
        let cap = self.quotas.get().map(|q| q.2);
        let (question, done) = self
            .with_writer(student, move |conn| {
                if let Some(cap) = cap {
                    let count = crate::quota::count(conn, "answer")?;
                    if count >= cap {
                        return Err(ToolError::new("quota_exceeded", "answer quota reached"));
                    }
                }
                let question = grade::get_question(conn, &qid)?;
                // Records the answer through grade::submit_answer and evaluates the ladder, in
                // one transaction it commits itself (no transaction is open here).
                let done = mastery::submit_and_evaluate(
                    conn, &qid, &answer_id, &verbatim, &now, &change_id,
                )?;
                if conn.in_transaction() {
                    // Never reached: submit_and_evaluate commits. If it were, the key must not go out.
                    let _ = conn.rollback();
                    tracing::error!("submit_and_evaluate returned with a transaction open");
                    return Err(ToolError::internal());
                }
                Ok((question, done))
            })
            .await?;
        // Committed: only now may the key be shown.
        self.feed.publish(student, ChangeKind::Answer);
        if done
            .evaluation
            .as_ref()
            .is_some_and(|e| e.transition.is_some())
        {
            self.feed.publish(student, ChangeKind::Mastery);
        }
        let s = &done.submitted;
        let model = s.grader == Grader::Model;
        let mut out = json!({
            "answer_id": s.id,
            "question_id": s.question_id,
            "concept_id": question.concept_id,
            "kind": s.kind.as_str(),
            "correct": s.correct,
            "grader": if model { "model" } else { "keystone" },
            "counts_as_evidence": !model,
            "day": s.day,
            "key": key_json(&s.key),
            "mastery": done.evaluation.as_ref().map(evaluation_json),
        });
        if model {
            out["next_step"] = json!(
                "Grade this answer against the rubric in `key` with grade_free_text. The grade is \
                 recorded but never counts toward mastery."
            );
        }
        let links = self.links.as_ref().map(|l| {
            let mut v = l.concept(student, &question.concept_id);
            v["answers"] = json!(l.answers_api(student));
            v
        });
        Ok(self.with_links(out, links))
    }

    // grade_free_text ---------------------------------------------------------------------------

    pub async fn grade_free_text(&self, student: &str, input: GradeFreeTextInput) -> ToolResult {
        check_id("answer", &input.answer_id)?;
        let now = self.now()?;
        let id = input.answer_id.clone();
        let correct = input.correct;
        self.with_writer(student, move |conn| {
            match grade::grade_free_text(conn, &id, correct, &now) {
                Ok(()) => Ok(()),
                Err(crate::Error::NotApplied { .. }) => Err(ToolError::new(
                    "not_applied",
                    format!(
                        "no ungraded free-text answer `{id}`: it is unknown, not a free-text \
                         answer, or already graded"
                    ),
                )),
                Err(e) => Err(e.into()),
            }
        })
        .await?;
        self.feed.publish(student, ChangeKind::Answer);
        Ok(self.with_links(
            json!({
                "answer_id": input.answer_id,
                "correct": correct,
                "grader": "model",
                "counts_as_evidence": false,
            }),
            self.student_links(student),
        ))
    }

    // next_to_study -----------------------------------------------------------------------------

    pub async fn next_to_study(&self, student: &str, input: NextToStudyInput) -> ToolResult {
        let limit = input.limit.unwrap_or(5);
        check_range("limit", limit, 1, MAX_NEXT)?;
        let filter = checked_subject_filter(&input.subject)?;
        let now = self.now()?;
        let ids = self.ids.clone();
        // Read first: only when a review is due does this call need the writer lock. Each
        // path also says whether the record has no topics at all: an empty `items` alone
        // cannot tell that from every topic being mastered, and only the former gets a
        // `getting_started` block.
        let read_now = now.clone();
        let read_filter = filter.clone();
        let read = self
            .with_store(student, move |conn| {
                let subj = resolve_subject_filter(conn, &read_filter)?;
                let sid = subj.as_ref().map(|s| s.id.as_str());
                if !mastery::list_due_for_review_subject(conn, &read_now, sid)?.is_empty() {
                    return Ok(None);
                }
                let items = study::next_to_study_subject(conn, &read_now, limit as usize, sid)?;
                let empty = subject_is_empty(conn, sid)?;
                Ok(Some((empty, items, subj)))
            })
            .await?;
        let (empty, newly_due, items, subj) = match read {
            Some((empty, items, subj)) => (empty, Vec::new(), items, subj),
            // Re-checked under the lock: another writer may have applied them meanwhile.
            // Due reviews are applied store-wide (they are time-based), then filtered.
            None => {
                let write_filter = filter.clone();
                self.with_writer(student, move |conn| {
                    let subj = resolve_subject_filter(conn, &write_filter)?;
                    let sid = subj.as_ref().map(|s| s.id.clone());
                    let mut newly_due = apply_due(conn, &now, &ids)?;
                    if let Some(sid) = &sid {
                        newly_due.retain(|(concept, _)| {
                            graph::concept_subject(conn, concept)
                                .is_ok_and(|s| s.is_some_and(|s| &s.id == sid))
                        });
                    }
                    let items =
                        study::next_to_study_subject(conn, &now, limit as usize, sid.as_deref())?;
                    let empty = subject_is_empty(conn, sid.as_deref())?;
                    Ok((empty, newly_due, items, subj))
                })
                .await?
            }
        };
        if !newly_due.is_empty() {
            self.feed.publish(student, ChangeKind::Mastery);
        }
        let items: Vec<Json> = items
            .iter()
            .map(|i| {
                self.with_links(
                    json!({
                        "concept_id": i.id,
                        "name": i.name,
                        "status": i.status.as_str(),
                        "dependents": i.dependents,
                        "evidence_count": i.evidence_count,
                        "last_practiced_at": i.last_practiced_at,
                        "days_since_last_practice": i.days_since_last_practice,
                        "rests_on_path": i.rests_on_path,
                        "explanation": i.explanation,
                        "subject_id": i.subject_id,
                        "subject_name": i.subject_name,
                    }),
                    self.concept_links(student, &i.id),
                )
            })
            .collect();
        let mut out = json!({
            "items": items,
            "newly_due": self.transitions_json(student, &newly_due),
        });
        if subj.is_some() {
            out["subject"] = subject_echo(&subj);
        }
        if out["items"].as_array().is_some_and(Vec::is_empty) {
            out["note"] = json!(
                "nothing to study: there are no concepts yet, or every concept is mastered and \
                 none is due for review"
            );
        }
        Ok(self.with_links(
            self.with_getting_started(student, out, empty),
            self.student_links(student),
        ))
    }

    // why ---------------------------------------------------------------------------------------

    pub async fn why(&self, student: &str, input: WhyInput) -> ToolResult {
        check_id("concept", &input.concept_id)?;
        let now = self.now()?;
        let id = input.concept_id;
        let r = self
            .with_store(student, move |conn| Ok(study::why(conn, &id, &now)?))
            .await?;
        let g = &r.gates;
        let node = |n: &study::PrerequisiteNode| {
            json!({
                "id": n.id, "name": n.name, "status": n.status.as_str(),
                "depth": n.depth, "via": n.via,
            })
        };
        let out = json!({
            "concept_id": r.id,
            "name": r.name,
            "description": r.description,
            "status": r.status.as_str(),
            "retired": r.retired,
            "retired_at": r.retired_at,
            "subject_id": r.subject_id,
            "subject_name": r.subject_name,
            "dependents": r.dependents,
            "review_interval_days": r.review_interval_days,
            "last_correct_at": r.last_correct_at,
            "mastered_at": r.mastered_at,
            "slipped_at": r.slipped_at,
            "due_at": r.due_at,
            "last_practiced_at": r.last_practiced_at,
            "evidence_count": r.evidence_count,
            "direct_prerequisites": r.direct_prerequisites,
            "required_by": r.required_by,
            "gates": {
                "distinct_days": { "current": g.distinct_days.current, "required": g.distinct_days.required, "met": g.distinct_days.met },
                "distinct_questions": { "current": g.distinct_questions.current, "required": g.distinct_questions.required, "met": g.distinct_questions.met },
                "spread": {
                    "current_secs": g.spread.current_secs, "required_secs": g.spread.required_secs,
                    "subject_secs": g.spread.subject_secs, "cap_days": g.spread.cap_days, "met": g.spread.met,
                },
                "score": {
                    "current": g.score.current, "required_practising": g.score.required_practising,
                    "required_mastered": g.score.required_mastered, "slips": g.score.slips,
                    "practising_met": g.score.practising_met, "mastered_met": g.score.mastered_met,
                },
                "cooldown": {
                    "in_cooldown": g.cooldown.in_cooldown, "cooldown_until": g.cooldown.cooldown_until,
                    "last_slipped_at": g.cooldown.last_slipped_at, "required_hours": g.cooldown.required_hours,
                },
            },
            "prerequisites": r.prerequisites.iter().map(node).collect::<Vec<_>>(),
            "blocking": r.blocking.iter().map(node).collect::<Vec<_>>(),
            "blocking_chains": r.blocking_chains,
        });
        Ok(self.with_links(out, self.concept_links(student, &r.id)))
    }

    // at_risk -----------------------------------------------------------------------------------

    pub async fn at_risk(&self, student: &str, input: ListInput) -> ToolResult {
        let limit = input.limit.unwrap_or(20);
        check_range("limit", limit, 1, MAX_LIST)?;
        let filter = checked_subject_filter(&input.subject)?;
        let (risk, warnings, subj) = self
            .with_store(student, move |conn| {
                let subj = resolve_subject_filter(conn, &filter)?;
                let sid = subj.as_ref().map(|s| s.id.as_str());
                Ok((
                    study::at_risk_subject(conn, sid)?,
                    study::load_bearing_warnings_subject(conn, sid)?,
                    subj,
                ))
            })
            .await?;
        let total = risk.len();
        let total_warnings = warnings.len();
        let risk: Vec<Json> = risk
            .iter()
            .take(limit as usize)
            .map(|c| {
                let causes: Vec<Json> = c
                    .slipped_prerequisites
                    .iter()
                    .map(|s| {
                        json!({
                            "id": s.id, "name": s.name, "slipped_at": s.slipped_at,
                            "depth": s.depth, "path": s.path,
                        })
                    })
                    .collect();
                self.with_links(
                    json!({
                        "concept_id": c.id,
                        "name": c.name,
                        "dependents": c.dependents,
                        "slipped_prerequisites": causes,
                    }),
                    self.concept_links(student, &c.id),
                )
            })
            .collect();
        let warnings: Vec<Json> = warnings
            .iter()
            .take(limit as usize)
            .map(|w| {
                self.with_links(
                    json!({
                        "concept_id": w.id,
                        "name": w.name,
                        "status": w.status.as_str(),
                        "dependents": w.dependents,
                        "message": w.message,
                    }),
                    self.concept_links(student, &w.id),
                )
            })
            .collect();
        let mut out = json!({
            "at_risk": risk,
            "total": total,
            "load_bearing": warnings,
            "total_load_bearing": total_warnings,
        });
        if subj.is_some() {
            out["subject"] = subject_echo(&subj);
        }
        let out = out;
        Ok(self.with_links(out, self.student_links(student)))
    }

    // due_for_review ----------------------------------------------------------------------------

    pub async fn due_for_review(&self, student: &str, input: ListInput) -> ToolResult {
        let limit = input.limit.unwrap_or(20);
        check_range("limit", limit, 1, MAX_LIST)?;
        let filter = checked_subject_filter(&input.subject)?;
        let now = self.now()?;
        let ids = self.ids.clone();
        // Read first: only when a review is due does this call need the writer lock. Each
        // path also says whether the record has no topics at all, for the `getting_started`
        // block (an empty `due` list alone cannot tell that from nothing being due).
        let read_now = now.clone();
        let read_filter = filter.clone();
        let read = self
            .with_store(student, move |conn| {
                let subj = resolve_subject_filter(conn, &read_filter)?;
                let sid = subj.as_ref().map(|s| s.id.as_str());
                if !mastery::list_due_for_review_subject(conn, &read_now, sid)?.is_empty() {
                    return Ok(None);
                }
                let due = list_due(conn, &read_now, sid)?;
                let empty = subject_is_empty(conn, sid)?;
                Ok(Some((empty, due, subj)))
            })
            .await?;
        let (empty, newly_due, due, subj) = match read {
            Some((empty, due, subj)) => (empty, Vec::new(), due, subj),
            None => {
                let write_filter = filter.clone();
                self.with_writer(student, move |conn| {
                    // Re-checked under the lock (another writer may have applied them):
                    // mastered concepts whose interval has elapsed become `due` now (recorded
                    // as MasteryChanges), then every `due` concept is listed. The reviews are
                    // applied store-wide (time-based), then filtered to the subject (#59).
                    let subj = resolve_subject_filter(conn, &write_filter)?;
                    let sid = subj.as_ref().map(|s| s.id.clone());
                    let mut newly_due = apply_due(conn, &now, &ids)?;
                    if let Some(sid) = &sid {
                        newly_due.retain(|(concept, _)| {
                            graph::concept_subject(conn, concept)
                                .is_ok_and(|s| s.is_some_and(|s| &s.id == sid))
                        });
                    }
                    let due = list_due(conn, &now, sid.as_deref())?;
                    let empty = subject_is_empty(conn, sid.as_deref())?;
                    Ok((empty, newly_due, due, subj))
                })
                .await?
            }
        };
        if !newly_due.is_empty() {
            self.feed.publish(student, ChangeKind::Mastery);
        }
        let total = due.len();
        let list: Vec<Json> = due
            .iter()
            .take(limit as usize)
            .map(|(c, r)| {
                let id = c["id"].as_str().unwrap_or_default();
                self.with_links(
                    json!({
                        "concept_id": id,
                        "name": c["name"],
                        "dependents": c["dependents"],
                        "review_interval_days": r.review_interval_days,
                        "due_at": r.due_at,
                        "subject_id": c["subject_id"],
                        "subject_name": c["subject_name"],
                    }),
                    self.concept_links(student, id),
                )
            })
            .collect();
        let mut payload = json!({
            "due": list,
            "total": total,
            "newly_due": self.transitions_json(student, &newly_due),
            "note": "a due concept goes back to mastered after a correct Keystone-graded answer; a wrong one slips it",
        });
        if subj.is_some() {
            payload["subject"] = subject_echo(&subj);
        }
        Ok(self.with_links(
            self.with_getting_started(student, payload, empty),
            self.student_links(student),
        ))
    }

    // recall ------------------------------------------------------------------------------------

    /// Read-only: no writer lock. The search text is embedded here, on the blocking thread, with
    /// the background sync's embedder once it is ready; without one (`--embedder none`, the
    /// model still loading or failing on the text) recall is keyword plus graph, and says so.
    pub async fn recall(&self, student: &str, input: RecallInput) -> ToolResult {
        check_text("text", &input.text, 1, MAX_RECALL_TEXT)?;
        let limit = input.limit.unwrap_or(recall::DEFAULT_LIMIT as u32);
        check_range("limit", limit, 1, recall::MAX_LIMIT as u32)?;
        let depth = input.depth.unwrap_or(recall::DEFAULT_DEPTH);
        check_range("depth", depth, 0, recall::MAX_DEPTH)?;
        let filter = checked_subject_filter(&input.subject)?;
        let now = self.now()?;
        let embedder = self.syncer.embedder();
        let text = input.text.clone();
        let (found, subj) = self
            .with_store(student, move |conn| {
                let subj = resolve_subject_filter(conn, &filter)?;
                let sid = subj.as_ref().map(|s| s.id.as_str());
                let found = recall::recall_subject(
                    conn,
                    embedder.as_deref(),
                    &text,
                    limit as usize,
                    depth,
                    &now,
                    sid,
                )?;
                Ok((found, subj))
            })
            .await?;
        let (search, note) = match &found.vector {
            recall::VectorHalf::Used => ("hybrid", None),
            recall::VectorHalf::NoEmbedder if self.syncer.enabled() => (
                "keyword",
                Some("the embedding model is still loading: keyword and graph only for now"),
            ),
            recall::VectorHalf::NoEmbedder => (
                "keyword",
                Some("no embedder is configured (--embedder none): keyword and graph only"),
            ),
            recall::VectorHalf::Failed(_) => (
                "keyword",
                Some("the embedding model failed on this text: keyword and graph only"),
            ),
            recall::VectorHalf::Mismatch(_) => (
                "keyword",
                Some(
                    "the server's embedder is not the model this guide was embedded with: \
                     keyword and graph only",
                ),
            ),
        };
        let named = |n: &recall::Named| json!({ "id": n.id, "name": n.name });
        let results: Vec<Json> = found
            .results
            .iter()
            .map(|r| {
                let (why, reason, of, via) = match &r.why {
                    recall::Why::Hit => (
                        "direct_hit",
                        "direct hit".to_string(),
                        json!([]),
                        Json::Null,
                    ),
                    recall::Why::Prerequisite { of, via } => {
                        let mut names: Vec<&str> =
                            of.iter().take(3).map(|n| n.name.as_str()).collect();
                        let more = of.len().saturating_sub(3);
                        let last = if more > 0 {
                            format!("{more} more")
                        } else {
                            names.pop().unwrap_or_default().to_string()
                        };
                        let of_names = if names.is_empty() {
                            last
                        } else {
                            format!("{} and {last}", names.join(", "))
                        };
                        (
                            "prerequisite",
                            if r.depth == 1 {
                                format!("prerequisite of {of_names} (depth 1)")
                            } else {
                                format!(
                                    "prerequisite of {of_names} (depth {}, via {})",
                                    r.depth, via.name
                                )
                            },
                            Json::Array(of.iter().map(named).collect()),
                            named(via),
                        )
                    }
                };
                self.with_links(
                    json!({
                        "concept_id": r.id,
                        "name": r.name,
                        "description": r.description,
                        "status": r.status,
                        "dependents": r.dependents,
                        "recent_slips": r.recent_slips,
                        "why": why,
                        "reason": reason,
                        "depth": r.depth,
                        "prerequisite_of": of,
                        "via": via,
                        "score": r.score,
                        "relevance": r.relevance,
                        "structure": r.structure,
                        "anchor": r.anchor,
                        "signals": {
                            "vector": r.vector_signal,
                            "keyword": r.keyword_signal,
                            "cosine": r.cosine,
                            "keyword_score": r.keyword_score,
                            "matched_terms": r.matched_terms,
                            "need": r.need,
                            "slips": r.slip_signal,
                            "load": r.load,
                        },
                    }),
                    self.concept_links(student, &r.id),
                )
            })
            .collect();
        let mut out = json!({
            "search": search,
            "limit": limit,
            "depth": depth,
            "results": results,
            "scoring": "score = 0.5 relevance + 0.5 anchor x structure; relevance = 1 - (1 - \
                        vector)(1 - keyword), vector = calibrated cosine (0 at the model's floor, \
                        1 at its full cosine), keyword = share of the search's words in the \
                        concept, 0 for prerequisites found only by the walk; anchor = the \
                        relevance of the hit a concept belongs to; structure = 0.5 need (status) \
                        + 0.25 slips (last 30 days, 3 or more = 1) + 0.25 load (dependents / most \
                        in the guide)",
        });
        if let Some(note) = note {
            out["note"] = json!(note);
        }
        if subj.is_some() {
            out["subject"] = subject_echo(&subj);
        }
        if out["results"].as_array().is_some_and(Vec::is_empty) {
            out["note"] = json!(match note {
                Some(n) => format!("nothing matched; {n}"),
                None => "nothing matched".to_string(),
            });
        }
        Ok(self.with_links(out, self.student_links(student)))
    }

    // progress ----------------------------------------------------------------------------------

    pub async fn progress(&self, student: &str, input: ProgressInput) -> ToolResult {
        let filter = checked_subject_filter(&input.subject)?;
        let now = self.now()?;
        let (concepts, retired, answers, questions, pending, subj, empty) = self
            .with_store(student, move |conn| {
                let subj = resolve_subject_filter(conn, &filter)?;
                let sid = subj.as_ref().map(|s| s.id.clone());
                let all_concepts =
                    rows::rows(&queries::LIST_CONCEPTS.run(conn, Default::default())?);
                // concept id -> subject id, for filtering the answer log (#59): list_answers
                // only ever names live concepts, which list_concepts carries.
                let mut concept_subjects: BTreeMap<String, String> = BTreeMap::new();
                for c in &all_concepts {
                    if let (Some(id), Some(s)) = (c["id"].as_str(), c["subject_id"].as_str()) {
                        concept_subjects.insert(id.to_string(), s.to_string());
                    }
                }
                let concepts: Vec<Json> = match &sid {
                    None => all_concepts,
                    Some(want) => all_concepts
                        .into_iter()
                        .filter(|c| c["subject_id"] == json!(want))
                        .collect(),
                };
                // Retired concepts are out of every count above; list_dependents still names
                // them (with retired_at and their subject), which is how the retired total
                // is reported.
                let retired = rows::rows(&queries::LIST_DEPENDENTS.run(conn, Default::default())?)
                    .iter()
                    .filter(|c| !c["retired_at"].is_null())
                    .filter(|c| {
                        sid.as_ref()
                            .is_none_or(|want| c["subject_id"] == json!(want))
                    })
                    .count();
                let all_answers = rows::rows(&queries::LIST_ANSWERS.run(conn, Default::default())?);
                let answers: Vec<Json> = match &sid {
                    None => all_answers,
                    Some(want) => all_answers
                        .into_iter()
                        .filter(|a| {
                            a["concept_id"]
                                .as_str()
                                .is_some_and(|id| concept_subjects.get(id) == Some(want))
                        })
                        .collect(),
                };
                let questions = match &sid {
                    None => queries::LIST_QUESTIONS
                        .run(conn, Default::default())?
                        .rows
                        .len(),
                    Some(want) => rows::rows(&queries::COUNT_QUESTIONS_IN_SUBJECT.run(
                        conn,
                        crate::queries::params([("subject_id", queries::s(want))]),
                    )?)
                    .first()
                    .and_then(|r| r["questions"].as_i64())
                    .unwrap_or_default() as usize,
                };
                let pending =
                    mastery::list_due_for_review_subject(conn, &now, sid.as_deref())?.len();
                // The getting_started scope is exactly next_to_study/due_for_review's (#59
                // review): no live concepts in the requested scope (the whole record, or
                // the filtered subject), retired-only scopes included.
                let empty = subject_is_empty(conn, sid.as_deref())?;
                Ok((concepts, retired, answers, questions, pending, subj, empty))
            })
            .await?;
        let mut by_status: BTreeMap<&str, usize> = [
            Status::NotStarted,
            Status::Seen,
            Status::Practising,
            Status::Mastered,
            Status::Due,
            Status::Slipped,
        ]
        .iter()
        .map(|s| (s.as_str(), 0))
        .collect();
        for c in &concepts {
            if let Some(n) = c["status"].as_str().and_then(|s| by_status.get_mut(s)) {
                *n += 1;
            }
        }
        let keystone: Vec<&Json> = answers
            .iter()
            .filter(|a| a["grader"] == json!("keystone"))
            .collect();
        let model: Vec<&Json> = answers
            .iter()
            .filter(|a| a["grader"] == json!("model"))
            .collect();
        let count = |list: &[&Json], v: Json| list.iter().filter(|a| a["correct"] == v).count();
        let mut out = json!({
            "concepts": {
                "total": concepts.len(),
                "retired": retired,
                "by_status": by_status,
            },
            "questions": questions,
            "answers": {
                "total": answers.len(),
                "keystone_graded": {
                    "total": keystone.len(),
                    "correct": count(&keystone, json!(true)),
                    "wrong": count(&keystone, json!(false)),
                },
                "model_graded": {
                    "total": model.len(),
                    "correct": count(&model, json!(true)),
                    "wrong": count(&model, json!(false)),
                    "ungraded": count(&model, Json::Null),
                },
                "first_at": answers.last().map(|a| a["answered_at"].clone()),
                "last_at": answers.first().map(|a| a["answered_at"].clone()),
            },
            "review": {
                "due": by_status.get(Status::Due.as_str()).copied().unwrap_or(0),
                "becoming_due": pending,
            },
            "note": "only Keystone-graded answers (mcq, numeric, short_exact) count toward mastery",
        });
        if subj.is_some() {
            out["subject"] = subject_echo(&subj);
        }
        Ok(self.with_links(
            self.with_getting_started(student, out, empty),
            self.student_links(student),
        ))
    }

    // help ----------------------------------------------------------------------------------------

    /// The student guide ([`guide`]): the full guide, or one topic (`start`, `daily`,
    /// `mastery`, `dashboard`, `mistakes`). Pure: it reads no store, takes no writer lock
    /// and no in-flight permit (there is no store work to drain), so it also answers before
    /// any store exists and creates none. An unknown topic is refused, naming the topics
    /// there are. The student's dashboard page rides along in `links` when the dashboard
    /// is running, like every other tool.
    pub async fn help(&self, student: &str, input: HelpInput) -> ToolResult {
        store::validate_student_id(student)?;
        let text = guide::help_json(input.topic.as_deref())?;
        Ok(self.with_links(text, self.student_links(student)))
    }

    fn transitions_json(&self, student: &str, list: &[(String, Transition)]) -> Vec<Json> {
        list.iter()
            .map(|(concept, t)| {
                self.with_links(
                    json!({
                        "concept_id": concept,
                        "from": t.from.as_str(),
                        "to": t.to.as_str(),
                        "at": t.at,
                        "reason": t.reason,
                    }),
                    self.concept_links(student, concept),
                )
            })
            .collect()
    }
}

// JSON views --------------------------------------------------------------------------------------

/// The key of an answered question (only ever shown by `submit_answer`, after the commit).
fn key_json(key: &Key) -> Json {
    match key {
        Key::Mcq { choice } => json!({ "kind": "mcq", "correct_choice": choice }),
        Key::Numeric { value, tolerance } => {
            json!({ "kind": "numeric", "value": value, "tolerance": tolerance })
        }
        Key::ShortExact {
            accepted,
            case_sensitive,
        } => {
            json!({ "kind": "short_exact", "accepted": accepted, "case_sensitive": case_sensitive })
        }
        Key::FreeText { rubric } => json!({ "kind": "free_text", "rubric": rubric }),
    }
}

fn evaluation_json(e: &Evaluation) -> Json {
    let r = &e.report;
    json!({
        "status": r.status.as_str(),
        "changed": e.transition.is_some(),
        "transition": e.transition.as_ref().map(|t| json!({
            "from": t.from.as_str(),
            "to": t.to.as_str(),
            "at": t.at,
            "reason": t.reason,
            "evidence": t.evidence,
            "cooldown_until": t.cooldown_until,
        })),
        "score": r.score,
        "distinct_questions": r.distinct_questions,
        "distinct_days": r.distinct_days,
        "slips": r.slips,
        "spread_met": r.spread_met,
        "gates_met": r.gates_met,
        "in_cooldown": r.in_cooldown,
        "cooldown_until": r.cooldown_until,
        "review_interval_days": r.review_interval_days,
        "due_at": r.due_at,
    })
}

// Validation --------------------------------------------------------------------------------------

/// Concept and material ids follow the question/answer id rule ([`grade::check_id`]).
fn check_id(what: &'static str, id: &str) -> Result<(), ToolError> {
    Ok(grade::check_id(what, id)?)
}

/// Bidirectional embedding, override and isolate marks: they can make text display in another
/// order than it is stored (a name that reads one way on the dashboard and another in the log).
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// One-line text (names, titles, option texts, accepted answers): no control characters at all
/// and no bidi controls.
fn check_text(field: &str, v: &str, min: usize, max: usize) -> Result<(), ToolError> {
    check_chars(field, v, false)?;
    check_len(field, v, min, max)
}

/// Multi-line text (descriptions, sources, prompts, rubrics, answers): newlines, carriage
/// returns and tabs are allowed; other control characters (NUL included) and bidi controls are
/// not.
fn check_block(field: &str, v: &str, min: usize, max: usize) -> Result<(), ToolError> {
    check_chars(field, v, true)?;
    check_len(field, v, min, max)
}

fn check_chars(field: &str, v: &str, multiline: bool) -> Result<(), ToolError> {
    let bad = v.chars().find(|&c| {
        (c.is_control() && !(multiline && matches!(c, '\n' | '\r' | '\t'))) || is_bidi_control(c)
    });
    match bad {
        Some(c) => Err(ToolError::invalid(format!(
            "`{field}` contains the control character U+{:04X}{}",
            c as u32,
            if multiline {
                " (only newlines and tabs are allowed)"
            } else {
                ""
            }
        ))),
        None => Ok(()),
    }
}

/// `items` without repeats, first occurrence kept, order kept.
fn dedup(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    items
        .into_iter()
        .filter(|i| seen.insert(i.clone()))
        .collect()
}

fn check_len(field: &str, v: &str, min: usize, max: usize) -> Result<(), ToolError> {
    let n = v.chars().count();
    if n > max {
        return Err(ToolError::too_large(format!(
            "`{field}` is {n} characters; at most {max} are allowed"
        )));
    }
    if n < min || (min > 0 && v.trim().is_empty()) {
        return Err(ToolError::invalid(format!("`{field}` must not be empty")));
    }
    Ok(())
}

fn check_count(field: &str, n: usize, min: usize, max: usize) -> Result<(), ToolError> {
    if n > max {
        return Err(ToolError::too_large(format!(
            "`{field}` has {n} entries; at most {max} are allowed"
        )));
    }
    if n < min {
        return Err(ToolError::invalid(format!(
            "`{field}` needs at least {min} entries"
        )));
    }
    Ok(())
}

fn check_range(field: &str, v: u32, min: u32, max: u32) -> Result<(), ToolError> {
    if !(min..=max).contains(&v) {
        return Err(ToolError::invalid(format!(
            "`{field}` must be {min} to {max}, not {v}"
        )));
    }
    Ok(())
}

/// Validates an optional `subject` filter's text (#59) and returns it normalised; the
/// store-side resolution (exact id, else normalised name) is [`graph::resolve_subject`].
fn checked_subject_filter(input: &Option<String>) -> Result<Option<String>, ToolError> {
    match input {
        Some(s) => {
            check_text("subject", s, 1, MAX_NAME)?;
            Ok(Some(s.clone()))
        }
        None => Ok(None),
    }
}

/// Resolves a validated subject filter inside a store closure (#59).
fn resolve_subject_filter(
    conn: &mut relate::Connection,
    filter: &Option<String>,
) -> crate::Result<Option<graph::SubjectInfo>> {
    match filter {
        Some(s) => Ok(Some(graph::resolve_subject(conn, s)?)),
        None => Ok(None),
    }
}

/// The `subject` echo a filtered tool returns (#59), or null unfiltered.
fn subject_echo(subject: &Option<graph::SubjectInfo>) -> Json {
    match subject {
        Some(s) => json!({ "id": s.id, "name": s.name }),
        None => Json::Null,
    }
}

/// Whether a (filtered) record has no live concepts yet (#59's `getting_started` test).
fn subject_is_empty(
    conn: &mut relate::Connection,
    subject_id: Option<&str>,
) -> crate::Result<bool> {
    let rows = rows::rows(&queries::LIST_CONCEPTS.run(conn, Default::default())?);
    Ok(match subject_id {
        None => rows.is_empty(),
        Some(id) => rows.iter().all(|r| r["subject_id"] != json!(id)),
    })
}

/// Every `due` concept with its evaluation, most depended on first (then by id). Read-only.
fn list_due(
    conn: &mut relate::Connection,
    now: &str,
    subject_id: Option<&str>,
) -> crate::Result<Vec<(Json, mastery::LadderReport)>> {
    let all = rows::rows(&queries::LIST_CONCEPTS.run(conn, Default::default())?);
    let mut due = Vec::new();
    for c in all {
        if c["status"] != json!(Status::Due.as_str()) {
            continue;
        }
        if subject_id.is_some_and(|want| c["subject_id"] != json!(want)) {
            continue;
        }
        let id = c["id"].as_str().unwrap_or_default().to_string();
        let report = mastery::evaluate_concept(conn, &id, now)?;
        due.push((c, report));
    }
    due.sort_by(|(a, _), (b, _)| {
        b["dependents"]
            .as_i64()
            .cmp(&a["dependents"].as_i64())
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    Ok(due)
}

/// [`mastery::apply_due_reviews`] with server-made change ids, each paired with its concept id
/// (a `Transition`'s own `id` is the MasteryChange id).
fn apply_due(
    conn: &mut relate::Connection,
    now: &str,
    ids: &Ids,
) -> crate::Result<Vec<(String, Transition)>> {
    let mut concept_of = std::collections::HashMap::new();
    let list = mastery::apply_due_reviews(conn, now, |concept| {
        let id = ids.next("mc");
        concept_of.insert(id.clone(), concept.to_string());
        id
    })?;
    Ok(list
        .into_iter()
        .map(|t| (concept_of.get(&t.id).cloned().unwrap_or_default(), t))
        .collect())
}
