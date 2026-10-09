use super::dispatch;
use crate::core::{Response, Service};
use crate::{
    logging::{Level, log},
    protocol::AgentState,
    ui::{Action, Command, Update},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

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
            Some(Command::Steer(text)) => {
                ("agent.steer", json!({"text": text}), Some(Action::Prompt))
            }
            Some(Command::QueuedPrompt { text, steer }) => (
                if steer { "agent.steer" } else { "agent.prompt" },
                json!({"text": text}),
                Some(Action::QueuedPrompt),
            ),
            Some(Command::Compact) => ("agent.compact", json!({}), Some(Action::Compact)),
            Some(Command::Reload) => ("agent.reload", json!({}), Some(Action::Reload)),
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
            Some(Command::DeleteSession(id)) => {
                ("session.delete", json!({"id": id}), Some(Action::Catalog))
            }
            Some(Command::Rewind { index }) => (
                "agent.rewind",
                json!({"index": index}),
                Some(Action::Rewind),
            ),
            Some(Command::CycleModel) => ("model.cycle", json!({}), Some(Action::Selection)),
            Some(Command::CycleThinking) => ("thinking.cycle", json!({}), Some(Action::Selection)),
            Some(Command::ListSessions) => ("session.list", json!({}), Some(Action::Catalog)),
            Some(Command::Exit | Command::Login { .. } | Command::CancelLogin(_)) => {
                unreachable!("local commands are handled by the worker loop")
            }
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

    async fn request(&mut self, service: &Service, request: Request) -> Option<Update> {
        match dispatch(service, request.method, Some(request.params)).await {
            Ok(response) => {
                let update = match response {
                    Response::Sessions(sessions) => Some(Update::Sessions(sessions)),
                    Response::State(state) => self.state_update(*state, request.action),
                };
                self.error = None;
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

/// In-process commands and coalesced change notifications; no HTTP, subprocess, or polling.
pub(crate) async fn run_worker(
    service: Service,
    mut commands: mpsc::Receiver<Command>,
    updates: mpsc::Sender<Update>,
) {
    let mut changes = service.subscribe();
    let mut catalog_changes = service.subscribe_catalog();
    let mut polling = PollState::default();
    let mut login = super::login::Login::default();
    loop {
        let command = tokio::select! {
            biased;
            _ = updates.closed() => break,
            command = commands.recv() => match command {
                Some(Command::Exit) | None => break,
                Some(Command::Login { id, method }) => { login.start(service.auth_home(), id, method); continue; }
                Some(Command::CancelLogin(id)) => { if login.id == id { login.stop(); } continue; }
                command => command,
            },
            event = login.next(), if login.active() => {
                if let Some((id, event)) = event {
                    if matches!(event, crate::core::auth::LoginEvent::Complete) {
                        service.authentication_changed();
                    }
                    if updates.send(Update::Login(id, event)).await.is_err() { break; }
                }
                continue;
            },
            result = changes.changed() => { if result.is_err() { break; } None },
            result = catalog_changes.changed() => {
                if result.is_err() { break; }
                Some(Command::ListSessions)
            },
        };
        let update = tokio::select! {
            biased;
            _ = updates.closed() => {
                // Disable commits before dropping the request's locks: its blocking
                // writer may keep running, but exit must not wait for it.
                service.request_exit();
                break;
            },
            update = polling.request(&service, Request::from_command(command)) => update,
        };
        if let Some(update) = update {
            tokio::select! {
                _ = updates.closed() => break,
                result = updates.send(update) => if result.is_err() { break; },
            }
        }
    }
    login.stop();
    service.request_exit();
    // Give cancelled processes/connections a short cleanup window, not an
    // unbounded wait for disk I/O or an owned request such as configuration reload.
    match tokio::time::timeout(std::time::Duration::from_secs(1), service.close()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log(
            Level::Error,
            "Core shutdown failed",
            json!({"error":error.to_string()}),
        ),
        Err(_) => log(Level::Warn, "Core shutdown cleanup timed out", json!({})),
    }
    // Cancellation may be stuck behind I/O or a session lock, and SDK-owned
    // tasks may outlive close(). Kill any remaining groups before returning.
    service.force_exit();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(id: &str, revision: u64) -> AgentState {
        serde_json::from_value(json!({
            "sessionId": id, "revision": revision, "cwd": "/test", "busy": false,
            "items": [],
            "modelName": "Test", "thinkingLevel": "off", "contextWindow": 100,
            "contextTokens": 0, "error": null,
        }))
        .unwrap()
    }

    #[test]
    fn steer_and_queued_prompts_use_distinct_acknowledgements() {
        let request = Request::from_command(Some(Command::Steer("now".into())));
        assert_eq!(request.method, "agent.steer");
        assert_eq!(request.params, json!({"text": "now"}));
        assert_eq!(request.action, Some(Action::Prompt));
        for steer in [false, true] {
            let request = Request::from_command(Some(Command::QueuedPrompt {
                text: "next".into(),
                steer,
            }));
            assert_eq!(
                request.method,
                if steer { "agent.steer" } else { "agent.prompt" }
            );
            assert_eq!(request.params, json!({"text": "next"}));
            assert_eq!(request.action, Some(Action::QueuedPrompt));
        }
    }

    #[test]
    fn deleting_a_session_targets_the_delete_method_and_refreshes_the_catalog() {
        let request = Request::from_command(Some(Command::DeleteSession("target".into())));
        assert_eq!(request.method, "session.delete");
        assert_eq!(request.params, json!({"id": "target"}));
        assert_eq!(request.action, Some(Action::Catalog));
    }

    #[test]
    fn reload_uses_a_distinct_method_and_acknowledgement() {
        let request = Request::from_command(Some(Command::Reload));
        assert_eq!(request.method, "agent.reload");
        assert_eq!(request.params, json!({}));
        assert_eq!(request.action, Some(Action::Reload));
        assert!(matches!(
            PollState::default().state_update(state("one", 1), request.action),
            Some(Update::Applied(Action::Reload, _))
        ));
    }

    #[test]
    fn manual_compaction_uses_its_own_method_and_acknowledgement() {
        let request = Request::from_command(Some(Command::Compact));
        assert_eq!(request.method, "agent.compact");
        assert_eq!(request.params, json!({}));
        assert_eq!(request.action, Some(Action::Compact));
        assert!(matches!(
            PollState::default().state_update(state("one", 1), request.action),
            Some(Update::Applied(Action::Compact, _))
        ));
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
            reason: Some("Use cargo".into()),
        }));
        assert_eq!(
            request.params,
            json!({"id": "request", "decision": "deny", "reason": "Use cargo"})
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
    async fn stops_when_ui_disconnects_without_exit_command() {
        let home = tempfile::tempdir().unwrap();
        let service = Service::new(home.path().to_path_buf(), home.path().to_path_buf()).unwrap();
        dispatch(
            &service,
            "agent.initialize",
            Some(json!({"protocolVersion":5})),
        )
        .await
        .unwrap();
        let (_commands, command_rx) = mpsc::channel(8);
        let (updates, update_rx) = mpsc::channel(1);
        drop(update_rx);
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_worker(service, command_rx, updates),
        )
        .await
        .unwrap();
    }
}
