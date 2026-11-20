//! Transport-neutral permission requests used by protocol adapters.
use serde_json::Value;
use std::path::PathBuf;
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermissionKind {
    Read,
    Search,
    Edit,
    Execute,
    Other,
}
impl PermissionKind {
    pub(crate) fn is_read(self) -> bool {
        matches!(self, Self::Read | Self::Search)
    }
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Execute => "execute",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PermissionRequest {
    pub call_id: String,
    pub kind: PermissionKind,
    pub title: String,
    pub input: Value,
    pub locations: Vec<PathBuf>,
    pub justification: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermissionDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

pub(crate) struct PermissionPrompt {
    pub request: PermissionRequest,
    pub respond: oneshot::Sender<PermissionDecision>,
}
