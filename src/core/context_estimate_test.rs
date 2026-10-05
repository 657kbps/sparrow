use super::*;
use crate::core::{config::Models, session::item};
use crate::protocol::ItemKind;
use std::path::Path;

fn fixture() -> (Session, Selection, Provider) {
    let models: Models =
        serde_json::from_str(include_str!("../../assets/models.example.json")).unwrap();
    let provider = models.providers["deepseek"].clone();
    let selection = Selection {
        provider: "deepseek".into(),
        model: provider.models[0].clone(),
        thinking: "max".into(),
    };
    let session = Session::new(Path::new("/repo"), &selection, "instructions".into());
    (session, selection, provider)
}

fn measured_reply(session: &mut Session, selection: &Selection, provider: &Provider) -> u64 {
    let estimate = ContextEstimate::new(session, selection, provider);
    let prompt_tokens = estimate.measurement.input_bytes * 2 / 7; // 3.5 bytes/token
    let mut message = Message::assistant();
    message.context_usage = Some(estimate.measurement());
    apply_chat_payload(
        &mut message,
        &json!({"choices":[{"delta":{"content":"answer"}}],
            "usage":{"prompt_tokens":prompt_tokens,"completion_tokens":2,"total_tokens":prompt_tokens+2}}),
    )
    .unwrap();
    message.finished_at = Some(now());
    session.messages.push(message);
    prompt_tokens
}

