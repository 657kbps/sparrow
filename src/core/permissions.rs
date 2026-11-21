//! Transport-neutral permission requests used by protocol adapters.
use super::runtime_notice;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, sync::LazyLock};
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

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PermissionMode {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    FullAccess,
}

impl PermissionMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "read_only" => Some(Self::ReadOnly),
            "workspace_write" => Some(Self::WorkspaceWrite),
            "full_access" => Some(Self::FullAccess),
            _ => None,
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::ReadOnly => {
                "Only read and search tools are allowed. write, edit, shell, MCP, and other non-read tools are denied without a permission prompt; selecting a session-wide allow does not lift this mode."
            }
            Self::WorkspaceWrite => {
                "Writes and shell commands are confined to the workspace, a private temporary directory, and configured sandbox writable roots. Writes outside those roots, explicit shell escalation, and other non-read tools may require approval."
            }
            Self::FullAccess => {
                "The write sandbox is disabled and non-read tools execute without permission prompts."
            }
        }
    }

    pub(crate) fn notice(self) -> String {
        runtime_notice(
            "permission",
            format!(
                "Active permission mode: `{}`. {}",
                self.as_str(),
                self.description()
            ),
        )
    }

    pub(crate) fn change_notice(self, previous: Self) -> String {
        runtime_notice(
            "permission",
            format!(
                "Permission mode changed from `{}` to `{}`. {}",
                previous.as_str(),
                self.as_str(),
                self.description()
            ),
        )
    }

    pub(crate) fn context_notice(self, previous: Option<Self>) -> String {
        match previous {
            Some(previous) if previous != self => self.change_notice(previous),
            _ => self.notice(),
        }
    }
}

/// Static policy guide for the system prompt. The active mode must not appear
/// here: it is announced as a conversation message so mode changes never rewrite
/// the prompt cache prefix.
pub(crate) fn modes_prompt() -> &'static str {
    static PROMPT: LazyLock<String> = LazyLock::new(|| {
        format!(
            "## Permission modes\n\n\
             A session runs in exactly one permission mode. The active mode is sent as a runtime permission notice in the conversation; do not infer it from this section, and do not assume an earlier notice still applies.\n\n\
             - `{}`: {}\n\
             - `{}`: {}\n\
             - `{}`: {}\n\n\
             Permission changes take effect immediately, including during a running turn. If a tool is denied by the active mode, do not retry it unchanged or claim that it succeeded.",
            PermissionMode::ReadOnly.as_str(),
            PermissionMode::ReadOnly.description(),
            PermissionMode::WorkspaceWrite.as_str(),
            PermissionMode::WorkspaceWrite.description(),
            PermissionMode::FullAccess.as_str(),
            PermissionMode::FullAccess.description(),
        )
    });
    &PROMPT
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
