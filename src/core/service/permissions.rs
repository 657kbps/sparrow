//! Tool approval and the session write sandbox.
//!
//! ACP clients answer through a session-scoped channel. The TUI receives
//! in-state permission requests and renders its own dialog. Both paths share
//! one sandbox: ordinary writes and confined shells never prompt, while
//! outside-workspace writes and explicit shell escalation do.
use super::Service;
use crate::core::{
    PermissionDecision, PermissionKind, PermissionPrompt, PermissionRequest, sandbox::Sandbox,
};
use crate::protocol::{PermissionDecision as UiDecision, PermissionRequest as UiPermissionRequest};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Service-wide ACP approval channel. The TUI leaves this empty.
#[derive(Default)]
pub(super) struct PermissionState {
    sender: Mutex<Option<mpsc::UnboundedSender<PermissionPrompt>>>,
}

impl Service {
    pub(crate) fn set_permission_gate(&self, sender: mpsc::UnboundedSender<PermissionPrompt>) {
        *self.permissions.sender.lock().unwrap() = Some(sender);
    }
}

/// Per-session state: the sandbox and at most one outstanding TUI approval.
pub(super) struct SessionPermissions {
    pub(super) sandbox: Arc<Sandbox>,
    pub(super) pending: Option<PendingPermission>,
}

impl SessionPermissions {
    pub(super) fn new(workspace: &Path) -> Result<Self> {
        Ok(Self {
            sandbox: Sandbox::new(workspace)?,
            pending: None,
        })
    }
}

pub(super) struct PendingPermission {
    pub(super) request: UiPermissionRequest,
    reply: oneshot::Sender<UiReply>,
}

struct UiReply {
    decision: UiDecision,
    reason: Option<String>,
}

impl Service {
    /// Drop only the foreground generation's pending prompt. Background or
    /// unrelated workers may have their own asks.
    pub(super) async fn clear_generation_permission(&self) {
        let mut data = self.shared.data.lock().await;
        let Some(active) = data.as_mut() else { return };
        if active
            .permissions
            .pending
            .as_ref()
            .is_some_and(|pending| pending.request.agent_id.is_none())
        {
            active.permissions.pending = None;
        }
    }

    pub(super) async fn authorize_tool(
        &self,
        call_id: &str,
        tool: &str,
        args: &Value,
        target: Option<&Path>,
        escalation: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let kind = permission_kind(tool);
        let (sandbox, full_access) = {
            let data = self.shared.data.lock().await;
            let active = data.as_ref().context("Agent unavailable")?;
            (
                active.permissions.sandbox.clone(),
                active.permissions.sandbox.full_access(),
            )
        };
        if full_access || kind.is_read() {
            return Ok(false);
        }
        let outside = if matches!(kind, PermissionKind::Edit) {
            match target {
                Some(target) => !sandbox.allows_write(target)?,
                None => false,
            }
        } else {
            false
        };
        let need_sandbox_approval = outside || escalation.is_some();

        let sender = self.permissions.sender.lock().unwrap().clone();
        if let Some(sender) = sender {
            let decision = self
                .request_acp(
                    sender, call_id, tool, kind, args, target, escalation, cancel,
                )
                .await?;
            return match decision {
                PermissionDecision::AllowOnce => Ok(need_sandbox_approval),
                PermissionDecision::AllowSession => {
                    self.set_full_access().await?;
                    Ok(true)
                }
                PermissionDecision::Deny => bail!("Permission denied for tool {tool}"),
            };
        }

        // The TUI only asks when the operation actually needs to leave the
        // write fence. Normal shell commands and in-workspace edits run directly.
        if !need_sandbox_approval {
            return Ok(false);
        }
        self.request_ui(tool, args, escalation, cancel).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_acp(
        &self,
        sender: mpsc::UnboundedSender<PermissionPrompt>,
        call_id: &str,
        tool: &str,
        kind: PermissionKind,
        args: &Value,
        target: Option<&Path>,
        escalation: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<PermissionDecision> {
        let (respond, receive) = oneshot::channel();
        let request = PermissionRequest {
            call_id: call_id.to_owned(),
            kind,
            title: format!("{}: {tool}", kind.as_str()),
            input: args.clone(),
            locations: target.into_iter().map(Path::to_path_buf).collect(),
            justification: escalation.map(str::to_owned),
        };
        sender
            .send(PermissionPrompt { request, respond })
            .map_err(|_| anyhow::anyhow!("Permission requester is unavailable"))?;
        tokio::select! {
            _ = cancel.cancelled() => bail!("Permission confirmation cancelled"),
            response = receive => response.context("Permission requester closed without a decision"),
        }
    }

    async fn request_ui(
        &self,
        tool: &str,
        args: &Value,
        escalation: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let _gate = tokio::select! {
            _ = cancel.cancelled() => bail!("Permission confirmation cancelled"),
            guard = self.shared.permission_gate.lock() => guard,
        };
        let id = uuid::Uuid::new_v4().to_string();
        let (send, mut receive) = oneshot::channel();
        let timeout_ms = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            if active.permissions.sandbox.full_access() {
                return Ok(false);
            }
            active.permissions.pending = Some(PendingPermission {
                request: UiPermissionRequest {
                    id: id.clone(),
                    agent_id: None,
                    tool: tool.to_owned(),
                    input: args.to_string(),
                    justification: escalation.map(str::to_owned),
                },
                reply: send,
            });
            self.changed();
            active.config.permission_timeout_ms
        };
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.clear_permission(&id).await;
                bail!("Permission confirmation cancelled");
            }
            reply = &mut receive => reply.context("Permission confirmation interrupted")?,
            _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
                if self.clear_permission(&id).await {
                    bail!("Permission confirmation timed out after {timeout_ms} ms; automatically denied");
                }
                receive.await.context("Permission confirmation interrupted")?
            }
        };
        if response.decision == UiDecision::Deny {
            bail!(
                "Permission denied by user{}",
                response
                    .reason
                    .map(|reason| format!(": {reason}"))
                    .unwrap_or_default()
            );
        }
        Ok(true)
    }

    async fn clear_permission(&self, id: &str) -> bool {
        let mut data = self.shared.data.lock().await;
        if let Some(active) = data.as_mut()
            && active
                .permissions
                .pending
                .as_ref()
                .is_some_and(|pending| pending.request.id == id)
        {
            active.permissions.pending = None;
            self.changed();
            return true;
        }
        false
    }

    pub(super) async fn respond(
        &self,
        id: &str,
        decision: UiDecision,
        reason: Option<String>,
    ) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        ensure!(
            active
                .permissions
                .pending
                .as_ref()
                .is_some_and(|pending| pending.request.id == id),
            "Permission request is no longer active"
        );
        let pending = active.permissions.pending.take().unwrap();
        pending
            .reply
            .send(UiReply {
                decision,
                reason: reason.map(|reason| reason.trim().to_owned()),
            })
            .map_err(|_| anyhow::anyhow!("Permission request is no longer active"))?;
        if decision == UiDecision::AllowSession {
            active.permissions.sandbox.set_full_access(true);
        }
        self.changed();
        Ok(())
    }

    pub(super) async fn toggle_full_access(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        if active.permissions.sandbox.toggle()
            && let Some(pending) = active.permissions.pending.take()
        {
            let _ = pending.reply.send(UiReply {
                decision: UiDecision::AllowOnce,
                reason: None,
            });
        }
        self.changed();
        Ok(())
    }

    async fn set_full_access(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        active.permissions.sandbox.set_full_access(true);
        self.changed();
        Ok(())
    }
}

