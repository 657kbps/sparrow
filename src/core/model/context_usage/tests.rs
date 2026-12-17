use super::*;
use rig_core::message::{Opaque, Origin, Reasoning};

fn source() -> super::super::super::compaction::Source {
    super::super::super::compaction::Source {
        provider: "test".into(),
        model: "model".into(),
        protocol: "openai-responses".into(),
        fingerprint: "source".into(),
    }
}
fn state(content: Vec<AssistantContent>) -> ProviderState {
    ProviderState {
        format_version: 1,
        protocol: source().protocol,
        model: source().model,
        source: source().fingerprint,
        items: vec![
            serde_json::to_value(AssistantMessage::new(content).with_origin(Origin::new(
                "openai.responses",
                "openai",
                "model",
            )))
            .unwrap(),
        ],
    }
}
#[test]
fn encrypted_reasoning_uses_specialized_estimates_and_native_compaction_is_unsupported() {
    let reasoning = AssistantContent::Reasoning(Reasoning::new("plaintext reasoning is not replayed")).with_native(json!({"type":"reasoning", "id":"a-signature-is-not-text".repeat(100), "encrypted_content":"x".repeat(4000)}));
    assert_eq!(native_bytes(&state(vec![reasoning])), Some(2350));
    let compaction = AssistantContent::Opaque(Opaque {
        item: json!({"type":"compaction", "id":"a-signature-is-not-text".repeat(100), "encrypted_content":"x".repeat(1200)}),
        replay: true,
    });
    assert_eq!(native_bytes(&state(vec![compaction])), None);
    let unsupported = AssistantContent::Opaque(Opaque {
        item: json!({"type":"unrecognized", "payload":"secret"}),
        replay: true,
    });
    assert_eq!(native_bytes(&state(vec![unsupported])), None);
}
#[test]
fn image_cost_is_independent_of_base64_size_and_original_detail_uses_dimensions() {
    let mut image = types::Image {
        url: "data:image/png;base64,abc".into(),
        detail: "auto".into(),
    };
    assert_eq!(image_bytes(&image), 7373);
    image.url.push_str(&"x".repeat(1_000_000));
    assert_eq!(image_bytes(&image), 7373);
    use base64::Engine;
    let picture = image::DynamicImage::new_rgb8(64, 96);
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    image.url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
    );
    image.detail = "original".into();
    assert_eq!(image_bytes(&image), 2 * 3 * 4);
}
#[test]
fn tool_structured_content_is_counted_once_without_transport_ids_or_escaping() {
    let input = Input::ToolResult {
        id: "large-id".repeat(10000),
        text: "quote: \"\n".into(),
        structured: Some(json!({"message":"内容"})),
        images: vec![],
        is_error: false,
    };
    assert_eq!(
        input_bytes(&input, &source()),
        Some("quote: \"\n".len() as u64 + json!({"message":"内容"}).to_string().len() as u64)
    );
}

#[test]
fn anthropic_thinking_redacted_thinking_and_fallback_reasoning_are_accounted() {
    let origin = super::super::super::compaction::Source {
        provider: "claude".into(),
        model: "claude-sonnet-4-6".into(),
        protocol: "anthropic-messages".into(),
        fingerprint: "claude-fp".into(),
    };
    let thinking = AssistantContent::Reasoning(Reasoning::new("step by step")).with_native(
        json!({"type": "thinking", "thinking": "step by step", "signature": "sig".repeat(100)}),
    );
    let redacted = AssistantContent::Reasoning(Reasoning {
        redacted: true,
        ..Reasoning::default()
    })
    .with_native(json!({"type": "redacted_thinking", "data": "a".repeat(400)}));

    let state = ProviderState {
        format_version: 1,
        protocol: origin.protocol.clone(),
        model: origin.model.clone(),
        source: origin.fingerprint.clone(),
        items: vec![
            serde_json::to_value(AssistantMessage::new(vec![thinking, redacted]).with_origin(
                Origin::new("anthropic.messages", "anthropic", "claude-sonnet-4-6"),
            ))
            .unwrap(),
        ],
    };
    // Plaintext thinking excludes signature overhead; redacted payload decodes 400 -> 300 bytes.
    assert_eq!(
        native_bytes(&state),
        Some("step by step".len() as u64 + 300)
    );

    let fallback = Input::Assistant {
        text: "done".into(),
        reasoning: "replayed reasoning".into(),
        calls: vec![],
        state: None,
    };
    assert_eq!(
        input_bytes(&fallback, &origin),
        Some("done".len() as u64 + "replayed reasoning".len() as u64)
    );
}
