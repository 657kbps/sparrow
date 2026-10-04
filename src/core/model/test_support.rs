use super::*;
use serde_json::Value;

pub(super) fn empty_request() -> CompletionRequest {
    CompletionRequest {
        model: "test".into(),
        inputs: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: 16,
        reasoning: None,
        compat: Default::default(),
        cache_key: None,
        extensions: Default::default(),
    }
}
pub(super) fn encoded_request(
    session: &Session,
    selection: &Selection,
    provider: &Provider,
) -> Value {
    protocol::prepare(provider, &request(session, selection, provider))
        .unwrap()
        .request
        .body
}
pub(super) fn encoded_title_request(
    user: &str,
    assistant: &str,
    selection: &Selection,
    provider: &Provider,
) -> Value {
    protocol::prepare(
        provider,
        &title_request(user, assistant, selection, provider),
    )
    .unwrap()
    .request
    .body
}
pub(super) fn encoded_summary_request(
    previous: &str,
    transcript: &str,
    selection: &Selection,
    provider: &Provider,
) -> Value {
    protocol::prepare(
        provider,
        &summary_request(previous, transcript, selection, provider),
    )
    .unwrap()
    .request
    .body
}
pub(super) fn apply_chat_payload(message: &mut Message, payload: &Value) -> Result<()> {
    for event in chat::ChatDecoder::delta(payload, true)? {
        apply_event(message, &event)?;
    }
    Ok(())
}
