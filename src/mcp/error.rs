//! Typed tool errors: every refusal a tool can give, with a stable `code`.

use serde_json::{Value as Json, json};

use crate::Error;

/// A tool's refusal. Sent to the client as a tool error result (`isError: true`) whose structured
/// content is `{"code": ..., "error": ...}`. `code` is stable; `error` is for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    pub code: &'static str,
    pub message: String,
}

/// Longest error message, in characters.
pub const MAX_MESSAGE: usize = 500;

/// Every code a tool can return (documented in `docs/mcp.md`).
pub const CODES: &[&str] = &[
    "invalid_id",
    "invalid_input",
    "input_too_large",
    "invalid_question",
    "invalid_answer",
    "keys_removed",
    "already_exists",
    "unknown_concept",
    "unknown_subject",
    "cross_subject",
    "concept_retired",
    "unknown_material",
    "unknown_question",
    "not_applied",
    "cycle",
    "self_requires",
    "conflict",
    "embedding_mismatch",
    "shutting_down",
    "store_in_use",
    "quota_exceeded",
    "internal",
];

impl ToolError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        debug_assert!(CODES.contains(&code), "{code}");
        let mut message: String = message.into();
        // A refusal never echoes a huge input back: errors that quote input already shorten it
        // (`grade::shown`); this is the backstop.
        if message.chars().count() > MAX_MESSAGE {
            message = format!(
                "{}... (truncated)",
                message.chars().take(MAX_MESSAGE).collect::<String>()
            );
        }
        Self { code, message }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_input", message)
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new("input_too_large", message)
    }

    pub fn internal() -> Self {
        Self::new(
            "internal",
            "internal error (the cause is in the server log)",
        )
    }

    /// The structured content of the tool error result.
    pub fn to_json(&self) -> Json {
        json!({ "code": self.code, "error": self.message })
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<Error> for ToolError {
    fn from(e: Error) -> Self {
        let msg = e.to_string();
        match e {
            // A failure inside a joined transaction: the cause is what the client needs.
            Error::RolledBack { cause } => Self::from(*cause),
            Error::StoreQuota
            | Error::Relate(relate::Error::Capacity {
                kind: relate::CapacityKind::Graph { .. },
                ..
            }) => Self::new("quota_exceeded", msg),
            Error::BadId { .. } | Error::BadStudentId { .. } => Self::new("invalid_id", msg),
            Error::BadTimestamp { .. } | Error::BadDay { .. } | Error::BadTimezone(_) => {
                Self::new("invalid_input", msg)
            }
            Error::BadQuestion { .. } => Self::new("invalid_question", msg),
            Error::BadAnswer { .. } => Self::new("invalid_answer", msg),
            Error::KeysRemoved => Self::new("keys_removed", msg),
            Error::UnknownConcept(_) => Self::new("unknown_concept", msg),
            Error::UnknownSubject(_) => Self::new("unknown_subject", msg),
            Error::CrossSubject(_) => Self::new("cross_subject", msg),
            Error::SubjectRequired(_) => Self::new("invalid_input", msg),
            Error::ConceptRetired(_) => Self::new("concept_retired", msg),
            Error::UnknownMaterial(_) => Self::new("unknown_material", msg),
            Error::UnknownQuestion(_) => Self::new("unknown_question", msg),
            Error::NotApplied { .. } => Self::new("not_applied", msg),
            Error::Cycle { .. } => Self::new("cycle", msg),
            Error::SelfRequires(_) => Self::new("self_requires", msg),
            Error::GraphConflict { .. } | Error::Relate(relate::Error::Conflict) => Self::new(
                "conflict",
                "the change conflicted with concurrent changes and was not applied; retry",
            ),
            Error::EmbeddingMismatch { .. } | Error::VectorIndexMismatch { .. } => {
                Self::new("embedding_mismatch", msg)
            }
            Error::StoreManagerClosed => Self::new("shutting_down", "the server is shutting down"),
            Error::StoreInUse => Self::new("store_in_use", msg),
            e => {
                tracing::error!(error = %e, "tool failed");
                Self::internal()
            }
        }
    }
}
