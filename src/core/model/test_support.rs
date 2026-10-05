use super::*;
use crate::core::compaction;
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
    selection: &Selection,
    provider: &Provider,
) -> Value {
    protocol::prepare(provider, &title_request(user, selection, provider))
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
    let conversation = format!("[User]: {transcript}");
    let prompt = if previous.is_empty() {
        compaction::initial_summary_prompt(&conversation)
    } else {
        compaction::update_summary_prompt(previous, &conversation)
    };
    protocol::prepare(
        provider,
        &summarization_request(
            selection,
            provider,
            compaction::SUMMARY_SYSTEM_PROMPT,
            prompt,
            compaction::summary_max_tokens(16_384, selection.model.max_tokens),
        ),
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
