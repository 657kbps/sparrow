//! Legacy fixture vocabulary, deliberately compiled only into unit tests.
//! Production callers use Operation; keeping this helper avoids rewriting
//! unrelated model, persistence and worktree fixtures during the ACP migration.
use super::{Operation, Response, Service};
use anyhow::{Result, bail};
use serde_json::Value;

/// A home with an explicitly supplied model catalog, independent of examples
/// and production initialization. Global settings still use Config::default().
pub(crate) fn configured_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("models.json"),
        include_bytes!("../../tests/fixtures/models.json"),
    )
    .unwrap();
    home
}

impl Service {
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Response> {
        let string = |key: &str| params[key].as_str().unwrap().to_owned();
        let operation = match method {
            "agent.initialize" => Operation::Initialize {
                resume: params["resume"].as_bool().unwrap_or(false),
            },
            "agent.state" => Operation::State,
            "agent.prompt" => Operation::Prompt(string("text")),
            "agent.steer" => Operation::Steer(string("text")),
            "agent.compact" => Operation::Compact,
            "agent.reload" => Operation::Reload,
            "agent.cancel" => Operation::Cancel,
            "agent.rewind" => Operation::Rewind {
                index: params["index"].as_u64().unwrap() as usize,
            },
            "session.new" => Operation::NewSession,
            "session.list" => Operation::ListSessions,
            "session.resume" => Operation::ResumeSession(string("id")),
            "session.delete" => Operation::DeleteSession(string("id")),
            "model.cycle" => Operation::CycleModel,
            "thinking.cycle" => Operation::CycleThinking,
            "sandbox.toggleFullAccess" => Operation::ToggleFullAccess,
            "permission.respond" => Operation::RespondPermission {
                id: string("id"),
                decision: serde_json::from_value(params["decision"].clone())?,
                reason: params["reason"].as_str().map(str::to_owned),
            },
            "mcp.setEnabled" => Operation::SetMcpEnabled {
                server: string("server"),
                enabled: params["enabled"].as_bool().unwrap(),
            },
            "mcp.discover" => Operation::DiscoverMcp(string("server")),
            _ => bail!("Unknown test operation: {method}"),
        };
        self.execute(operation).await
    }
}
