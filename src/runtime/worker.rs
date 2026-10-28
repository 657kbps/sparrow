use crate::core::{Operation, Response, Service};
use crate::{
    logging::{Level, log},
    protocol::AgentState,
    ui::{Action, Command, Update},
};
use serde_json::json;
use tokio::sync::mpsc;

struct Request {
    operation: Operation,
    action: Option<Action>,
}

impl Request {
    fn from_command(command: Option<Command>) -> Self {
        let (operation, action) = match command {
            Some(Command::Prompt(text)) => (Operation::Prompt(text), Some(Action::Prompt)),
            Some(Command::Steer(text)) => (Operation::Steer(text), Some(Action::Prompt)),
            Some(Command::QueuedPrompt { text, steer }) => (
                if steer {
                    Operation::Steer(text)
                } else {
                    Operation::Prompt(text)
                },
                Some(Action::QueuedPrompt),
            ),
            Some(Command::Compact) => (Operation::Compact, Some(Action::Compact)),
            Some(Command::Reload) => (Operation::Reload, Some(Action::Reload)),
            Some(Command::Cancel) => (Operation::Cancel, Some(Action::Selection)),
            Some(Command::ToggleFullAccess) => {
                (Operation::ToggleFullAccess, Some(Action::Selection))
            }
            Some(Command::CancelTask(id)) => (Operation::CancelTask(id), Some(Action::Background)),
            Some(Command::RespondPermission {
                id,
                decision,
                reason,
            }) => (
                Operation::RespondPermission {
                    id,
                    decision,
                    reason,
                },
                Some(Action::Permission),
            ),
            Some(Command::SetMcpEnabled { server, enabled }) => (
                Operation::SetMcpEnabled { server, enabled },
                Some(Action::Mcp),
            ),
            Some(Command::DiscoverMcp(server)) => {
                (Operation::DiscoverMcp(server), Some(Action::Mcp))
            }
            Some(Command::NewSession) => (Operation::NewSession, Some(Action::Session)),
            Some(Command::ResumeSession(id)) => {
                (Operation::ResumeSession(id), Some(Action::Session))
            }
            Some(Command::DeleteSession(id)) => {
                (Operation::DeleteSession(id), Some(Action::Catalog))
            }
            Some(Command::Rewind { index }) => (Operation::Rewind { index }, Some(Action::Rewind)),
            Some(Command::CycleModel) => (Operation::CycleModel, Some(Action::Selection)),
            Some(Command::CycleThinking) => (Operation::CycleThinking, Some(Action::Selection)),
            Some(Command::ListSessions) => (Operation::ListSessions, Some(Action::Catalog)),
            Some(
                Command::Exit
                | Command::Login { .. }
                | Command::CancelLogin(_)
                | Command::ViewTask(_),
            ) => {
                unreachable!("local commands are handled by the worker loop")
            }
            None => (Operation::State, None),
        };
        Self { operation, action }
    }
}

#[derive(Default)]
struct PollState {
    revision: Option<(String, u64)>,
    error: Option<String>,
    items_cursor: Option<(String, u64)>,
}

impl PollState {
    fn state_update(&mut self, state: AgentState, action: Option<Action>) -> Option<Update> {
        let revision = (state.session_id.clone(), state.revision);
        let items_cursor = (state.session_id.clone(), state.items_revision);
        let changed = self.revision.as_ref() != Some(&revision)
            || self.items_cursor.as_ref() != Some(&items_cursor);
        self.revision = Some(revision);
        if let Some(action) = action {
            self.items_cursor = Some(items_cursor);
            Some(Update::Applied(action, state))
        } else if changed || self.error.is_some() {
            self.items_cursor = Some(items_cursor);
            Some(Update::State(state))
        } else {
            None
        }
    }

    async fn request(&mut self, service: &Service, request: Request) -> Option<Update> {
        let operation = format!("{:?}", std::mem::discriminant(&request.operation));
        let result = if matches!(request.operation, Operation::State) {
            service
                .state_since(
                    self.items_cursor
                        .as_ref()
                        .map(|(id, revision)| (id.as_str(), *revision)),
                )
                .await
                .map(|state| Response::State(Box::new(state)))
        } else {
            service.execute(request.operation).await
        };
        match result {
            Ok(response) => {
                let update = match response {
                    Response::Sessions(sessions) => Some(Update::Sessions(sessions)),
                    Response::State(state) => self.state_update(*state, request.action),
                };
                self.error = None;
                update
            }
            Err(error) => self.failure(
                &operation,
                request.action,
                crate::core::model::error_for_user(&error),
            ),
        }
    }

