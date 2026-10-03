use super::{CoreProcess, client::RpcClient};
use crate::{
    logging::{Level, log},
    protocol::AgentState,
    ui::{Action, Command, Update},
};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{sync::mpsc, time};

struct Request {
    method: &'static str,
    params: Value,
    action: Option<Action>,
}

impl Request {
    fn from_command(command: Option<Command>) -> Self {
        let (method, params, action) = match command {
            Some(Command::Prompt(text)) => {
                ("agent.prompt", json!({"text": text}), Some(Action::Prompt))
            }
            Some(Command::Cancel) => ("agent.cancel", json!({}), Some(Action::Selection)),
            Some(Command::RespondPermission {
                id,
                decision,
                reason,
            }) => {
                let mut params = json!({"id": id, "decision": decision});
                if let Some(reason) = reason {
                    params["reason"] = json!(reason);
                }
                ("permission.respond", params, Some(Action::Permission))
            }
            Some(Command::SetMcpEnabled { server, enabled }) => (
                "mcp.setEnabled",
                json!({"server": server, "enabled": enabled}),
                Some(Action::Mcp),
            ),
            Some(Command::DiscoverMcp(server)) => {
                ("mcp.discover", json!({"server": server}), Some(Action::Mcp))
            }
            Some(Command::NewSession) => ("session.new", json!({}), Some(Action::Session)),
            Some(Command::ResumeSession(id)) => {
                ("session.resume", json!({"id": id}), Some(Action::Session))
            }
            Some(Command::CycleModel) => ("model.cycle", json!({}), Some(Action::Selection)),
            Some(Command::CycleThinking) => ("thinking.cycle", json!({}), Some(Action::Selection)),
            Some(Command::ListSessions) => ("session.list", json!({}), Some(Action::Catalog)),
            Some(Command::Exit) => unreachable!("exit is handled by the worker loop"),
            None => ("agent.state", json!({}), None),
        };
        Self {
            method,
            params,
            action,
        }
    }
}

#[derive(Default)]
struct PollState {
    revision: Option<(String, u64)>,
    error: Option<String>,
}

impl PollState {
    fn state_update(&mut self, state: AgentState, action: Option<Action>) -> Option<Update> {
        let revision = (state.session_id.clone(), state.revision);
        let changed = self.revision.as_ref() != Some(&revision);
        self.revision = Some(revision);
        if let Some(action) = action {
            Some(Update::Applied(action, state))
        } else if changed || self.error.is_some() {
            Some(Update::State(state))
        } else {
            None
        }
    }

    async fn request(&mut self, client: &mut RpcClient, request: Request) -> Option<Update> {
        let result: Result<Option<Update>> = if request.action == Some(Action::Catalog) {
            client
                .call(request.method, request.params)
                .await
                .map(|sessions| Some(Update::Sessions(sessions)))
        } else {
            client
                .call(request.method, request.params)
                .await
                .map(|state| self.state_update(state, request.action))
        };
        match result {
            Ok(update) => {
                if self.error.take().is_some() {
                    log(Level::Info, "Core connection recovered", json!({}));
                }
                update
            }
            Err(error) => self.failure(request.method, request.action, error.to_string()),
        }
    }

    fn failure(&mut self, method: &str, action: Option<Action>, message: String) -> Option<Update> {
        if action.is_none() && self.error.as_ref() == Some(&message) {
            return None;
        }
        log(
            Level::Warn,
            "Core operation failed",
            json!({"method": method, "error": message}),
        );
        self.error = Some(message.clone());
        Some(Update::Error(action, message))
    }
}

