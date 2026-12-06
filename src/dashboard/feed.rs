//! The in-process change feed: writers publish, the dashboard's SSE streams subscribe.
//!
//! The dashboard lives in the `serve` process (the writer holds the `.rl` lock), so a plain
//! `tokio::sync::broadcast` channel is enough. Any writer (`submit_answer` in T2.1, the MCP tools
//! in T3.1) makes **one call after its transaction commits**:
//!
//! ```ignore
//! feed.publish(student_id, ChangeKind::Answer);
//! ```
//!
//! Publishing never blocks and never fails: with no dashboard open there are no receivers and the
//! event is dropped. An event carries no data, only "something of this kind changed for this
//! student"; the page refetches the read-only JSON, so a missed or coalesced event costs nothing.

use tokio::sync::broadcast;

/// What changed. The SSE `kind` field is [`ChangeKind::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// An answer was recorded.
    Answer,
    /// A concept's mastery status changed.
    Mastery,
    /// The concept graph changed (concepts or prerequisites added, edited or removed).
    Graph,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Mastery => "mastery",
            Self::Graph => "graph",
        }
    }
}

/// One committed change to one student's store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub student_id: String,
    pub kind: ChangeKind,
}

/// Events a slow subscriber may fall behind by before it is told to resync.
const CAPACITY: usize = 256;

/// A cloneable handle on the feed. Clones share one channel.
#[derive(Debug, Clone)]
pub struct ChangeFeed {
    tx: broadcast::Sender<Change>,
}

impl Default for ChangeFeed {
    fn default() -> Self {
        Self::new()
    }
}

impl ChangeFeed {
    pub fn new() -> Self {
        Self {
            tx: broadcast::channel(CAPACITY).0,
        }
    }

    /// Announces a committed change. Call it after the commit, not before.
    pub fn publish(&self, student_id: &str, kind: ChangeKind) {
        // Err only means nobody is listening.
        let _ = self.tx.send(Change {
            student_id: student_id.to_string(),
            kind,
        });
    }

    /// A receiver of every change published from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.tx.subscribe()
    }
}