    fn failure(&mut self, method: &str, action: Option<Action>, message: String) -> Option<Update> {
        self.items_cursor = None;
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
    let mut viewed_task = None;
    loop {
        let command = tokio::select! {
            biased;
            _ = updates.closed() => break,
            command = commands.recv() => match command {
                Some(Command::Exit) | None => break,
                Some(Command::Login { id, method }) => { login.start(service.auth_home(), id, method); continue; }
                Some(Command::CancelLogin(id)) => { if login.id == id { login.stop(); } continue; }
                Some(Command::ViewTask(id)) => { viewed_task = id; None }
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
            result = changes.changed() => {
                if result.is_err() { break; }
                // Coalesce all workers' streaming revisions into one UI frame.
                // This bounds projection frequency as well as channel backlog.
                tokio::select! {
                    _ = updates.closed() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(33)) => {},
                }
                changes.borrow_and_update();
                None
            },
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
        if let Some(id) = viewed_task.clone() {
            let state = tokio::select! {
                _ = updates.closed() => break,
                state = service.task_state(&id) => state.ok().map(Box::new),
            };
            if state.is_none() {
                viewed_task = None;
            }
            tokio::select! {
                _ = updates.closed() => break,
                sent = updates.send(Update::TaskView { id, state }) => { if sent.is_err() { break; } },
            }
        }
    }
    login.stop();
    shutdown(&service).await;
}

/// Also used when a signal interrupts initialization before the worker exists.
pub(super) async fn shutdown(service: &Service) {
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
        assert!(matches!(request.operation, Operation::Steer(ref text) if text == "now"));
        assert_eq!(request.action, Some(Action::Prompt));
        for steer in [false, true] {
            let request = Request::from_command(Some(Command::QueuedPrompt {
                text: "next".into(),
                steer,
            }));
            assert_eq!(matches!(request.operation, Operation::Steer(_)), steer);
            assert_eq!(request.action, Some(Action::QueuedPrompt));
        }
    }

    #[test]
    fn deleting_a_session_targets_the_delete_method_and_refreshes_the_catalog() {
        let request = Request::from_command(Some(Command::DeleteSession("target".into())));
        assert!(matches!(request.operation, Operation::DeleteSession(ref id) if id == "target"));
        assert_eq!(request.action, Some(Action::Catalog));
    }

    #[test]
    fn reload_uses_a_distinct_method_and_acknowledgement() {
        let request = Request::from_command(Some(Command::Reload));
        assert!(matches!(request.operation, Operation::Reload));
        assert_eq!(request.action, Some(Action::Reload));
        assert!(matches!(
            PollState::default().state_update(state("one", 1), request.action),
            Some(Update::Applied(Action::Reload, _))
        ));
    }

    #[test]
    fn manual_compaction_uses_its_own_method_and_acknowledgement() {
        let request = Request::from_command(Some(Command::Compact));
        assert!(matches!(request.operation, Operation::Compact));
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
        assert!(
            matches!(request.operation, Operation::SetMcpEnabled { ref server, enabled: false } if server == "local")
        );
        assert_eq!(request.action, Some(Action::Mcp));
        let request = Request::from_command(Some(Command::DiscoverMcp("local".into())));
        assert!(
            matches!(request.operation, Operation::DiscoverMcp(ref server) if server == "local")
        );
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
        assert!(matches!(
            request.operation,
            Operation::RespondPermission {
                decision: PermissionDecision::AllowSession,
                reason: None,
                ..
            }
        ));
        assert_eq!(request.action, Some(Action::Permission));
        let request = Request::from_command(Some(Command::RespondPermission {
            id: "request".into(),
            decision: PermissionDecision::Deny,
            reason: Some("Use cargo".into()),
        }));
        assert!(
            matches!(request.operation, Operation::RespondPermission { decision: PermissionDecision::Deny, reason: Some(ref reason), .. } if reason == "Use cargo")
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
        let home = crate::core::test_support::configured_home();
        let service = Service::new(home.path().to_path_buf(), home.path().to_path_buf()).unwrap();
        service
            .execute(Operation::Initialize { resume: false })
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
