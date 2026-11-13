//! Core operations shared by the TUI worker and unit tests.
use anyhow::{Result, ensure};

#[derive(Clone, Debug)]
pub enum Operation {
    Initialize { resume: bool },
    InitializeSession(String),
    State,
    Prompt(String),
    Steer(String),
    Compact,
    Reload,
    Cancel,
    CancelTask(String),
    Rewind { index: usize },
    NewSession,
    ListSessions,
    ResumeSession(String),
    DeleteSession(String),
    CycleModel,
    CycleThinking,
    SetMcpEnabled { server: String, enabled: bool },
    DiscoverMcp(String),
}

impl Operation {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Prompt(text) | Self::Steer(text) => ensure!(
                !text.trim().is_empty() && text.encode_utf16().count() <= 1_000_000,
                "Prompt must contain between 1 and 1000000 characters"
            ),
            Self::InitializeSession(id)
            | Self::ResumeSession(id)
            | Self::DeleteSession(id)
            | Self::CancelTask(id) => {
                uuid::Uuid::parse_str(id)?;
            }
            Self::SetMcpEnabled { server, .. } | Self::DiscoverMcp(server) => {
                ensure!(!server.is_empty(), "Missing MCP server")
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_inputs_independently_of_transport() {
        assert!(Operation::Prompt(" ".into()).validate().is_err());
        assert!(Operation::Prompt("hello".into()).validate().is_ok());
        assert!(
            Operation::ResumeSession("../session".into())
                .validate()
                .is_err()
        );
        assert!(
            Operation::InitializeSession("invalid".into())
                .validate()
                .is_err()
        );
        assert!(
            Operation::InitializeSession(uuid::Uuid::new_v4().to_string())
                .validate()
                .is_ok()
        );
    }
}