/// Serialize transport operations; explicit acknowledgements remain independent of polling.
pub(crate) async fn run_worker(
    mut core: CoreProcess,
    mut commands: mpsc::Receiver<Command>,
    updates: mpsc::Sender<Update>,
) {
    let mut interval = time::interval(Duration::from_millis(120));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut polling = PollState::default();
    loop {
        let command = tokio::select! {
            _ = updates.closed() => break,
            command = commands.recv() => match command {
                Some(Command::Exit) | None => break,
                command => command,
            },
            _ = interval.tick() => None,
        };
        // Drop an in-flight HTTP request when the UI disappears, rather than waiting for its timeout.
        let update = tokio::select! {
            _ = updates.closed() => break,
            update = polling.request(&mut core.client, Request::from_command(command)) => update,
        };
        if let Some(update) = update {
            tokio::select! {
                _ = updates.closed() => break,
                result = updates.send(update) => if result.is_err() { break; },
            }
        }
    }
    core.stop().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDirectory;
    use std::path::Path;

    fn state(id: &str, revision: u64) -> AgentState {
        serde_json::from_value(json!({
            "sessionId": id, "revision": revision, "cwd": "/test", "busy": false,
            "items": [], "ui": {"thinkingMaxLines": 6, "toolMaxLines": 8},
            "modelName": "Test", "thinkingLevel": "off", "contextWindow": 100,
            "contextTokens": 0, "error": null,
        }))
        .unwrap()
    }

    #[test]
    fn mcp_commands_use_management_methods_and_state_acknowledgements() {
        let request = Request::from_command(Some(Command::SetMcpEnabled {
            server: "local".into(),
            enabled: false,
        }));
        assert_eq!(request.method, "mcp.setEnabled");
        assert_eq!(request.params, json!({"server": "local", "enabled": false}));
        assert_eq!(request.action, Some(Action::Mcp));
        let request = Request::from_command(Some(Command::DiscoverMcp("local".into())));
        assert_eq!(request.method, "mcp.discover");
        assert_eq!(request.params, json!({"server": "local"}));
        assert_eq!(request.action, Some(Action::Mcp));
        assert!(matches!(
            PollState::default().state_update(state("one", 1), request.action),
            Some(Update::Applied(Action::Mcp, _))
        ));
    }

    #[test]
    fn permission_responses_omit_absent_reasons_and_forward_provided_reasons() {
        use crate::protocol::PermissionDecision;
        let request = Request::from_command(Some(Command::RespondPermission {
            id: "request".into(),
            decision: PermissionDecision::AllowSession,
            reason: None,
        }));
        assert_eq!(request.method, "permission.respond");
        assert_eq!(
            request.params,
            json!({"id": "request", "decision": "allow_session"})
        );
        assert_eq!(request.action, Some(Action::Permission));
        let request = Request::from_command(Some(Command::RespondPermission {
            id: "request".into(),
            decision: PermissionDecision::Deny,
            reason: Some("Use pnpm".into()),
        }));
        assert_eq!(
            request.params,
            json!({"id": "request", "decision": "deny", "reason": "Use pnpm"})
        );
    }

    #[test]
    fn polling_deduplicates_snapshots_but_not_acknowledgements_or_recovery() {
        let mut poll = PollState::default();
        assert!(matches!(
            poll.state_update(state("one", 1), None),
            Some(Update::State(_))
        ));
        assert!(poll.state_update(state("one", 1), None).is_none());
        assert!(matches!(
            poll.state_update(state("one", 1), Some(Action::Prompt)),
            Some(Update::Applied(Action::Prompt, _))
        ));
        assert!(matches!(
            poll.state_update(state("two", 1), None),
            Some(Update::State(_))
        ));
        assert!(
            poll.failure("agent.state", None, "offline".into())
                .is_some()
        );
        assert!(
            poll.failure("agent.state", None, "offline".into())
                .is_none()
        );
        assert!(matches!(
            poll.state_update(state("two", 1), None),
            Some(Update::State(_))
        ));
    }

    #[tokio::test]
    async fn cancels_an_in_flight_poll_when_the_ui_disconnects() {
        let home = TestDirectory::new();
        let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
            .await
            .unwrap();
        core.initialize(false).await.unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        core.client.set_port(listener.local_addr().unwrap().port());
        listener.set_nonblocking(true).unwrap();
        let (accepted, connected) = tokio::sync::oneshot::channel();
        let (release, stopped) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((_connection, _)) => {
                        let _ = accepted.send(());
                        let _ = stopped.recv_timeout(Duration::from_secs(10));
                        return;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("mock server failed: {error}"),
                }
            }
        });
        let (_commands, command_rx) = mpsc::channel(8);
        let (updates, update_rx) = mpsc::channel(8);
        let mut worker = tokio::spawn(run_worker(core, command_rx, updates));
        let connected = time::timeout(Duration::from_secs(5), connected).await;
        drop(update_rx);
        let result = time::timeout(Duration::from_secs(5), &mut worker).await;
        if result.is_err() {
            worker.abort();
            let _ = worker.await;
        }
        let _ = release.send(());
        server.join().unwrap();
        connected.unwrap().unwrap();
        result.unwrap().unwrap();
    }

    #[tokio::test]
    async fn stops_when_ui_disconnects_even_without_revision_changes_or_exit_command() {
        let home = TestDirectory::new();
        let mut core = CoreProcess::start_for_test(Path::new(env!("CARGO_MANIFEST_DIR")), &home.0)
            .await
            .unwrap();
        core.initialize(false).await.unwrap();
        let (_commands, command_rx) = mpsc::channel(8);
        let (updates, update_rx) = mpsc::channel(8);
        drop(update_rx);
        time::timeout(
            Duration::from_secs(5),
            run_worker(core, command_rx, updates),
        )
        .await
        .unwrap();
    }
}