#[test]
fn large_context_requires_verified_usage_to_avoid_early_compaction_or_short_output() {
    let (mut session, selection, provider) = fixture();
    session.messages.push(Message::user("a".repeat(378_819)));
    // Keep the original case's 375-message overhead as well as its byte totals.
    session.messages.extend((0..372).map(|_| Message {
        finished_at: Some(now()),
        ..Message::assistant()
    }));
    session.messages.push(Message {
        reasoning: "r".repeat(567_839),
        calls: vec![ToolCall {
            id: "call".into(),
            name: "edit".into(),
            arguments: "j".repeat(130_181),
        }],
        tokens: Some(313_966),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    session.messages.push(Message {
        role: "tool".into(),
        tool_call_id: "call".into(),
        text: "t".repeat(89),
        ..Message::default()
    });
    let estimate = ContextEstimate::new(&session, &selection, &provider);
    let threshold = selection.model.context_window - 16_384;
    assert!(estimate.measurement.input_bytes.div_ceil(3) >= threshold);
    // Legacy total usage has no original request fingerprint, so keep the fallback.
    assert_eq!(estimate.rate, (1, 3));
    assert!(estimate.tokens() >= threshold);
    assert!(
        encoded_request(&session, &selection, &provider)["max_tokens"]
            .as_u64()
            .unwrap()
            <= 16_384
    );

    // A subsequent response measures this input and enables trustworthy calibration.
    let mut usage = estimate.measurement();
    usage.prompt_tokens = 313_966;
    session.messages.push(Message {
        text: "answer".into(),
        tokens: Some(313_976),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let estimate = ContextEstimate::new(&session, &selection, &provider);
    assert!((313_966..314_100).contains(&estimate.tokens()));
    assert!(estimate.tokens() < threshold);
    let body = encoded_request(&session, &selection, &provider);
    assert_eq!(
        body["max_tokens"],
        selection.model.context_window - estimate.tokens()
    );
    assert!(body["max_tokens"].as_u64().unwrap() > 69_000);
    assert!(estimate.scale(estimate.message_bytes(session.messages.last().unwrap())) < 60);
}

#[test]
fn prompt_usage_not_total_calibrates_the_actual_sent_context_and_recent_budget() {
    let (mut session, mut selection, provider) = fixture();
    selection
        .model
        .compat
        .requires_reasoning_content_on_assistant_messages = Some(false);
    session.messages.push(Message::user("code".repeat(25_000)));
    let prompt_tokens = measured_reply(&mut session, &selection, &provider);
    let message = session.messages.last_mut().unwrap();
    message.reasoning = "hidden reasoning".repeat(10_000);
    message.tokens = Some(prompt_tokens + 50_000);
    let estimate = ContextEstimate::new(&session, &selection, &provider);
    let message = session.messages.last().unwrap();
    let anchor = message.context_usage.as_ref().unwrap();
    assert_eq!(estimate.rate, (prompt_tokens, anchor.input_bytes));
    let output_bytes = estimate.message_bytes(message);
    assert_eq!(
        estimate.tokens(),
        prompt_tokens + (output_bytes * prompt_tokens).div_ceil(anchor.input_bytes)
    );
    assert_eq!(
        estimate.scale(estimate.message_bytes(message)),
        (output_bytes * prompt_tokens).div_ceil(anchor.input_bytes)
    );
    assert!(estimate.tokens() < session.tokens().unwrap());
    session.messages.last_mut().unwrap().reasoning.clear();
    assert_eq!(
        ContextEstimate::new(&session, &selection, &provider).tokens(),
        estimate.tokens()
    );
}

#[test]
fn measured_calibration_survives_serialization_and_missing_usage() {
    let (mut session, selection, provider) = fixture();
    session.messages.push(Message::user("code".repeat(25_000)));
    measured_reply(&mut session, &selection, &provider);
    let before = ContextEstimate::new(&session, &selection, &provider);
    let saved = serde_json::to_string(&session).unwrap();
    let mut restored: Session = serde_json::from_str(&saved).unwrap();
    assert_eq!(
        ContextEstimate::new(&restored, &selection, &provider).tokens(),
        before.tokens()
    );
    let mut unmeasured = Message::assistant();
    unmeasured.context_usage = Some(before.measurement());
    // A provider may report total usage without prompt usage on a later response.
    // Keep the earlier input calibration rather than mixing hidden output into it.
    unmeasured.tokens = Some(50_000);
    unmeasured.finished_at = Some(now());
    restored.messages.push(unmeasured);
    assert_eq!(
        ContextEstimate::new(&restored, &selection, &provider).rate,
        before.rate
    );
}

#[test]
fn fresh_context_counts_system_cwd_instructions_summary_and_tool_schemas() {
    let (mut session, selection, provider) = fixture();
    let empty = ContextEstimate::new(&session, &selection, &provider);
    assert!(empty.measurement.input_bytes >= tools::declarations().to_string().len() as u64);
    assert_eq!(empty.tokens(), empty.measurement.input_bytes.div_ceil(3));
    session.cwd.push_str(&"a".repeat(300));
    session.instructions.push_str(&"b".repeat(300));
    session.summary = "c".repeat(300);
    let larger = ContextEstimate::new(&session, &selection, &provider);
    assert!(larger.tokens() >= empty.tokens() + 300);
}

#[test]
fn unreturned_reasoning_and_unsupported_images_do_not_consume_context() {
    let (mut session, mut selection, provider) = fixture();
    selection
        .model
        .compat
        .requires_reasoning_content_on_assistant_messages = Some(false);
    selection.model.input = vec!["text".into()];
    session.messages.push(Message::assistant());
    let before = ContextEstimate::new(&session, &selection, &provider).tokens();
    let message = session.messages.last_mut().unwrap();
    message.reasoning = "r".repeat(100_000);
    message.images = vec![
        json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", "a".repeat(12_000))}}),
    ];
    assert_eq!(
        ContextEstimate::new(&session, &selection, &provider).tokens(),
        before
    );
    assert_eq!(
        encoded_request(&session, &selection, &provider)["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    selection.model.input.push("image".into());
    assert!(ContextEstimate::new(&session, &selection, &provider).tokens() > before + 4_000);
    assert_eq!(
        encoded_request(&session, &selection, &provider)["messages"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    selection
        .model
        .compat
        .requires_reasoning_content_on_assistant_messages = Some(true);
    assert!(ContextEstimate::new(&session, &selection, &provider).tokens() > before + 37_000);
}

#[test]
fn large_images_are_not_tokenized_as_base64_text() {
    let (mut session, selection, provider) = fixture();
    session.messages.push(Message {
        role: "tool".into(),
        images: vec![json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", "a".repeat(4 * 1024 * 1024))}})],
        ..Message::default()
    });
    let estimate = ContextEstimate::new(&session, &selection, &provider);
    assert!(estimate.tokens() >= 16_384);
    assert!(estimate.tokens() < 20_000);
}

#[test]
fn changed_request_settings_invalidate_calibration() {
    for change in [
        "model",
        "provider",
        "url",
        "thinking",
        "compat",
        "images",
        "cwd",
        "instructions",
        "summary",
        "first_kept",
    ] {
        let (mut session, mut selection, mut provider) = fixture();
        session.messages.push(Message::user("code".repeat(25_000)));
        measured_reply(&mut session, &selection, &provider);
        assert_ne!(
            ContextEstimate::new(&session, &selection, &provider).rate,
            (1, 3)
        );
        match change {
            "model" => selection.model.id.push_str("-new"),
            "provider" => selection.provider.push_str("-new"),
            "url" => provider.base_url.push_str("/new"),
            "thinking" => selection.thinking = "off".into(),
            "compat" => selection.model.compat.supports_developer_role = Some(true),
            "images" => selection.model.input = vec!["text".into()],
            "cwd" => session.cwd.push_str("/new"),
            "instructions" => session.instructions.push_str("new"),
            "summary" => session.summary = "summary".into(),
            "first_kept" => session.first_kept = 1,
            _ => unreachable!(),
        }
        assert_eq!(
            ContextEstimate::new(&session, &selection, &provider).rate,
            (1, 3),
            "{change}"
        );
    }
}

#[test]
fn compacted_context_does_not_reuse_retained_old_usage() {
    let (mut session, selection, provider) = fixture();
    session.messages.push(Message::user("code".repeat(25_000)));
    measured_reply(&mut session, &selection, &provider);
    let mut notice = item(ItemKind::Notice, "Context compacted".into());
    notice.status = Some("compacted".into());
    session.notices.push((session.messages.len(), notice));
    session.first_kept = 1;
    session.summary = "new summary".into();
    let estimate = ContextEstimate::new(&session, &selection, &provider);
    assert_eq!(estimate.rate, (1, 3));
    assert_eq!(session.tokens(), None);
    session
        .messages
        .push(Message::user("new code".repeat(10_000)));
    measured_reply(&mut session, &selection, &provider);
    assert_ne!(
        ContextEstimate::new(&session, &selection, &provider).rate,
        (1, 3)
    );
}

#[test]
fn incomplete_failed_zero_or_implausible_usage_keeps_conservative_fallback() {
    for invalid in [
        "incomplete",
        "failed",
        "zero",
        "too-small",
        "too-large",
        "wrong-key",
        "larger-input",
    ] {
        let (mut session, selection, provider) = fixture();
        session.messages.push(Message::user("code".repeat(25_000)));
        measured_reply(&mut session, &selection, &provider);
        let message = session.messages.last_mut().unwrap();
        let usage = message.context_usage.as_mut().unwrap();
        match invalid {
            "incomplete" => message.finished_at = None,
            "failed" => message.is_error = true,
            "zero" => usage.prompt_tokens = 0,
            "too-small" => usage.prompt_tokens = usage.input_bytes / 9,
            "too-large" => usage.prompt_tokens = usage.input_bytes + 1,
            "wrong-key" => usage.key = "different".into(),
            "larger-input" => {
                usage.input_bytes *= 2;
                usage.prompt_tokens *= 2;
            }
            _ => unreachable!(),
        }
        let estimate = ContextEstimate::new(&session, &selection, &provider);
        assert_eq!(estimate.rate, (1, 3), "{invalid}");
        assert_eq!(
            estimate.tokens(),
            estimate.measurement.input_bytes.div_ceil(3)
        );
    }
}

#[test]
fn legacy_total_usage_is_not_used_when_reasoning_is_hidden() {
    let (mut session, mut selection, provider) = fixture();
    selection
        .model
        .compat
        .requires_reasoning_content_on_assistant_messages = Some(false);
    session.messages.push(Message::user("code".repeat(25_000)));
    let tokens = ContextEstimate::new(&session, &selection, &provider).tokens();
    session.messages.push(Message {
        reasoning: "hidden".repeat(20_000),
        tokens: Some(tokens * 2),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    assert_eq!(
        ContextEstimate::new(&session, &selection, &provider).rate,
        (1, 3)
    );
}

#[test]
fn legacy_usage_falls_back_after_request_settings_change() {
    for change in [
        "unchanged",
        "model",
        "provider",
        "url",
        "thinking",
        "compat",
        "instructions",
    ] {
        let (mut session, mut selection, mut provider) = fixture();
        session.messages.push(Message::user("code".repeat(25_000)));
        session.messages.push(Message {
            text: "answer".into(),
            tokens: Some(20_000),
            finished_at: Some(now()),
            ..Message::assistant()
        });
        // Round-trip a legacy snapshot that has no context_usage field.
        let saved = serde_json::to_string(&session).unwrap();
        assert!(!saved.contains("context_usage"));
        let mut session: Session = serde_json::from_str(&saved).unwrap();
        let before = ContextEstimate::new(&session, &selection, &provider).tokens();
        match change {
            "unchanged" => {}
            "model" => selection.model.id.push_str("-new"),
            "provider" => selection.provider.push_str("-new"),
            "url" => provider.base_url.push_str("/new"),
            "thinking" => selection.thinking = "off".into(),
            "compat" => selection.model.compat.supports_developer_role = Some(true),
            "instructions" => session.instructions.push_str(&"b".repeat(30_000)),
            _ => unreachable!(),
        }
        // Service updates the session's live selection before estimating a request.
        session.select(&selection);
        let estimate = ContextEstimate::new(&session, &selection, &provider);
        assert_eq!(estimate.rate, (1, 3), "{change}");
        assert_eq!(
            estimate.tokens(),
            estimate.measurement.input_bytes.div_ceil(3),
            "{change}"
        );
        assert_eq!(session.tokens(), Some(20_000), "{change}");
        if change == "instructions" {
            assert_eq!(estimate.tokens(), before + 10_000);
        }
        // New verified input usage can calibrate a resumed legacy conversation.
        measured_reply(&mut session, &selection, &provider);
        assert_ne!(
            ContextEstimate::new(&session, &selection, &provider).rate,
            (1, 3),
            "{change}"
        );
    }
}

#[tokio::test]
async fn restoring_an_interrupted_reply_discards_its_input_measurement() {
    let home = tempfile::tempdir().unwrap();
    let (mut session, selection, provider) = fixture();
    session.cwd = home.path().to_string_lossy().into_owned();
    session.owner.clone_from(&session.cwd);
    session.messages.push(Message::user("code".repeat(25_000)));
    measured_reply(&mut session, &selection, &provider);
    session.messages.last_mut().unwrap().finished_at = None;
    let store = crate::core::session::Store::new(home.path(), home.path());
    store.save(&session).await.unwrap();
    let restored = store.load(Some(&session.id)).await.unwrap().unwrap();
    assert!(restored.messages.last().unwrap().context_usage.is_none());
    assert_eq!(
        ContextEstimate::new(&restored, &selection, &provider).rate,
        (1, 3)
    );
}

#[test]
fn calibration_can_increase_estimates_for_token_dense_text() {
    let (mut session, selection, provider) = fixture();
    session
        .messages
        .push(Message::user("中文标点。".repeat(10_000)));
    let before = ContextEstimate::new(&session, &selection, &provider);
    let mut message = Message::assistant();
    message.context_usage = Some(before.measurement());
    message.context_usage.as_mut().unwrap().prompt_tokens = before.measurement.input_bytes / 2;
    message.finished_at = Some(now());
    session.messages.push(message);
    let estimate = ContextEstimate::new(&session, &selection, &provider);
    assert!(estimate.tokens() > estimate.measurement.input_bytes.div_ceil(3));
}
