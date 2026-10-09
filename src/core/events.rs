//! Ordered, bounded protocol events, separate from coalesced TUI snapshots.
//! Receivers must treat lag as an error, never silently discard updates.
use super::session::Message;
use crate::protocol::PermissionRequest;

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
    Permission {
        call_id: String,
        request: PermissionRequest,
    },
    Finished {
        cancelled: bool,
        error: Option<String>,
    },
}
