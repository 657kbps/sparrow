use crate::protocol::{AgentState, SessionSummary};

/// Local UI/worker messages. Explicit acknowledgements never confuse polls with submitted input.
pub(crate) enum Command {
    Prompt(String),
    Cancel,
    NewSession,
    ListSessions,
    ResumeSession(String),
    CycleModel,
    CycleThinking,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Prompt,
    Session,
    Selection,
    Catalog,
}

pub(crate) enum Update {
    State(AgentState),
    Applied(Action, AgentState),
    Sessions(Vec<SessionSummary>),
    Error(Option<Action>, String),
}
