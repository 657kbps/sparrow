//! Content-level estimates, adapted from Codex commit
//! 31434401fa3cd111866acdc1bba2a73b561f53d5 (OpenAI, Apache-2.0).
//! IDs, signatures and transmission escaping are not plaintext token costs.
use super::*;
use rig_core::message::{AssistantContent, AssistantMessage};

#[cfg(test)]
#[path = "context_usage_test.rs"]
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
    let head: AssistantMessage = serde_json::from_value(state.items[0].clone()).ok()?;
    head.content.iter().try_fold(0u64, |total, part| {
        let bytes = match part {
            AssistantContent::Text(text) => text.text.len() as u64,
            AssistantContent::Reasoning(reasoning) if state.protocol == "openai-completions" => {
                reasoning.text.len() as u64
            }
            AssistantContent::Reasoning(reasoning) => reasoning
                .native
                .as_ref()
                .and_then(|native| native.item["encrypted_content"].as_str())
                .map_or(0, |encoded| {
                    (encoded.len() as u64)
                        .saturating_mul(3)
                        .div_euclid(4)
                        .saturating_sub(650)
                }),
            AssistantContent::ToolCall(call) => (call.function.name.as_str().len() as u64)
                .saturating_add(
                    serde_json::to_string(&call.function.arguments)
                        .expect("Serializable arguments")
                        .len() as u64,
                ),
            AssistantContent::Opaque(item) if !item.replay => 0,
            AssistantContent::Opaque(item) if item.kind() == Some("compaction") => {
                (item.item["encrypted_content"].as_str()?.len() as u64).div_ceil(3)
            }
            _ => return None,
        };
        Some(total.saturating_add(bytes))
    })
}

pub(super) fn input_bytes(input: &Input, origin: &super::super::compaction::Source) -> Option<u64> {
    let bytes = match input {
        Input::CompactionTrigger => 0,
        Input::Instructions { text, .. } => text.len() as u64,
        Input::User(parts) => parts.iter().fold(0u64, |bytes, part| {
            bytes.saturating_add(match part {
                Content::Text(text) => text.len() as u64,
                Content::Image(image) => image_bytes(image),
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
            // Chat Completions dialects can send reasoning_content; plaintext
            // Responses reasoning does not replay without its native ciphertext.
            let reasoning_bytes = if origin.protocol == "openai-completions" {
                reasoning.len() as u64
            } else {
                0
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
