//! Content-level estimates, adapted from Codex commit
//! 31434401fa3cd111866acdc1bba2a73b561f53d5 (OpenAI, Apache-2.0).
//! IDs, signatures and transmission escaping are not plaintext token costs.
use super::*;
use crate::core::provider_registry::Protocol;
use rig_core::message::{AssistantContent, AssistantMessage};

#[cfg(test)]
mod tests;

pub(super) fn image_bytes(image: &types::Image) -> u64 {
    if image.detail == "original" {
        use base64::Engine;
        if let Some((metadata, payload)) = image.url.split_once(',')
            && metadata.starts_with("data:image/")
            && metadata.ends_with(";base64")
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(payload)
            && let Ok(reader) =
                image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()
            && let Ok((width, height)) = reader.into_dimensions()
        {
            return u64::from(width.div_ceil(32))
                .saturating_mul(u64::from(height.div_ceil(32)))
                .min(10_000)
                .saturating_mul(4);
        }
    }
    7373
}

fn native_bytes(state: &ProviderState) -> Option<u64> {
    if state.format_version != 1 || state.items.len() != 1 {
        return None;
    }
    let protocol = Protocol::parse(&state.protocol).ok()?;
    let head: AssistantMessage = serde_json::from_value(state.items[0].clone()).ok()?;
    head.content.iter().try_fold(0u64, |total, part| {
        let bytes = match part {
            AssistantContent::Text(text) => text.text.len() as u64,
            AssistantContent::Reasoning(reasoning) => match protocol {
                Protocol::OpenAiCompletions => reasoning.text.len() as u64,
                Protocol::OpenAiResponses => reasoning
                    .native
                    .as_ref()
                    .and_then(|native| native.item["encrypted_content"].as_str())
                    .map_or(0, |encoded| {
                        (encoded.len() as u64)
                            .saturating_mul(3)
                            .div_euclid(4)
                            .saturating_sub(650)
                    }),
                Protocol::AnthropicMessages => {
                    if reasoning.redacted {
                        reasoning
                            .native
                            .as_ref()
                            .and_then(|native| native.item["data"].as_str())
                            .map_or(0, |encoded| {
                                (encoded.len() as u64).saturating_mul(3).div_euclid(4)
                            })
                    } else {
                        reasoning.text.len() as u64
                    }
                }
            },
            AssistantContent::ToolCall(call) => (call.function.name.as_str().len() as u64)
                .saturating_add(
                    serde_json::to_string(&call.function.arguments)
                        .expect("Serializable arguments")
                        .len() as u64,
                ),
            AssistantContent::Opaque(item) if !item.replay => 0,
            _ => return None,
        };
        Some(total.saturating_add(bytes))
    })
}

pub(super) fn input_bytes(input: &Input, origin: &super::super::compaction::Source) -> Option<u64> {
    let bytes = match input {
        Input::Instructions { text, .. } => text.len() as u64,
        Input::User(parts) => parts.iter().fold(0u64, |bytes, part| {
            bytes.saturating_add(match part {
                Content::Text(text) => text.len() as u64,
                Content::Image(image) => image_bytes(image),
                Content::Audio(audio) => audio.data.len() as u64,
                Content::Document(document) => document.data.len() as u64,
            })
        }),
        Input::Assistant {
            text,
            reasoning,
            calls,
            state,
        } => {
            if let Some(state) = state
                && state.protocol == origin.protocol
                && state.model == origin.model
                && state.source == origin.fingerprint
            {
                return native_bytes(state);
            }
            // Chat Completions replays reasoning_content, and Anthropic Messages
            // replays unredacted reasoning as text when native state is absent;
            // Responses reasoning does not replay without its native ciphertext.
            let reasoning_bytes = match Protocol::parse(&origin.protocol).ok() {
                Some(Protocol::OpenAiCompletions | Protocol::AnthropicMessages) => {
                    reasoning.len() as u64
                }
                Some(Protocol::OpenAiResponses) | None => 0,
            };
            calls.iter().fold(
                (text.len() as u64).saturating_add(reasoning_bytes),
                |bytes, call| {
                    bytes
                        .saturating_add(call.name.len() as u64)
                        .saturating_add(call.arguments.len() as u64)
                },
            )
        }
        Input::ToolResult {
            text,
            structured,
            images,
            ..
        } => {
            let bytes = (text.len() as u64).saturating_add(
                structured
                    .as_ref()
                    .map_or(0, |value| value.to_string().len() as u64),
            );
            images.iter().fold(bytes, |bytes, image| {
                bytes.saturating_add(image_bytes(image))
            })
        }
    };
    Some(bytes)
}

pub(super) fn request_tokens(
    request: &CompletionRequest,
    origin: &super::super::compaction::Source,
) -> Option<u64> {
    // Rig uses the last system context and the final tool catalog. Historical
    // replacement instructions and their UI copies are not charged twice.
    let instructions = request
        .inputs
        .iter()
        .rev()
        .find(|input| matches!(input, Input::Instructions { text, .. } if !text.is_empty()));
    let mut bytes = instructions.map_or(Some(0), |input| input_bytes(input, origin))?;
    for input in &request.inputs {
        if !matches!(input, Input::Instructions { .. }) {
            bytes = bytes.saturating_add(input_bytes(input, origin)?);
        }
    }
    for tool in request.current_tools() {
        bytes = bytes
            .saturating_add(tool.name.len() as u64)
            .saturating_add(tool.description.len() as u64)
            .saturating_add(tool.parameters.to_string().len() as u64);
    }
    Some(bytes.div_ceil(4))
}
