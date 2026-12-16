//! Tool approval and the session write sandbox.
//!
//! ACP clients answer through a session-scoped channel. The TUI receives
//! in-state permission requests and renders its own dialog. Both paths share
//! one sandbox: confined shells never prompt, while explicit escalation does.
use super::Service;
use crate::core::{
    PermissionDecision, PermissionKind, PermissionMode, PermissionPrompt, PermissionRequest,
    RuntimeContextSource, RuntimeContextUpdate, runtime_notice, sandbox::Sandbox, session::Session,
};
use crate::protocol::{PermissionDecision as UiDecision, PermissionRequest as UiPermissionRequest};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Service-wide ACP approval channel. The TUI leaves this empty.
#[derive(Default)]
pub(super) struct PermissionState {
    sender: Mutex<Option<mpsc::UnboundedSender<PermissionPrompt>>>,
    gate_reads: AtomicBool,
}

impl Service {
    pub(crate) fn set_permission_gate(&self, sender: mpsc::UnboundedSender<PermissionPrompt>) {
        *self
            .permissions
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(sender);
    }

    async fn prepare_tool_authorization(&self) -> Result<(Arc<Sandbox>, PermissionMode)> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let changed = active.sync_runtime_context();
        let snapshot = (active.permissions.sandbox.clone(), active.permissions.mode);
        drop(data);
        if changed {
            self.changed();
        }
        Ok(snapshot)
    }

    async fn complete_tool_authorization(
        &self,
        tool: &str,
        kind: PermissionKind,
        decision: PermissionDecision,
        need_sandbox_approval: bool,
    ) -> Result<bool> {
        let (elevated, settings_updated, state_changed) = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            let mut state_changed = active.sync_runtime_context();
            match decision {
                PermissionDecision::AllowOnce => (need_sandbox_approval, false, state_changed),
                PermissionDecision::AllowSession => {
                    let grant = apply_session_approval(&mut active.permissions, kind);
                    if grant.full_access {
                        state_changed |= active.sync_runtime_context();
                    }
                    (grant.elevated, grant.full_access, state_changed)
                }
                PermissionDecision::Deny => {
                    drop(data);
                    if state_changed {
                        self.changed();
                    }
                    bail!("Permission denied for tool {tool}");
                }
            }
        };
        if settings_updated {
            self.settings_changed();
        } else if state_changed {
            self.changed();
        }
        Ok(elevated)
    }

    pub(crate) fn set_gate_reads(&self, enabled: bool) {
        self.permissions
            .gate_reads
            .store(enabled, Ordering::Release);
    }
}

/// Apply "allow for this session" to a call the user approved.
///
/// A read grants nothing: reads are only gated when a client opts in, and
/// approving one must never lift the write fence. Anything else is an explicit
/// escalation, which lifts the sandbox for the rest of the session.
fn apply_session_approval(
    permissions: &mut SessionPermissions,
    kind: PermissionKind,
) -> SessionGrant {
    if kind.is_read() {
        return SessionGrant::default();
    }
    permissions.mode = PermissionMode::FullAccess;
    permissions.sandbox.set_full_access(true);
    SessionGrant {
        elevated: true,
        full_access: true,
    }
}

#[derive(Default)]
struct SessionGrant {
    elevated: bool,
    full_access: bool,
}

/// Per-session state: the sandbox, permission mode, and at most one outstanding TUI approval.
pub(super) struct SessionPermissions {
    pub(super) sandbox: Arc<Sandbox>,
    pub(super) mode: PermissionMode,
    pub(super) pending: Option<PendingPermission>,
}

