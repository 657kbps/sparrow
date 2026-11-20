//! Bridge core tool approvals to ACP `session/request_permission` requests.
use super::AcpResult;
use crate::core::{PermissionDecision, PermissionKind, PermissionRequest};
use agent_client_protocol::{
    Client,
    v1::{
        ConnectionTo,
        schema::{
            PermissionOption, PermissionOptionKind, RequestPermissionOutcome,
            RequestPermissionRequest, SessionId, ToolCallId, ToolCallLocation, ToolCallUpdate,
            ToolCallUpdateFields, ToolKind,
        },
    },
};

pub(super) async fn request(
    cx: &ConnectionTo<Client>,
    session_id: &str,
    call_id: String,
    request: PermissionRequest,
) -> AcpResult<PermissionDecision> {
    let title = request
        .justification
        .as_deref()
        .map(|justification| format!("{} — {justification}", request.title))
        .unwrap_or_else(|| request.title.clone());
    let mut fields = ToolCallUpdateFields::new()
        .title(title)
        .kind(tool_kind(request.kind))
        .raw_input(request.input.clone());
    if !request.locations.is_empty() {
        fields = fields.locations(
            request
                .locations
                .iter()
                .cloned()
                .map(ToolCallLocation::new)
                .collect::<Vec<_>>(),
        );
    }
    let request = RequestPermissionRequest::new(
        SessionId::new(session_id),
        ToolCallUpdate::new(ToolCallId::new(call_id), fields),
        vec![
            PermissionOption::new("allow_once", "Allow once", PermissionOptionKind::AllowOnce),
            PermissionOption::new(
                "allow_session",
                "Allow for this session",
                PermissionOptionKind::AllowAlways,
            ),
            PermissionOption::new("deny", "Reject", PermissionOptionKind::RejectOnce),
        ],
    );
    let response = match cx.send_request(request).block_task().await {
        Ok(response) => response,
        Err(_) => return Ok(PermissionDecision::Deny),
    };
    Ok(match response.outcome {
        RequestPermissionOutcome::Selected(selected) => {
            match selected.option_id.to_string().as_str() {
                "allow_once" => PermissionDecision::AllowOnce,
                "allow_session" => PermissionDecision::AllowSession,
                _ => PermissionDecision::Deny,
            }
        }
        _ => PermissionDecision::Deny,
    })
}

fn tool_kind(kind: PermissionKind) -> ToolKind {
    match kind {
        PermissionKind::Read => ToolKind::Read,
        PermissionKind::Search => ToolKind::Search,
        PermissionKind::Edit => ToolKind::Edit,
        PermissionKind::Execute => ToolKind::Execute,
        PermissionKind::Other => ToolKind::Other,
    }
}
