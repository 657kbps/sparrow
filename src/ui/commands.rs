use crate::protocol::{AgentState, PermissionDecision, SessionSummary};

/// Local UI/worker messages. Explicit acknowledgements never confuse polls with submitted input.
pub(crate) enum Command {
    Prompt(String),
    Steer(String),
    QueuedPrompt {
        text: String,
        steer: bool,
    },
    Compact,
    Reload,
    Login {
        id: uuid::Uuid,
        method: crate::core::auth::LoginMethod,
    },
    CancelLogin(uuid::Uuid),
    Cancel,
    CancelTask(String),
    ViewTask(Option<String>),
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
    Background,
}

pub(crate) enum Update {
    Login(uuid::Uuid, crate::core::auth::LoginEvent),
    State(AgentState),
    TaskView {
        id: String,
        state: Option<Box<AgentState>>,
    },
    Applied(Action, AgentState),
    Sessions(Vec<SessionSummary>),
    Error(Option<Action>, String),
}