impl SessionPermissions {
    pub(super) fn new(workspace: &Path, writable_roots: &[PathBuf]) -> Result<Self> {
        Ok(Self {
            sandbox: Sandbox::with_writable_roots(workspace, writable_roots)?,
            mode: PermissionMode::WorkspaceWrite,
            pending: None,
        })
    }
    pub(super) fn runtime_context_updates(&self, session: &Session) -> Vec<RuntimeContextUpdate> {
        vec![self.mode_update(session), self.sandbox_update(session)]
    }
    fn mode_update(&self, session: &Session) -> RuntimeContextUpdate {
        let source = RuntimeContextSource::PermissionMode;
        let previous = session
            .last_committed_runtime_context_value(source, session.messages.len())
            .and_then(PermissionMode::parse);
        let has_user = session
            .messages
            .iter()
            .any(|message| message.role == "user");
        RuntimeContextUpdate::state(
            source,
            self.mode.as_str(),
            if has_user {
                self.mode.context_notice(previous)
            } else {
                self.mode.notice()
            },
        )
    }
    /// Announce the session's private temporary directory. Its path is the only
    /// scratch location a confined command may write, so the model never has to
    /// guess one or fall back to the shared OS temp. Replacing the sandbox creates
    /// a different directory, and the changed value appends a notice at the next
    /// boundary.
    fn sandbox_update(&self, session: &Session) -> RuntimeContextUpdate {
        let path = self.sandbox.temp_path();
        let value = path.to_string_lossy().into_owned();
        let previous = session
            .last_committed_runtime_context_value(
                RuntimeContextSource::Sandbox,
                session.messages.len(),
            )
            .filter(|previous| *previous != value.as_str());
        let directory = match previous {
            Some(previous) => format!(
                "Session temporary directory changed from {previous} to {}. Files under the old directory are gone.",
                path.display()
            ),
            None => format!("Session temporary directory: {}.", path.display()),
        };
        RuntimeContextUpdate::state(
            RuntimeContextSource::Sandbox,
            value,
            runtime_notice(
                "sandbox",
                format!(
                    "{directory} It is exported as TMPDIR, TMP and TEMP for the bash tool; put scratch files there instead of /tmp. It is removed when the session ends."
                ),
            ),
        )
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
        escalation: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let kind = permission_kind(tool);
        let (sandbox, mode) = self.prepare_tool_authorization().await?;
        if mode == PermissionMode::FullAccess || sandbox.full_access() {
            return Ok(false);
        }
        let gate_reads = self.permissions.gate_reads.load(Ordering::Acquire);
        if kind.is_read() && !gate_reads {
            return Ok(false);
        }
        let need_sandbox_approval = escalation.is_some();
        // One policy for both transports: only a call that asks for escalation,
        // or is a read the client chose to gate, leaves Sparrow. Confined shells
        // run directly, so `sandbox.writableRoots` keeps its meaning instead of
        // being re-judged by a client that cannot see it. MCP tools are not
        // fenced at all and are not gated here on either transport.
        let ask_client = kind.is_read() || need_sandbox_approval;

        let sender = self
            .permissions
            .sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if ask_client && let Some(sender) = sender {
            let decision = self
                .request_acp(sender, call_id, tool, kind, args, escalation, cancel)
                .await?;
            return self
                .complete_tool_authorization(tool, kind, decision, need_sandbox_approval)
                .await;
        }

        // The TUI only asks when the operation actually needs to leave the
        // write fence. Normal shell commands run directly.
        if kind.is_read() || !need_sandbox_approval {
            return Ok(false);
        }
        let approved = self.request_ui(tool, args, escalation, cancel).await?;
        if !approved {
            return Ok(false);
        }
        self.complete_tool_authorization(tool, kind, PermissionDecision::AllowOnce, true)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_acp(
        &self,
        sender: mpsc::UnboundedSender<PermissionPrompt>,
        call_id: &str,
        tool: &str,
        kind: PermissionKind,
        args: &Value,
        escalation: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<PermissionDecision> {
        let (respond, receive) = oneshot::channel();
        let request = PermissionRequest {
            call_id: call_id.to_owned(),
            kind,
            title: format!("{}: {tool}", kind.as_str()),
            input: args.clone(),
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
        let allow_session = decision == UiDecision::AllowSession;
        let mut settings_updated = false;
        if allow_session {
            let grant = apply_session_approval(
                &mut active.permissions,
                permission_kind(&pending.request.tool),
            );
            if grant.full_access {
                active.sync_runtime_context();
                settings_updated = true;
            }
        }
        pending
            .reply
            .send(UiReply {
                decision,
                reason: reason.map(|reason| reason.trim().to_owned()),
            })
            .map_err(|_| anyhow::anyhow!("Permission request is no longer active"))?;
        drop(data);
        if settings_updated {
            self.settings_changed();
        } else {
            self.changed();
        }
        Ok(())
    }

    pub(super) async fn toggle_full_access(&self) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        let full_access = !active.permissions.sandbox.full_access();
        let mode = if full_access {
            PermissionMode::FullAccess
        } else {
            PermissionMode::WorkspaceWrite
        };
        active.permissions.mode = mode;
        active
            .permissions
            .sandbox
            .set_full_access(mode == PermissionMode::FullAccess);
        let had_pending = active.permissions.pending.is_some();
        if full_access && let Some(pending) = active.permissions.pending.take() {
            let _ = pending.reply.send(UiReply {
                decision: UiDecision::AllowOnce,
                reason: None,
            });
        }
        // A pending TUI prompt proves the tool-call group is already persisted,
        // so appending the notice here cannot split assistant calls from results.
        if !active.busy || had_pending {
            active.sync_runtime_context();
        }
        drop(data);
        self.settings_changed();
        Ok(())
    }

    pub(super) async fn set_permission_mode(&self, mode: PermissionMode) -> Result<()> {
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Initialize the agent first")?;
        active.permissions.mode = mode;
        active
            .permissions
            .sandbox
            .set_full_access(mode == PermissionMode::FullAccess);
        let had_pending = active.permissions.pending.is_some();
        if let Some(pending) = active.permissions.pending.take() {
            // Full access supersedes an outstanding TUI ask: the operation was
            // waiting for permission to leave the sandbox, which the new mode
            // already grants. Approve it once instead of leaving a stale dialog.
            match mode {
                PermissionMode::FullAccess => {
                    let _ = pending.reply.send(UiReply {
                        decision: UiDecision::AllowOnce,
                        reason: None,
                    });
                }
                PermissionMode::WorkspaceWrite => {
                    active.permissions.pending = Some(pending);
                }
            }
        }
        // Outside a tool-call group, insert immediately. During model streaming
        // the next tool authorization, model call, or generation completion
        // persists the notice at a protocol-safe boundary.
        if !active.busy || had_pending {
            active.sync_runtime_context();
        }
        drop(data);
        self.settings_changed();
        Ok(())
    }
}

fn permission_kind(tool: &str) -> PermissionKind {
    match tool {
        "web_search" | "web_fetch" => PermissionKind::Search,
        "bash" => PermissionKind::Execute,
        _ => PermissionKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{RuntimeContextNotice, session::Message, test_support::configured_home};
    use serde_json::json;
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

    #[tokio::test]
    async fn allow_once_and_allow_session_have_distinct_scope() {
        for (decision, full_access) in [
            (UiDecision::AllowOnce, false),
            (UiDecision::AllowSession, true),
        ] {
            let (_root, service) = fixture().await;
            let args = json!({"command":"true"});
            let cancel = CancellationToken::new();
            let mut approval = Box::pin(service.authorize_tool(
                "call",
                "bash",
                &args,
                Some("need an unconfined shell"),
                &cancel,
            ));
            assert!(futures_util::poll!(approval.as_mut()).is_pending());
            let request = service
                .state()
                .await
                .unwrap()
                .permission_request
                .expect("escalation must request approval");
            service.respond(&request.id, decision, None).await.unwrap();
            assert!(approval.await.unwrap());
            assert_eq!(service.state().await.unwrap().full_access, full_access);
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
        let args = json!({"command":"true"});
        let cancel = CancellationToken::new();
        let mut approval = Box::pin(service.authorize_tool(
            "call",
            "bash",
            &args,
            Some("need an unconfined shell"),
            &cancel,
        ));
        assert!(futures_util::poll!(approval.as_mut()).is_pending());
        assert!(service.state().await.unwrap().permission_request.is_some());
        tokio::time::advance(Duration::from_millis(11)).await;
        let error = approval.await.unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error:#}");
        assert!(service.state().await.unwrap().permission_request.is_none());
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn permission_mode_controls_full_access_and_read_gating() {
        let (_root, service) = fixture().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        service.set_permission_gate(tx);
        let cancel = CancellationToken::new();
        let search_args = json!({"query":"rust"});

        assert!(
            !service
                .authorize_tool("c1", "web_search", &search_args, None, &cancel)
                .await
                .unwrap()
        );
        assert!(rx.try_recv().is_err());

        service.set_gate_reads(true);
        let gate = tokio::spawn({
            let service = service.clone();
            let cancel = cancel.clone();
            let args = search_args.clone();
            async move {
                service
                    .authorize_tool("c2", "web_search", &args, None, &cancel)
                    .await
            }
        });
        let prompt = rx.recv().await.unwrap();
        assert_eq!(prompt.request.kind, PermissionKind::Search);
        prompt
            .respond
            .send(PermissionDecision::AllowSession)
            .unwrap();
        // AllowSession on a gated read must never lift the write fence.
        assert!(!gate.await.unwrap().unwrap());
        assert!(!service.state().await.unwrap().full_access);

        service
            .set_permission_mode(PermissionMode::FullAccess)
            .await
            .unwrap();
        assert!(service.state().await.unwrap().full_access);
        assert!(
            !service
                .authorize_tool(
                    "c3",
                    "bash",
                    &json!({"command":"true"}),
                    Some("need an unconfined shell"),
                    &cancel,
                )
                .await
                .unwrap()
        );
        // Must consume no permission request when full_access is active.
        assert!(rx.try_recv().is_err());

        service
            .set_permission_mode(PermissionMode::WorkspaceWrite)
            .await
            .unwrap();
        assert!(!service.state().await.unwrap().full_access);
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn acp_gate_skips_confined_shells_and_mcp() {
        let (_root, service) = fixture().await;
        let (tx, mut requests) = mpsc::unbounded_channel();
        service.set_permission_gate(tx);

        async fn runs_directly(service: &Service, tool: &str, args: &Value) {
            let cancel = CancellationToken::new();
            let mut approval = Box::pin(service.authorize_tool("call", tool, args, None, &cancel));
            assert!(
                matches!(
                    futures_util::poll!(approval.as_mut()),
                    std::task::Poll::Ready(Ok(false))
                ),
                "{tool} must resolve without asking the client"
            );
        }

        let bash_args = json!({"command": "true"});
        runs_directly(&service, "bash", &bash_args).await;
        // MCP tools reach the coordinator under their model-facing name and have
        // no sandbox verdict, so they follow the same rule as the terminal UI.
        let mcp_args = json!({"args": {}});
        runs_directly(&service, "filesystem__write_file", &mcp_args).await;

        assert!(
            requests.try_recv().is_err(),
            "a confined call must not reach the client"
        );
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn acp_gate_requests_permission_for_an_escalated_shell() {
        let (_root, service) = fixture().await;
        let (tx, mut requests) = mpsc::unbounded_channel();
        service.set_permission_gate(tx);
        let args = json!({"command": "true"});
        let cancel = CancellationToken::new();
        let mut approval = Box::pin(service.authorize_tool(
            "call",
            "bash",
            &args,
            Some("need an unconfined shell"),
            &cancel,
        ));
        assert!(futures_util::poll!(approval.as_mut()).is_pending());
        let prompt = requests.recv().await.unwrap();
        assert_eq!(prompt.request.kind, PermissionKind::Execute);
        prompt.respond.send(PermissionDecision::AllowOnce).unwrap();
        assert!(approval.await.unwrap());
        assert!(!service.state().await.unwrap().full_access);
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn acp_allow_session_on_an_escalated_shell_grants_full_access() {
        let (_root, service) = fixture().await;
        let (tx, mut requests) = mpsc::unbounded_channel();
        service.set_permission_gate(tx);
        let cancel = CancellationToken::new();
        let args = json!({"command":"true"});
        let mut approval = Box::pin(service.authorize_tool(
            "call",
            "bash",
            &args,
            Some("need an unconfined shell"),
            &cancel,
        ));
        assert!(futures_util::poll!(approval.as_mut()).is_pending());
        let prompt = requests.recv().await.unwrap();
        assert_eq!(prompt.request.kind, PermissionKind::Execute);
        prompt
            .respond
            .send(PermissionDecision::AllowSession)
            .unwrap();
        assert!(approval.await.unwrap());
        assert!(service.state().await.unwrap().full_access);
        // The session-wide lift must reach the model as a runtime notice, not
        // only as a UI state change.
        {
            let data = service.shared.data.lock().await;
            let notices = notices_of(
                &data.as_ref().unwrap().session,
                RuntimeContextSource::PermissionMode,
            );
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].value, "full_access");
        }
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn gated_read_allow_session_never_lifts_the_write_fence() {
        let (_root, service) = fixture().await;
        let (tx, mut requests) = mpsc::unbounded_channel();
        service.set_permission_gate(tx);
        service.set_gate_reads(true);
        let cancel = CancellationToken::new();

        let search_args = json!({"query":"rust"});
        let mut gate =
            Box::pin(service.authorize_tool("c1", "web_search", &search_args, None, &cancel));
        assert!(futures_util::poll!(gate.as_mut()).is_pending());
        let prompt = requests.recv().await.unwrap();
        assert_eq!(prompt.request.kind, PermissionKind::Search);
        prompt
            .respond
            .send(PermissionDecision::AllowSession)
            .unwrap();
        assert!(!gate.await.unwrap());
        assert!(!service.state().await.unwrap().full_access);

        let args = json!({"command":"true"});
        let mut approval = Box::pin(service.authorize_tool(
            "c2",
            "bash",
            &args,
            Some("need an unconfined shell"),
            &cancel,
        ));
        assert!(
            futures_util::poll!(approval.as_mut()).is_pending(),
            "the escalated shell must still ask after a read grant"
        );
        let prompt = requests.recv().await.unwrap();
        assert_eq!(prompt.request.kind, PermissionKind::Execute);
        prompt.respond.send(PermissionDecision::AllowOnce).unwrap();
        assert!(approval.await.unwrap());
        assert!(!service.state().await.unwrap().full_access);

        service.close().await.unwrap();
    }

    fn notices_of(session: &Session, source: RuntimeContextSource) -> Vec<RuntimeContextNotice> {
        session
            .runtime_context
            .iter()
            .filter(|notice| notice.source == source)
            .cloned()
            .collect()
    }

    #[tokio::test]
    async fn permission_notices_track_the_initial_mode_and_later_changes() {
        let (_root, service) = fixture().await;
        let notices = {
            let data = service.shared.data.lock().await;
            notices_of(
                &data.as_ref().unwrap().session,
                RuntimeContextSource::PermissionMode,
            )
        };
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].at, 0);
        assert_eq!(notices[0].value, "workspace_write");
        assert!(
            notices[0]
                .text
                .contains("Active permission mode: `workspace_write`")
        );

        // Before the first user message, a change updates the initial notice.
        service
            .set_permission_mode(PermissionMode::FullAccess)
            .await
            .unwrap();
        let notices = {
            let data = service.shared.data.lock().await;
            notices_of(
                &data.as_ref().unwrap().session,
                RuntimeContextSource::PermissionMode,
            )
        };
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].value, "full_access");

        {
            let mut data = service.shared.data.lock().await;
            data.as_mut()
                .unwrap()
                .session
                .messages
                .push(Message::user("hello".into()));
        }
        service
            .set_permission_mode(PermissionMode::WorkspaceWrite)
            .await
            .unwrap();
        let notices = {
            let data = service.shared.data.lock().await;
            notices_of(
                &data.as_ref().unwrap().session,
                RuntimeContextSource::PermissionMode,
            )
        };
        assert_eq!(notices.len(), 2);
        assert_eq!(notices[1].at, 1);
        assert_eq!(notices[1].value, "workspace_write");
        assert!(
            notices[1]
                .text
                .contains("changed from `full_access` to `workspace_write`")
        );
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn the_temporary_directory_is_announced_once_and_a_replacement_is_appended() {
        let (_root, service) = fixture().await;
        let (notices, previous) = {
            let data = service.shared.data.lock().await;
            let active = data.as_ref().unwrap();
            let notices = notices_of(&active.session, RuntimeContextSource::Sandbox);
            (
                notices,
                active.permissions.sandbox.temp_path().to_path_buf(),
            )
        };
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].at, 0);
        assert_eq!(notices[0].value, previous.to_string_lossy());
        assert!(notices[0].text.contains(&format!(
            "Session temporary directory: {}",
            previous.display()
        )));
        assert!(notices[0].text.contains("TMPDIR, TMP and TEMP"));

        // An unchanged directory creates no new notice on later boundaries.
        service.sync_runtime_context().await.unwrap();
        {
            let data = service.shared.data.lock().await;
            assert_eq!(
                notices_of(
                    &data.as_ref().unwrap().session,
                    RuntimeContextSource::Sandbox
                )
                .len(),
                1
            );
        }

        // A replacement sandbox owns a different directory; the change is
        // appended at the next message boundary instead of rewriting history.
        let replacement = {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            active.permissions.sandbox =
                Sandbox::with_writable_roots(Path::new(&active.session.cwd), &[]).unwrap();
            let replacement = active.permissions.sandbox.temp_path().to_path_buf();
            active.session.messages.push(Message::user("hello".into()));
            active.sync_runtime_context();
            replacement
        };
        assert_ne!(previous, replacement);
        {
            let data = service.shared.data.lock().await;
            let notices = notices_of(
                &data.as_ref().unwrap().session,
                RuntimeContextSource::Sandbox,
            );
            assert_eq!(notices.len(), 2);
            assert_eq!(notices[1].at, 1);
            assert_eq!(notices[1].value, replacement.to_string_lossy());
            assert!(notices[1].text.contains(&format!(
                "changed from {} to {}",
                previous.display(),
                replacement.display()
            )));
        }
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_tool_call_records_a_mode_change_observed_during_generation() {
        let (_root, service) = fixture().await;
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            active.session.messages.push(Message::user("hello".into()));
            active.busy = true;
        }
        service
            .set_permission_mode(PermissionMode::FullAccess)
            .await
            .unwrap();
        {
            let data = service.shared.data.lock().await;
            let active = data.as_ref().unwrap();
            assert_eq!(
                notices_of(&active.session, RuntimeContextSource::PermissionMode).len(),
                1
            );
            assert_eq!(
                active
                    .session
                    .last_runtime_context_value(RuntimeContextSource::PermissionMode),
                Some("workspace_write")
            );
        }
        let cancel = CancellationToken::new();
        assert!(
            !service
                .authorize_tool(
                    "c1",
                    "bash",
                    &json!({"command":"true"}),
                    Some("need an unconfined shell"),
                    &cancel,
                )
                .await
                .unwrap()
        );
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            let notices = notices_of(&active.session, RuntimeContextSource::PermissionMode);
            assert_eq!(notices.len(), 2);
            let notice = notices.last().unwrap();
            assert_eq!(notice.at, active.session.messages.len());
            assert_eq!(notice.value, "full_access");
            assert!(
                notice
                    .text
                    .contains("changed from `workspace_write` to `full_access`")
            );
            active.busy = false;
        }
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn full_access_releases_a_pending_tui_request() {
        let (_root, service) = fixture().await;
        let args = json!({"command":"true"});
        let cancel = CancellationToken::new();
        let mut approval = Box::pin(service.authorize_tool(
            "call",
            "bash",
            &args,
            Some("need an unconfined shell"),
            &cancel,
        ));
        assert!(futures_util::poll!(approval.as_mut()).is_pending());
        assert!(service.state().await.unwrap().permission_request.is_some());
        service
            .set_permission_mode(PermissionMode::FullAccess)
            .await
            .unwrap();
        assert!(approval.await.unwrap());
        assert!(service.state().await.unwrap().full_access);
        {
            let data = service.shared.data.lock().await;
            assert_eq!(
                data.as_ref()
                    .unwrap()
                    .session
                    .last_runtime_context_value(RuntimeContextSource::PermissionMode),
                Some("full_access")
            );
        }
        service.close().await.unwrap();
    }
}
