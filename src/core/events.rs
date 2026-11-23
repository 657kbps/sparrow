//! Ordered, bounded protocol events, separate from coalesced TUI snapshots.
//! The stream is advisory: a receiver that falls behind must re-derive the
//! transcript from session state instead of working from dropped events.
use super::session::Message;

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
}
