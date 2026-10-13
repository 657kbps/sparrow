//! Subagent approvals outlive the foreground ACP prompt. Their permission
//! requests use one session-lifetime subscriber rather than the turn stream.
use super::*;
use crate::protocol::PermissionRequest;

#[derive(Default)]
pub(super) struct BackgroundPermissions {
    started: AtomicBool,
    stop: CancellationToken,
}
impl BackgroundPermissions {
    pub(super) fn close(&self) {
        self.stop.cancel();
    }
}

pub(super) fn request_permission(
    service: Service,
    id: &str,
    call_id: String,
    request: PermissionRequest,
    done: CancellationToken,
    cx: &ConnectionTo<Client>,
) -> AcpResult<()> {
    let options = vec![
        PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce),
        PermissionOption::new(
            "allow_session",
            "Allow for this session",
            PermissionOptionKind::AllowAlways,
        ),
        PermissionOption::new("deny", "Reject", PermissionOptionKind::RejectOnce),
    ];
    let background = request.agent_id.is_some();
    let fields = ToolCallUpdateFields::new()
        .title(request.command.clone().unwrap_or(request.tool.clone()))
        .raw_input(serde_json::from_str::<Value>(&request.input).unwrap_or(Value::Null));
    let mut meta = Meta::new();
    meta.insert(
        "sparrow/request".into(),
        serde_json::to_value(&request)
            .map_err(|error| Error::internal_error().data(error.to_string()))?,
    );
    let permission = RequestPermissionRequest::new(
        SessionId::new(id),
        ToolCallUpdate::new(ToolCallId::new(call_id), fields),
        options,
    )
    .meta(meta);
    let connection = cx.clone();
    cx.spawn(async move {
        let response = tokio::select! {
            _ = done.cancelled() => return Ok(()),
            response = connection.send_request(permission).block_task() => response,
        };
        let (decision, reason) = match response {
            Ok(response) => match response.outcome {
                RequestPermissionOutcome::Cancelled if !background => {
                    let _ = service.abort_prompt().await;
                    return Ok(());
                }
                RequestPermissionOutcome::Selected(selected) => {
                    let decision = match selected.option_id.to_string().as_str() {
                        "allow_once" => PermissionDecision::AllowOnce,
                        "allow_session" => PermissionDecision::AllowSession,
                        _ => PermissionDecision::Deny,
                    };
                    let reason = if decision == PermissionDecision::Deny {
                        response
                            .meta
                            .as_ref()
                            .and_then(|meta| meta.get("sparrow/reason"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    } else {
                        None
                    };
                    (
                        decision,
                        reason.filter(|reason| {
                            (1..=4000).contains(&reason.trim().encode_utf16().count())
                        }),
                    )
                }
                _ => (PermissionDecision::Deny, None),
            },
            Err(_) => (PermissionDecision::Deny, None),
        };
        let _ = service
            .execute(Operation::RespondPermission {
                id: request.id,
                decision,
                reason,
            })
            .await;
        Ok(())
    })?;
    Ok(())
}

impl Server {
    pub(super) fn background_permissions(
        &self,
        session: &Session,
        id: &str,
        cx: &ConnectionTo<Client>,
    ) -> AcpResult<()> {
        if session
            .background_permissions
            .started
            .swap(true, Ordering::AcqRel)
        {
            return Ok(());
        }
        let mut changes = session.service.subscribe();
        let service = session.service.clone();
        let updates = session.background_permissions.clone();
        let closing = self.closing.clone();
        let id = id.to_owned();
        let connection = cx.clone();
        cx.spawn(async move {
            let mut last_request = None;
            loop {
                // The core's single approval gate retains an actionable request
                // until replied/cancelled. Unlike the text event queue, this
                // snapshot cannot overflow during a long foreground transcript.
                let pending = tokio::select! {
                    biased;
                    _ = closing.cancelled() => break,
                    _ = updates.stop.cancelled() => break,
                    pending = service.pending_permission() => pending.map_err(domain_error)?,
                };
                if let Some((call_id, request)) = pending
                    && request.agent_id.is_some()
                    && last_request.as_ref() != Some(&request.id)
                {
                    last_request = Some(request.id.clone());
                    let call_id =
                        format!("agent:{}:{call_id}", request.agent_id.as_deref().unwrap());
                    request_permission(
                        service.clone(),
                        &id,
                        call_id,
                        request,
                        updates.stop.clone(),
                        &connection,
                    )?;
                }
                tokio::select! {
                    biased;
                    _ = closing.cancelled() => break,
                    _ = updates.stop.cancelled() => break,
                    changed = changes.changed() => { if changed.is_err() { break; } },
                }
            }
            Ok(())
        })?;
        Ok(())
    }
}
