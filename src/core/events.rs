//! Ordered, bounded protocol events, separate from coalesced TUI snapshots.
//! The stream is advisory: a receiver that falls behind must re-derive the
//! transcript from session state instead of working from dropped events.
use super::session::Message;

/// Lifecycle of a context compaction. The id stays fixed for the whole
/// operation and names the checkpoint a completed compaction installs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactionState {
    Started,
    Completed,
    Failed { error: String },
    Cancelled,
}

#[derive(Clone, Debug)]
pub enum Event {
    Content {
        index: usize,
        attempt: String,
        text: String,
        reasoning: String,
        replace: bool,
    },
    Message {
        index: usize,
        message: Box<Message>,
    },
    /// A compaction is not part of the message history, so transports that
    /// present it must learn about it before the next usage snapshot does.
    Compaction {
        id: String,
        state: CompactionState,
    },
}
