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
    CycleModel,
    CycleThinking,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Prompt,
    QueuedPrompt,
    Compact,
    Reload,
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
