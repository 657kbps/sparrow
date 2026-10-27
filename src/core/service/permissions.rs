//! Interactive permission waits and session-local approvals.
//! Publishing a reply and recording its session rule happen under the same data
//! lock, before another tool can ask for authorization.
use super::Service;
use crate::{
    core::{
        config::Config,
        mcp::Manager,
        permissions::{self, Ruleset},
        session::ToolCall,
    },
    logging::{Level, log},
    protocol::{PermissionDecision, PermissionRequest, PermissionScope},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct PermissionState {
    pub(super) pending: Option<PendingPermission>,
    /// Session approvals, appended after configured rules when building a policy.
    /// Cleared on session replacement, configuration reload or worktree switch.
    pub(super) rules: Ruleset,
}

struct PermissionReply {
    decision: PermissionDecision,
    reason: Option<String>,
}

pub(super) struct PendingPermission {
    pub(super) request: PermissionRequest,
    call_id: String,
    rule: permissions::Rule,
    reply: oneshot::Sender<PermissionReply>,
}

impl Service {
    /// A lightweight snapshot for session-lifetime approval consumers. The
    /// serial gate keeps a request pending until answered or cancelled, so
    /// coalesced revisions cannot lose an actionable permission dialog.
    pub(crate) async fn pending_permission(&self) -> Result<Option<(String, PermissionRequest)>> {
        let data = self.shared.data.lock().await;
        let active = data.as_ref().context("Initialize the agent first")?;
        Ok(active
            .permissions
            .pending
            .as_ref()
            .map(|pending| (pending.call_id.clone(), pending.request.clone())))
    }

    pub(super) fn tool_checks(
        &self,
        config: &Config,
        manager: &Manager,
        tool: &str,
        args: &Value,
        cwd: &Path,
        session: &Ruleset,
    ) -> Result<Vec<permissions::Check>> {
        let servers: Vec<String> = manager
            .snapshots()
            .into_iter()
            .filter(|server| server.enabled)
            .map(|server| server.name)
            .collect();
        let policy = permissions::Policy::new(&config.permission, cwd, &self.shared.home, servers)?
            .with_session(session.clone());
        policy.gates(tool, args)
    }

    pub(super) async fn authorize(
        &self,
        call: &ToolCall,
        args: &Value,
        check: permissions::Check,
        cancel: &CancellationToken,
    ) -> Result<()> {
        // Child agents share the visible parent's approval queue, never a
        // hidden dialog. Preserve provenance for transport-level routing.
        if let Some(parent) = &self.shared.permission_parent {
            let parent = parent.upgrade().context("Parent agent unavailable")?;
            let id = self
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .context("Agent unavailable")?
                .session
                .id
                .clone();
            return Service { shared: parent }
                .authorize_for(call, args, check, cancel, Some(id))
                .await;
        }
        self.authorize_for(call, args, check, cancel, None).await
    }

    async fn authorize_for(
        &self,
        call: &ToolCall,
        args: &Value,
        check: permissions::Check,
        cancel: &CancellationToken,
        agent_id: Option<String>,
    ) -> Result<()> {
        let started = std::time::Instant::now();
        let _gate = tokio::select! {
            _ = cancel.cancelled() => bail!("Permission confirmation cancelled"),
            guard = self.shared.permission_gate.lock() => guard,
        };
        let rule = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            // Another agent may have granted this surface while we queued for
            // the approval gate. Rebuild with the live session rules before
            // publishing a redundant dialog; never ignore a newly denied gate.
            if !active.permissions.rules.is_empty() {
                let gates = self.tool_checks(
                    &active.config,
                    &active.mcp,
                    &call.name,
                    args,
                    Path::new(&active.session.cwd),
                    &active.permissions.rules,
                )?;
                ensure!(
                    !gates
                        .iter()
                        .any(|gate| gate.state == permissions::State::Deny),
                    "Permission denied"
                );
                if gates
                    .iter()
                    .filter(|gate| gate.surface == check.surface)
                    .all(|gate| gate.state == permissions::State::Allow)
                {
                    return Ok(());
                }
            }
            let policy = permissions::Policy::new(
                &active.config.permission,
                &PathBuf::from(active.session.cwd.clone()),
                &self.shared.home,
                Vec::new(),
            )?;
            policy.session_rule(&check)
        };
        let id = uuid::Uuid::new_v4().to_string();
        let (send, mut receive) = oneshot::channel();
        let timeout_ms = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            active.permissions.pending = Some(PendingPermission {
                call_id: call.id.clone(),
                request: PermissionRequest {
                    id: id.clone(),
                    agent_id,
                    tool: call.name.clone(),
                    input: args.to_string(),
                    rules: vec![check.rule],
                    surface: Some(check.surface),
                    command: check.command,
                    full_command: args["command"].as_str().map(String::from),
                    session_scope: if check.request_only {
                        PermissionScope::Request
                    } else {
                        PermissionScope::Rules
                    },
                },
                rule,
                reply: send,
            });
            self.emit(crate::core::Event::Permission {
                call_id: call.id.clone(),
                request: active.permissions.pending.as_ref().unwrap().request.clone(),
            });
            self.changed();
            active.config.permission_timeout_ms
        };
        let prompted = std::time::Instant::now();
        log(
            Level::Info,
            "Permission confirmation started",
            json!({
                "id":id,"callId":call.id,"toolName":call.name,
                "queueMs":started.elapsed().as_millis(),"timeoutMs":timeout_ms,
            }),
        );
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let mut data = self.shared.data.lock().await;
                if let Some(active) = data.as_mut()
                    && active.permissions.pending.as_ref().is_some_and(|pending| pending.request.id == id) {
                    active.permissions.pending = None;
                    self.changed();
                }
                bail!("Permission confirmation cancelled")
            },
            reply = &mut receive => reply.context("Permission confirmation interrupted")?,
            _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
                let mut data = self.shared.data.lock().await;
                let active = data.as_mut().context("Agent unavailable")?;
                if active.permissions.pending.as_ref().is_some_and(|pending| pending.request.id == id) {
                    active.permissions.pending = None;
                    self.changed();
                    log(Level::Warn, "Permission confirmation timed out", json!({"id":id,"callId":call.id,"toolName":call.name,"timeoutMs":timeout_ms,"waitMs":prompted.elapsed().as_millis()}));
                    bail!("Permission confirmation timed out after {timeout_ms} ms; automatically denied");
                }
                // A reply may have won the lock while this deadline was being polled.
                // Respect that reply rather than discarding a submitted approval.
                drop(data);
                receive.await.context("Permission confirmation interrupted")?
            },
        };
        log(
            Level::Info,
            "Permission confirmation finished",
            json!({
                "id":id,"callId":call.id,"toolName":call.name,
                "waitMs":prompted.elapsed().as_millis(),
                "outcome":if response.decision == PermissionDecision::Deny { "denied" } else { "approved" },
            }),
        );
        if response.decision == PermissionDecision::Deny {
            bail!(
                "Permission denied by user{}",
                response
                    .reason
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            );
        }
        Ok(())
    }

    pub(super) async fn respond(
        &self,
        id: &str,
        decision: PermissionDecision,
        reason: Option<String>,
    ) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active
                .permissions
                .pending
                .as_ref()
                .is_some_and(|p| p.request.id == id),
            "Permission request is no longer active"
        );
        let pending = active.permissions.pending.take().unwrap();
        pending
            .reply
            .send(PermissionReply {
                decision,
                reason: reason.map(|r| r.trim().to_owned()),
            })
            .map_err(|_| anyhow::anyhow!("Permission request is no longer active"))?;
        // Commit the session rule under the same lock as the reply, before any
        // later authorization can publish another request for this rule.
        if decision == PermissionDecision::AllowSession {
            active.permissions.rules.push(pending.rule);
        }
        self.changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config-rule-driven ask on the bash surface.
    fn check(request_only: bool, command: &str) -> permissions::Check {
        let rule = permissions::Rule::new("bash", "git commit *", permissions::State::Ask);
        let mut check =
            permissions::Check::from_rule("bash", "bash", &rule, Some(command.to_string()));
        check.request_only = request_only;
        check.with_command(Some(command.to_string()))
    }

    #[tokio::test]
    async fn session_grants_are_recorded_before_the_confirmation_waiter_resumes() {
        for request_only in [false, true] {
            let root = crate::core::test_support::configured_home();
            let service = Service::new(root.path().into(), root.path().into()).unwrap();
            service
                .call("agent.initialize", json!({"resume":false}))
                .await
                .unwrap();
            let cancel = CancellationToken::new();
            let call = ToolCall {
                id: "first".into(),
                name: "bash".into(),
                arguments: String::new(),
            };
            let first_args = json!({"command":"git commit -m first"});
            let mut first = Box::pin(service.authorize(
                &call,
                &first_args,
                check(request_only, "git commit -m first"),
                &cancel,
            ));
            assert!(futures_util::poll!(first.as_mut()).is_pending());
            let request = service.state().await.unwrap().permission_request.unwrap();
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":"allow_session"}),
                )
                .await
                .unwrap();

            // Do not poll the first waiter again: accepting the response must
            // already have recorded the session rule, so a policy rebuilt from
            // the recorded rules resolves the next call without asking.
            let next_args = if request_only {
                first_args.clone()
            } else {
                json!({"command":"git commit -m second"})
            };
            let session = service
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .unwrap()
                .permissions
                .rules
                .clone();
            assert_eq!(session.len(), 1);
            let policy =
                permissions::Policy::new(&json!({}), root.path(), &service.shared.home, Vec::new())
                    .unwrap()
                    .with_session(session);
            let gates = policy.gates("bash", &next_args).unwrap();
            assert!(
                gates
                    .iter()
                    .all(|gate| gate.state == permissions::State::Allow),
                "{gates:?}"
            );
            assert!(first.await.is_ok());
            service.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn interrupted_confirmations_do_not_create_session_grants() {
        let root = crate::core::test_support::configured_home();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service
            .call("agent.initialize", json!({"resume":false}))
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let call = ToolCall {
            id: "first".into(),
            name: "bash".into(),
            arguments: String::new(),
        };
        let args = json!({"command":"git commit -m first"});
        let mut first =
            Box::pin(service.authorize(&call, &args, check(false, "git commit -m first"), &cancel));
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        let request = service.state().await.unwrap().permission_request.unwrap();
        drop(first);
        assert!(
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":"allow_session"})
                )
                .await
                .is_err()
        );
        assert!(
            service
                .shared
                .data
                .lock()
                .await
                .as_ref()
                .unwrap()
                .permissions
                .rules
                .is_empty()
        );
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn once_denials_and_exact_request_grants_do_not_approve_other_requests() {
        for (decision, request_only) in [
            ("allow_once", false),
            ("deny", false),
            ("allow_session", true),
        ] {
            let root = crate::core::test_support::configured_home();
            let service = Service::new(root.path().into(), root.path().into()).unwrap();
            service
                .call("agent.initialize", json!({"resume":false}))
                .await
                .unwrap();
            let cancel = CancellationToken::new();
            let call = ToolCall {
                id: "first".into(),
                name: "bash".into(),
                arguments: String::new(),
            };
            let first_args = json!({"command":"git commit -m first"});
            let mut first = Box::pin(service.authorize(
                &call,
                &first_args,
                check(request_only, "git commit -m first"),
                &cancel,
            ));
            assert!(futures_util::poll!(first.as_mut()).is_pending());
            let request = service.state().await.unwrap().permission_request.unwrap();
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":decision}),
                )
                .await
                .unwrap();
            assert_eq!(first.await.is_err(), decision == "deny");

            let next_args = json!({"command":"git commit -m second"});
            let mut next = Box::pin(service.authorize(
                &call,
                &next_args,
                check(request_only, "git commit -m second"),
                &cancel,
            ));
            assert!(futures_util::poll!(next.as_mut()).is_pending());
            let request = service.state().await.unwrap().permission_request.unwrap();
            service
                .call(
                    "permission.respond",
                    json!({"id":request.id,"decision":"deny"}),
                )
                .await
                .unwrap();
            assert!(next.await.is_err());
            service.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn timed_out_confirmation_clears_request_without_granting_rules() {
        let root = crate::core::test_support::configured_home();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service.call("agent.initialize", json!({})).await.unwrap();
        service
            .shared
            .data
            .lock()
            .await
            .as_mut()
            .unwrap()
            .config
            .permission_timeout_ms = 1;
        let cancel = CancellationToken::new();
        let call = ToolCall {
            id: "timeout".into(),
            name: "bash".into(),
            arguments: String::new(),
        };
        let error = service
            .authorize(
                &call,
                &json!({"command":"git commit -m first"}),
                check(false, "git commit -m first"),
                &cancel,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("automatically denied"));
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        assert!(active.permissions.pending.is_none());
        assert!(active.permissions.rules.is_empty());
        drop(data);
        service.close().await.unwrap();
    }
}
