use crate::protocol::{AgentState, PermissionDecision, SessionSummary};

#[derive(Clone, Debug)]
pub(crate) struct PromptContent {
    pub text: String,
    pub attachments: Vec<serde_json::Value>,
}

impl PromptContent {
    pub(crate) fn into_prompt(self) -> crate::core::Prompt {
        crate::core::Prompt {
            text: self.text,
            display_text: None,
            attachments: self.attachments,
        }
    }
}

/// Local UI/worker messages. Explicit acknowledgements never confuse polls with submitted input.
pub(crate) enum Command {
    Prompt(String),
    Steer(String),
    PromptContent(PromptContent),
    SteerContent(PromptContent),
    QueuedPrompt {
        text: String,
        steer: bool,
    },
    QueuedPromptContent {
        content: PromptContent,
        steer: bool,
    },
    Compact,
    Reload,
    Cancel,
    RespondPermission {
        id: String,
        decision: PermissionDecision,
        reason: Option<String>,
    },
    SetMcpEnabled {
        server: String,
        enabled: bool,
    },
    DiscoverMcp(String),
    NewSession,
    ListSessions,
    ResumeSession(String),
    DeleteSession(String),
    /// Rewind the conversation to before the `index`-th user message (0-based,
    /// counting user messages only). Not undoable.
    Rewind {
        index: usize,
    },
    CycleModel,
    CycleThinking,
    /// Toggle session-wide Full Access: skip the workspace-write sandbox.
    ToggleFullAccess,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Prompt,
    QueuedPrompt,
    Compact,
    Cancel,
    Reload,
    Rewind,
    Session,
    Selection,
    Catalog,
    Permission,
    Mcp,
}

pub(crate) enum Update {
    State(AgentState),
    Applied(Action, AgentState),
    Sessions(Vec<SessionSummary>),
    Error(Option<Action>, String),
}
