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

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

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

/// A cloneable handle on the feed. Clones share one channel, and the per-student channels.
#[derive(Debug, Clone)]
pub struct ChangeFeed {
    tx: broadcast::Sender<Change>,
    /// Channels of one student's changes only, while someone subscribes to them.
    students: Arc<Mutex<HashMap<String, broadcast::Sender<Change>>>>,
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
            students: Arc::default(),
        }
    }

    /// Announces a committed change. Call it after the commit, not before.
    pub fn publish(&self, student_id: &str, kind: ChangeKind) {
        let change = Change {
            student_id: student_id.to_string(),
            kind,
        };
        let mut students = self.students.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = students.get(student_id) {
            if tx.receiver_count() == 0 {
                students.remove(student_id);
            } else {
                let _ = tx.send(change.clone());
            }
        }
        drop(students);
        // Err only means nobody is listening.
        let _ = self.tx.send(change);
    }

    /// A receiver of one student's changes from now on. Others' changes never reach it, so it
    /// falls behind (`Lagged`) only through that student's own activity.
    pub fn subscribe_student(&self, student_id: &str) -> broadcast::Receiver<Change> {
        let mut students = self.students.lock().unwrap_or_else(PoisonError::into_inner);
        students.retain(|_, tx| tx.receiver_count() > 0);
        students
            .entry(student_id.to_string())
            .or_insert_with(|| broadcast::channel(CAPACITY).0)
            .subscribe()
    }

    /// A receiver of every change published from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_student_subscriber_sees_only_that_student_and_never_lags_on_others() {
        let feed = ChangeFeed::new();
        let mut mine = feed.subscribe_student("a");
        for _ in 0..(CAPACITY * 4) {
            feed.publish("b", ChangeKind::Answer);
        }
        feed.publish("a", ChangeKind::Graph);
        let got = mine.try_recv().expect("no lag, one change");
        assert_eq!(
            (got.student_id.as_str(), got.kind),
            ("a", ChangeKind::Graph)
        );
        assert!(mine.try_recv().is_err());
        drop(mine);
        feed.publish("a", ChangeKind::Answer);
        assert!(
            feed.students.lock().unwrap().is_empty(),
            "unused channels go"
        );
    }
}