fn permission_kind(tool: &str) -> PermissionKind {
    match tool {
        "read" | "wait_background" | "view_background" => PermissionKind::Read,
        "web_search" | "web_fetch" => PermissionKind::Search,
        "write" | "edit" => PermissionKind::Edit,
        "bash" => PermissionKind::Execute,
        _ => PermissionKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::configured_home;
    use serde_json::json;
    use std::{path::PathBuf, time::Duration};
    use tokio_util::sync::CancellationToken;

    async fn fixture() -> (tempfile::TempDir, Service) {
        let root = configured_home();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service
            .call("agent.initialize", json!({"resume":false}))
            .await
            .unwrap();
        (root, service)
    }
    fn outside_target() -> PathBuf {
        let directory = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&directory).unwrap();
        directory.join("permission-timeout-test")
    }

    #[tokio::test]
    async fn allow_once_and_allow_session_have_distinct_scope() {
        for (decision, session_wide) in [
            (UiDecision::AllowOnce, false),
            (UiDecision::AllowSession, true),
        ] {
            let (_root, service) = fixture().await;
            let target = outside_target();
            let args = json!({"path":target});
            let cancel = CancellationToken::new();
            let mut approval = Box::pin(service.authorize_tool(
                "call",
                "write",
                &args,
                Some(&target),
                None,
                &cancel,
            ));
            assert!(futures_util::poll!(approval.as_mut()).is_pending());
            let request = service
                .state()
                .await
                .unwrap()
                .permission_request
                .expect("outside write must request approval");
            service.respond(&request.id, decision, None).await.unwrap();
            assert!(approval.await.unwrap());
            assert_eq!(service.state().await.unwrap().full_access, session_wide);
            service.close().await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn permission_timeout_denies_and_clears_the_prompt() {
        let (_root, service) = fixture().await;
        {
            let mut data = service.shared.data.lock().await;
            data.as_mut().unwrap().config.permission_timeout_ms = 10;
        }
        let target = outside_target();
        let args = json!({"path":target});
        let cancel = CancellationToken::new();
        let mut approval =
            Box::pin(service.authorize_tool("call", "write", &args, Some(&target), None, &cancel));
        assert!(futures_util::poll!(approval.as_mut()).is_pending());
        assert!(service.state().await.unwrap().permission_request.is_some());
        tokio::time::advance(Duration::from_millis(11)).await;
        let error = approval.await.unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error:#}");
        assert!(service.state().await.unwrap().permission_request.is_none());
        service.close().await.unwrap();
    }
}
