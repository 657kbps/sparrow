//! One-call escalation approvals and a live session Full Access switch.
use super::Service;
use crate::{
    core::{sandbox::Sandbox, session::ToolCall},
    protocol::{PermissionDecision, PermissionRequest},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub(super) struct PermissionState {
    pub(super) pending: Option<PendingPermission>,
    pub(super) sandbox: Arc<Sandbox>,
}
impl PermissionState {
    pub(super) fn new(workspace: &Path) -> Result<Self> {
        Ok(Self {
            pending: None,
            sandbox: Sandbox::new(workspace)?,
        })
    }
}
struct PermissionReply {
    decision: PermissionDecision,
    reason: Option<String>,
}
pub(super) struct PendingPermission {
    pub(super) request: PermissionRequest,
    call_id: String,
    reply: oneshot::Sender<PermissionReply>,
}
impl Service {
    /// A dropped authorization future cannot run its cancellation branch.
    /// Clear only this generation's approval, preserving other workers' asks.
    pub(super) async fn clear_generation_permission(&self) {
        let id = {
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
            active.session.id.clone()
        };
        if let Some(parent) = self
            .shared
            .permission_parent
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            let mut data = parent.data.lock().await;
            if let Some(active) = data.as_mut()
                && active
                    .permissions
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.request.agent_id.as_deref() == Some(&id))
            {
                active.permissions.pending = None;
            }
        }
    }

    pub(crate) async fn pending_permission(&self) -> Result<Option<(String, PermissionRequest)>> {
        let data = self.shared.data.lock().await;
        let active = data.as_ref().context("Initialize the agent first")?;
        Ok(active
            .permissions
            .pending
            .as_ref()
            .map(|pending| (pending.call_id.clone(), pending.request.clone())))
    }
    pub(super) async fn authorize(
        &self,
        call: &ToolCall,
        args: &Value,
        justification: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<bool> {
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
                .authorize_for(call, args, justification, cancel, Some(id))
                .await;
        }
        self.authorize_for(call, args, justification, cancel, None)
            .await
    }
    async fn authorize_for(
        &self,
        call: &ToolCall,
        args: &Value,
        justification: Option<String>,
        cancel: &CancellationToken,
        agent_id: Option<String>,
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
            // A preceding queued approval or Ctrl+Y may already have enabled it.
            if active.permissions.sandbox.full_access() {
                return Ok(false);
            }
            active.permissions.pending = Some(PendingPermission {
                call_id: call.id.clone(),
                request: PermissionRequest {
                    id: id.clone(),
                    agent_id,
                    tool: call.name.clone(),
                    input: args.to_string(),
                    justification,
                },
                reply: send,
            });
            self.emit(crate::core::Event::Permission {
                call_id: call.id.clone(),
                request: active.permissions.pending.as_ref().unwrap().request.clone(),
            });
            self.changed();
            active.config.permission_timeout_ms
        };
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.clear_permission(&id).await;
                bail!("Permission confirmation cancelled")
            },
            reply = &mut receive => reply.context("Permission confirmation interrupted")?,
            _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
                if self.clear_permission(&id).await {
                    bail!("Permission confirmation timed out after {timeout_ms} ms; automatically denied");
                }
                // A reply that won the data lock before the deadline wins.
                receive.await.context("Permission confirmation interrupted")?
            },
        };
        if response.decision == PermissionDecision::Deny {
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
                .is_some_and(|pending| pending.request.id == id),
            "Permission request is no longer active"
        );
        let pending = active.permissions.pending.take().unwrap();
        pending
            .reply
            .send(PermissionReply {
                decision,
                reason: reason.map(|reason| reason.trim().to_owned()),
            })
            .map_err(|_| anyhow::anyhow!("Permission request is no longer active"))?;
        if decision == PermissionDecision::AllowSession {
            active.permissions.sandbox.set_full_access(true);
        }
        self.changed();
        Ok(())
    }
    pub(super) async fn toggle_full_access(&self) -> Result<()> {
        ensure!(
            self.shared.permission_parent.is_none(),
            "Subagents cannot toggle Full Access"
        );
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        if active.permissions.sandbox.toggle()
            && let Some(pending) = active.permissions.pending.take()
        {
            // Enabling Full Access is also consent to the displayed operation.
            let _ = pending.reply.send(PermissionReply {
                decision: PermissionDecision::AllowOnce,
                reason: None,
            });
        }
        self.changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    async fn fixture() -> (tempfile::TempDir, Service) {
        let root = crate::core::test_support::configured_home();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service
            .call("agent.initialize", json!({"resume":false}))
            .await
            .unwrap();
        (root, service)
    }
    #[tokio::test]
    async fn once_grants_do_not_enable_full_access_but_session_grants_do() {
        for decision in [
            PermissionDecision::AllowOnce,
            PermissionDecision::AllowSession,
            PermissionDecision::Deny,
        ] {
            let (_root, service) = fixture().await;
            let cancel = CancellationToken::new();
            let call = ToolCall {
                id: "write".into(),
                name: "write".into(),
                arguments: "{}".into(),
            };
            let args = json!({"path":"outside"});
            let mut approval =
                Box::pin(service.authorize(&call, &args, Some("Needed".into()), &cancel));
            assert!(futures_util::poll!(approval.as_mut()).is_pending());
            let request = service.state().await.unwrap().permission_request.unwrap();
            service.respond(&request.id, decision, None).await.unwrap();
            assert_eq!(approval.await.is_ok(), decision != PermissionDecision::Deny);
            assert_eq!(
                service.state().await.unwrap().full_access,
                decision == PermissionDecision::AllowSession
            );
            service.close().await.unwrap();
        }
    }
    #[tokio::test]
    async fn toggle_approves_pending_and_new_session_resets_access() {
        let (_root, service) = fixture().await;
        let cancel = CancellationToken::new();
        let call = ToolCall {
            id: "shell".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let args = json!({"command":"echo hi"});
        let mut approval = Box::pin(service.authorize(&call, &args, None, &cancel));
        assert!(futures_util::poll!(approval.as_mut()).is_pending());
        service.toggle_full_access().await.unwrap();
        approval.await.unwrap();
        assert!(service.state().await.unwrap().full_access);
        service.call("session.new", json!({})).await.unwrap();
        assert!(!service.state().await.unwrap().full_access);
        service.close().await.unwrap();
    }
}
