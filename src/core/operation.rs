//! Transport-independent operations shared by the TUI and protocol adapters.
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
    StopBackground(String),
    Rewind { index: usize },
    NewSession,
    ListSessions,
    ResumeSession(String),
    DeleteSession(String),
    CycleModel,
    CycleThinking,
    SetModel(String),
    SetThinking(String),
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
            Self::SetModel(value) | Self::SetThinking(value) => {
                if value.is_empty() || value.len() > 4096 {
                    return Err(super::InvalidSetting("Invalid selection value").into());
                }
            }
            Self::InitializeSession(id)
            | Self::ResumeSession(id)
            | Self::DeleteSession(id)
            | Self::CancelTask(id)
            | Self::StopBackground(id) => {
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
        assert!(
            Operation::StopBackground("invalid".into())
                .validate()
                .is_err()
        );
        assert!(
            Operation::StopBackground(uuid::Uuid::new_v4().to_string())
                .validate()
                .is_ok()
        );
    }
}
